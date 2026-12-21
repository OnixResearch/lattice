//! Live guest reconnect server executing the exact monotonic
//! `(epoch, placement_fence)` session handoff state machine with bounded
//! in-flight stream buffering, anti-replay handoff tokens, and zero panic on
//! malformed frames.

use std::io::Write;

use lattice_core::guest_reconnect as core_reconnect;

const ACCEPT_POLL_MS: u64 = 5;
const SERVER_IO_TIMEOUT_MS: u64 = 2_000;
/// Hard ceiling on simultaneously tracked guest sessions per server instance.
pub const MAX_ACTIVE_SESSIONS: usize = 256;

/// Multi-session coordinator driving [`core_reconnect::GuestSessionState`].
#[derive(Debug)]
pub struct GuestReconnectCoordinator {
    sessions: std::collections::BTreeMap<String, core_reconnect::GuestSessionState>,
    dropped_malformed_frames: u64,
}

impl GuestReconnectCoordinator {
    /// Construct an empty coordinator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            sessions: std::collections::BTreeMap::new(),
            dropped_malformed_frames: 0,
        }
    }

    /// Number of malformed or oversized frames safely dropped without panicking.
    #[must_use]
    pub const fn dropped_malformed_frames(&self) -> u64 {
        self.dropped_malformed_frames
    }

    /// Increment the dropped-frame counter when a connection sends corrupt bytes.
    pub fn record_dropped_frame(&mut self) {
        self.dropped_malformed_frames = self.dropped_malformed_frames.saturating_add(1);
    }

    /// Execute one validated [`super::protocol::ReconnectCommand`] and encode its reply
    /// atomically so `ConfirmHandoff` never drains buffered messages or consumes a handoff
    /// token if the encoded reply would exceed `max_frame_bytes`.
    pub fn handle_command_framed(
        &mut self,
        command: super::protocol::ReconnectCommand,
        max_frame_bytes: u32,
    ) -> Result<Vec<u8>, lattice_workflow_transport::FrameFailure> {
        if let super::protocol::ReconnectCommand::ConfirmHandoff { schema, params } = command {
            if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                let reply = refused(super::protocol::WireRefusal::SchemaMismatch {});
                return lattice_workflow_transport::encode_frame(&reply, max_frame_bytes);
            }
            let Some(mut candidate_state) = self.sessions.get(&params.session_id).cloned() else {
                let reply = refused(super::protocol::WireRefusal::UnknownSession {});
                return lattice_workflow_transport::encode_frame(&reply, max_frame_bytes);
            };
            let reply = match candidate_state.resume_after_migration(
                &params.confirmed_host,
                params.confirmed_epoch,
                params.confirmed_fence,
                &params.handoff_token,
            ) {
                Ok((binding, flushed_messages)) => super::protocol::ReconnectReply::Resumed {
                    binding: Box::new(binding),
                    flushed_messages,
                },
                Err(reason) => refused(super::protocol::WireRefusal::from_core(&reason)),
            };
            let frame = lattice_workflow_transport::encode_frame(&reply, max_frame_bytes)?;
            if matches!(reply, super::protocol::ReconnectReply::Resumed { .. }) {
                let _prev = self.sessions.insert(params.session_id, candidate_state);
            }
            return Ok(frame);
        }
        let reply = self.handle_command(command);
        lattice_workflow_transport::encode_frame(&reply, max_frame_bytes)
    }

    /// Execute one validated [`super::protocol::ReconnectCommand`] deterministically.
    pub fn handle_command(&mut self, command: super::protocol::ReconnectCommand) -> super::protocol::ReconnectReply {
        match command {
            super::protocol::ReconnectCommand::RegisterSession { schema, params } => {
                if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                    return refused(super::protocol::WireRefusal::SchemaMismatch {});
                }
                self.handle_register(params)
            }
            super::protocol::ReconnectCommand::StreamFrame {
                schema,
                session_id,
                message,
            } => {
                if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                    return refused(super::protocol::WireRefusal::SchemaMismatch {});
                }
                self.handle_stream_frame(&session_id, message)
            }
            super::protocol::ReconnectCommand::BeginHandoff {
                schema,
                request,
                handoff_token,
            } => {
                if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                    return refused(super::protocol::WireRefusal::SchemaMismatch {});
                }
                self.handle_begin_handoff(&request, &handoff_token)
            }
            super::protocol::ReconnectCommand::ConfirmHandoff { schema, params } => {
                if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                    return refused(super::protocol::WireRefusal::SchemaMismatch {});
                }
                self.handle_confirm_handoff(&params)
            }
            super::protocol::ReconnectCommand::ObserveSession { schema, session_id } => {
                if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                    return refused(super::protocol::WireRefusal::SchemaMismatch {});
                }
                self.handle_observe(&session_id)
            }
            super::protocol::ReconnectCommand::MarkUncertain {
                schema,
                session_id,
                cause,
            } => {
                if schema != core_reconnect::GUEST_RECONNECT_SCHEMA {
                    return refused(super::protocol::WireRefusal::SchemaMismatch {});
                }
                self.handle_mark_uncertain(&session_id, &cause)
            }
        }
    }

    fn handle_register(&mut self, params: super::protocol::RegisterSessionParams) -> super::protocol::ReconnectReply {
        if self.sessions.contains_key(&params.session_id) {
            return refused(super::protocol::WireRefusal::ReplayDetected {});
        }
        if self.sessions.len() >= MAX_ACTIVE_SESSIONS {
            return refused(super::protocol::WireRefusal::CapacityExceeded {});
        }
        let state = match core_reconnect::GuestSessionState::admit(
            params.session_id.clone(),
            params.attempt_id,
            params.guest_id,
            params.host_label,
            params.placement_fence,
        ) {
            Ok(state) => state,
            Err(reason) => return refused(super::protocol::WireRefusal::from_core(&reason)),
        };
        let binding = state.binding().clone();
        let _prev = self.sessions.insert(params.session_id, state);
        debug_assert_eq!(binding.epoch, 1);
        super::protocol::ReconnectReply::Registered {
            binding: Box::new(binding),
        }
    }

    fn handle_stream_frame(
        &mut self,
        session_id: &str,
        message: core_reconnect::StreamMessage,
    ) -> super::protocol::ReconnectReply {
        let Some(state) = self.sessions.get_mut(session_id) else {
            return refused(super::protocol::WireRefusal::UnknownSession {});
        };
        let sequence = message.sequence;
        let active_epoch = state.binding().epoch;
        match state.submit_stream_message(message) {
            Ok(core_reconnect::StreamDisposition::Delivered(_)) => {
                super::protocol::ReconnectReply::Delivered { sequence, active_epoch }
            }
            Ok(core_reconnect::StreamDisposition::Buffered { buffered_count }) => {
                super::protocol::ReconnectReply::Buffered {
                    sequence,
                    buffered_count,
                }
            }
            Err(reason) => refused(super::protocol::WireRefusal::from_core(&reason)),
        }
    }

    fn handle_begin_handoff(
        &mut self,
        request: &core_reconnect::ReconnectRequest,
        handoff_token: &str,
    ) -> super::protocol::ReconnectReply {
        let Some(state) = self.sessions.get_mut(&request.session_id) else {
            return refused(super::protocol::WireRefusal::UnknownSession {});
        };
        match state.pause_for_migration(request, handoff_token) {
            Ok(binding) => super::protocol::ReconnectReply::HandoffPending {
                binding: Box::new(binding),
            },
            Err(reason) => refused(super::protocol::WireRefusal::from_core(&reason)),
        }
    }

    fn handle_confirm_handoff(
        &mut self,
        params: &super::protocol::ConfirmHandoffParams,
    ) -> super::protocol::ReconnectReply {
        let Some(state) = self.sessions.get_mut(&params.session_id) else {
            return refused(super::protocol::WireRefusal::UnknownSession {});
        };
        match state.resume_after_migration(
            &params.confirmed_host,
            params.confirmed_epoch,
            params.confirmed_fence,
            &params.handoff_token,
        ) {
            Ok((binding, flushed_messages)) => super::protocol::ReconnectReply::Resumed {
                binding: Box::new(binding),
                flushed_messages,
            },
            Err(reason) => refused(super::protocol::WireRefusal::from_core(&reason)),
        }
    }

    fn handle_observe(&self, session_id: &str) -> super::protocol::ReconnectReply {
        let Some(state) = self.sessions.get(session_id) else {
            return refused(super::protocol::WireRefusal::UnknownSession {});
        };
        super::protocol::ReconnectReply::Observed {
            binding: Box::new(state.binding().clone()),
            buffered_count: state.buffered_count(),
        }
    }

    fn handle_mark_uncertain(&mut self, session_id: &str, cause: &str) -> super::protocol::ReconnectReply {
        let Some(state) = self.sessions.get_mut(session_id) else {
            return refused(super::protocol::WireRefusal::UnknownSession {});
        };
        match state.mark_uncertain(cause) {
            Ok(binding) => super::protocol::ReconnectReply::MarkedUncertain {
                binding: Box::new(binding),
            },
            Err(reason) => refused(super::protocol::WireRefusal::from_core(&reason)),
        }
    }
}

impl Default for GuestReconnectCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

fn refused(refusal: super::protocol::WireRefusal) -> super::protocol::ReconnectReply {
    super::protocol::ReconnectReply::Refused { refusal }
}

/// Handle to a running background [`GuestReconnectServer`].
pub struct GuestReconnectServerHandle {
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    coordinator: std::sync::Arc<parking_lot::Mutex<GuestReconnectCoordinator>>,
    thread: Option<std::thread::JoinHandle<()>>,
    endpoint: super::ReconnectEndpoint,
}

impl GuestReconnectServerHandle {
    /// Endpoint clients connect to.
    #[must_use]
    pub fn endpoint(&self) -> super::ReconnectEndpoint {
        self.endpoint.clone()
    }

    /// Shared coordinator handle for inspecting server counters or session bindings.
    #[must_use]
    pub fn coordinator(&self) -> std::sync::Arc<parking_lot::Mutex<GuestReconnectCoordinator>> {
        std::sync::Arc::clone(&self.coordinator)
    }

    /// Stop the server cleanly and join its thread.
    pub fn shutdown(mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join();
        }
    }
}

impl Drop for GuestReconnectServerHandle {
    fn drop(&mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join();
        }
    }
}

/// Live framed guest reconnect server over Unix or loopback TCP sockets.
pub struct GuestReconnectServer;

impl GuestReconnectServer {
    /// Spawn a live Unix domain socket reconnect server (mode `0600`, symlink refused).
    #[cfg(unix)]
    pub fn spawn_unix(
        socket_path: std::path::PathBuf,
    ) -> Result<GuestReconnectServerHandle, super::protocol::ReconnectTransportError> {
        super::reject_symlink_path(&socket_path)?;
        let listener = std::os::unix::net::UnixListener::bind(&socket_path)
            .map_err(|_| super::protocol::ReconnectTransportError::ConnectFailed("unix bind failed".into()))?;
        if std::fs::set_permissions(&socket_path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).is_err() {
            let _removed = std::fs::remove_file(&socket_path);
            return Err(super::protocol::ReconnectTransportError::IoFailed("unix chmod failed".into()));
        }
        if listener.set_nonblocking(true).is_err() {
            let _removed = std::fs::remove_file(&socket_path);
            return Err(super::protocol::ReconnectTransportError::IoFailed("unix nonblocking failed".into()));
        }
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let coordinator = std::sync::Arc::new(parking_lot::Mutex::new(GuestReconnectCoordinator::new()));
        let stop_flag = std::sync::Arc::clone(&stopped);
        let worker_coord = std::sync::Arc::clone(&coordinator);
        let thread = std::thread::spawn(move || {
            serve_unix_loop(&listener, &stop_flag, &worker_coord);
        });
        Ok(GuestReconnectServerHandle {
            stopped,
            coordinator,
            thread: Some(thread),
            endpoint: super::ReconnectEndpoint::UnixSocket(socket_path),
        })
    }

    /// Spawn a live loopback TCP reconnect server.
    pub fn spawn_loopback_tcp(
        bind_addr: std::net::SocketAddr,
    ) -> Result<GuestReconnectServerHandle, super::protocol::ReconnectTransportError> {
        if !bind_addr.ip().is_loopback() {
            return Err(super::protocol::ReconnectTransportError::InvalidConfig(
                "guest reconnect server TCP bind must be loopback".into(),
            ));
        }
        let listener = std::net::TcpListener::bind(bind_addr)
            .map_err(|_| super::protocol::ReconnectTransportError::ConnectFailed("TCP bind failed".into()))?;
        let local_addr = listener
            .local_addr()
            .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("TCP local_addr failed".into()))?;
        listener
            .set_nonblocking(true)
            .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("TCP nonblocking failed".into()))?;
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let coordinator = std::sync::Arc::new(parking_lot::Mutex::new(GuestReconnectCoordinator::new()));
        let stop_flag = std::sync::Arc::clone(&stopped);
        let worker_coord = std::sync::Arc::clone(&coordinator);
        let thread = std::thread::spawn(move || {
            serve_tcp_loop(&listener, &stop_flag, &worker_coord);
        });
        Ok(GuestReconnectServerHandle {
            stopped,
            coordinator,
            thread: Some(thread),
            endpoint: super::ReconnectEndpoint::LoopbackTcp(local_addr),
        })
    }
}

#[cfg(unix)]
fn serve_unix_loop(
    listener: &std::os::unix::net::UnixListener,
    stopped: &std::sync::atomic::AtomicBool,
    coordinator: &parking_lot::Mutex<GuestReconnectCoordinator>,
) {
    let poll = std::time::Duration::from_millis(ACCEPT_POLL_MS);
    while !stopped.load(std::sync::atomic::Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let timeout = std::time::Duration::from_millis(SERVER_IO_TIMEOUT_MS);
                if stream.set_nonblocking(false).is_err()
                    || stream.set_read_timeout(Some(timeout)).is_err()
                    || stream.set_write_timeout(Some(timeout)).is_err()
                {
                    continue;
                }
                handle_connection(&mut stream, coordinator);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(poll),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn serve_tcp_loop(
    listener: &std::net::TcpListener,
    stopped: &std::sync::atomic::AtomicBool,
    coordinator: &parking_lot::Mutex<GuestReconnectCoordinator>,
) {
    let poll = std::time::Duration::from_millis(ACCEPT_POLL_MS);
    while !stopped.load(std::sync::atomic::Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let timeout = std::time::Duration::from_millis(SERVER_IO_TIMEOUT_MS);
                if stream.set_nonblocking(false).is_err()
                    || stream.set_read_timeout(Some(timeout)).is_err()
                    || stream.set_write_timeout(Some(timeout)).is_err()
                {
                    continue;
                }
                handle_connection(&mut stream, coordinator);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(poll),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn handle_connection<S: std::io::Read + Write>(
    stream: &mut S,
    coordinator: &parking_lot::Mutex<GuestReconnectCoordinator>,
) {
    let Ok(body) = lattice_workflow_transport::read_frame(stream, super::MAX_FRAME_BYTES) else {
        coordinator.lock().record_dropped_frame();
        return;
    };
    let Ok(command) = super::protocol::decode_command(&body, super::MAX_FRAME_BYTES) else {
        coordinator.lock().record_dropped_frame();
        return;
    };
    let Ok(frame) = coordinator.lock().handle_command_framed(command, super::MAX_FRAME_BYTES) else {
        coordinator.lock().record_dropped_frame();
        return;
    };
    let _written = lattice_workflow_transport::write_frame(stream, &frame);
    let _flushed = stream.flush();
}
