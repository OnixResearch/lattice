//! Live fail-closed guest reconnect client (`LatticeGuestReconnectPort`) over
//! Unix domain or loopback TCP sockets with bounded frames and strict timeouts.

use std::io::Write;

use lattice_core::guest_reconnect as core_reconnect;

/// Abstract live port for epoch-fenced guest session handoffs and stream delivery.
pub trait GuestReconnectPort: Send {
    /// Admit a new guest session at `epoch = 1`.
    fn register_session(
        &mut self,
        params: &super::protocol::RegisterSessionParams,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError>;

    /// Submit one tool/workflow stream message under the active/paused epoch fence.
    fn send_stream_frame(
        &mut self,
        session_id: &str,
        message: &core_reconnect::StreamMessage,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError>;

    /// Pause active stream delivery and record two-phase migration intent with a
    /// verified BLAKE3 handoff token.
    fn begin_handoff(
        &mut self,
        request: &core_reconnect::ReconnectRequest,
        handoff_token: &str,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError>;

    /// Confirm destination migration, advance `(epoch, placement_fence)`, and
    /// return all flushed in-flight buffered stream messages without drops.
    fn confirm_handoff(
        &mut self,
        params: &super::protocol::ConfirmHandoffParams,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError>;

    /// Observe current authoritative session binding and buffered message count.
    fn observe_session(
        &mut self,
        session_id: &str,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError>;

    /// Lock an in-flight migration into `Uncertain` after a lost transport reply.
    fn mark_uncertain(
        &mut self,
        session_id: &str,
        cause: &str,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError>;
}

/// Live client port communicating with a [`super::GuestReconnectServer`] over
/// bounded framed JSON Unix or loopback TCP sockets.
#[derive(Debug, Clone)]
pub struct LatticeGuestReconnectPort {
    config: super::ReconnectPortConfig,
}

impl LatticeGuestReconnectPort {
    /// Construct a validated live guest reconnect client port.
    pub fn new(config: super::ReconnectPortConfig) -> Result<Self, super::protocol::ReconnectTransportError> {
        config.validate()?;
        Ok(Self { config })
    }

    /// Validated configuration of this port.
    #[must_use]
    pub const fn config(&self) -> &super::ReconnectPortConfig {
        &self.config
    }

    fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.config.io_timeout_ms)
    }

    fn exchange(
        &self,
        command: &super::protocol::ReconnectCommand,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let frame = lattice_workflow_transport::encode_frame(command, self.config.max_frame_bytes)
            .map_err(|_| super::protocol::ReconnectTransportError::FrameTooLarge)?;
        let reply_bytes = match &self.config.endpoint {
            #[cfg(unix)]
            super::ReconnectEndpoint::UnixSocket(path) => self.exchange_unix(path, &frame)?,
            super::ReconnectEndpoint::LoopbackTcp(addr) => self.exchange_tcp(*addr, &frame)?,
        };
        super::protocol::decode_reply(&reply_bytes, self.config.max_frame_bytes)
    }

    #[cfg(unix)]
    fn exchange_unix(
        &self,
        path: &std::path::Path,
        frame: &[u8],
    ) -> Result<Vec<u8>, super::protocol::ReconnectTransportError> {
        super::reject_symlink_path(path)?;
        let mut stream = std::os::unix::net::UnixStream::connect(path)
            .map_err(|_| super::protocol::ReconnectTransportError::ConnectFailed("unix connect failed".into()))?;
        let deadline = self.timeout();
        stream
            .set_read_timeout(Some(deadline))
            .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("read timeout setup failed".into()))?;
        stream
            .set_write_timeout(Some(deadline))
            .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("write timeout setup failed".into()))?;
        send_and_receive(&mut stream, frame, self.config.max_frame_bytes)
    }

    fn exchange_tcp(
        &self,
        addr: std::net::SocketAddr,
        frame: &[u8],
    ) -> Result<Vec<u8>, super::protocol::ReconnectTransportError> {
        if !addr.ip().is_loopback() {
            return Err(super::protocol::ReconnectTransportError::InvalidConfig(
                "guest reconnect TCP endpoint must be loopback".into(),
            ));
        }
        let deadline = self.timeout();
        let mut stream = std::net::TcpStream::connect_timeout(&addr, deadline).map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut {
                super::protocol::ReconnectTransportError::Timeout("TCP connect timed out".into())
            } else {
                super::protocol::ReconnectTransportError::ConnectFailed("TCP connect failed".into())
            }
        })?;
        stream
            .set_read_timeout(Some(deadline))
            .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("read timeout setup failed".into()))?;
        stream
            .set_write_timeout(Some(deadline))
            .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("write timeout setup failed".into()))?;
        send_and_receive(&mut stream, frame, self.config.max_frame_bytes)
    }
}

impl GuestReconnectPort for LatticeGuestReconnectPort {
    fn register_session(
        &mut self,
        params: &super::protocol::RegisterSessionParams,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let reply = self.exchange(&super::protocol::ReconnectCommand::RegisterSession {
            schema: core_reconnect::GUEST_RECONNECT_SCHEMA.to_owned(),
            params: params.clone(),
        })?;
        match &reply {
            super::protocol::ReconnectReply::Registered { binding }
                if is_valid_binding_identity(binding, &params.session_id, Some(&params.guest_id))
                    && binding.attempt_id == params.attempt_id =>
            {
                Ok(reply)
            }
            super::protocol::ReconnectReply::Refused { .. } => Ok(reply),
            super::protocol::ReconnectReply::Registered { .. }
            | super::protocol::ReconnectReply::Delivered { .. }
            | super::protocol::ReconnectReply::Buffered { .. }
            | super::protocol::ReconnectReply::HandoffPending { .. }
            | super::protocol::ReconnectReply::Resumed { .. }
            | super::protocol::ReconnectReply::Observed { .. }
            | super::protocol::ReconnectReply::MarkedUncertain { .. } => {
                Err(super::protocol::ReconnectTransportError::UnexpectedReply)
            }
        }
    }

    fn send_stream_frame(
        &mut self,
        session_id: &str,
        message: &core_reconnect::StreamMessage,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let reply = self.exchange(&super::protocol::ReconnectCommand::StreamFrame {
            schema: core_reconnect::GUEST_RECONNECT_SCHEMA.to_owned(),
            session_id: session_id.to_owned(),
            message: message.clone(),
        })?;
        match &reply {
            super::protocol::ReconnectReply::Delivered { sequence, .. }
            | super::protocol::ReconnectReply::Buffered { sequence, .. }
                if *sequence == message.sequence =>
            {
                Ok(reply)
            }
            super::protocol::ReconnectReply::Refused { .. } => Ok(reply),
            super::protocol::ReconnectReply::Delivered { .. }
            | super::protocol::ReconnectReply::Buffered { .. }
            | super::protocol::ReconnectReply::Registered { .. }
            | super::protocol::ReconnectReply::HandoffPending { .. }
            | super::protocol::ReconnectReply::Resumed { .. }
            | super::protocol::ReconnectReply::Observed { .. }
            | super::protocol::ReconnectReply::MarkedUncertain { .. } => {
                Err(super::protocol::ReconnectTransportError::UnexpectedReply)
            }
        }
    }

    fn begin_handoff(
        &mut self,
        request: &core_reconnect::ReconnectRequest,
        handoff_token: &str,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let reply = self.exchange(&super::protocol::ReconnectCommand::BeginHandoff {
            schema: core_reconnect::GUEST_RECONNECT_SCHEMA.to_owned(),
            request: request.clone(),
            handoff_token: handoff_token.to_owned(),
        })?;
        match &reply {
            super::protocol::ReconnectReply::HandoffPending { binding }
                if is_valid_binding_identity(binding, &request.session_id, Some(&request.guest_id))
                    && binding.attempt_id == request.attempt_id =>
            {
                Ok(reply)
            }
            super::protocol::ReconnectReply::Refused { .. } => Ok(reply),
            super::protocol::ReconnectReply::HandoffPending { .. }
            | super::protocol::ReconnectReply::Registered { .. }
            | super::protocol::ReconnectReply::Delivered { .. }
            | super::protocol::ReconnectReply::Buffered { .. }
            | super::protocol::ReconnectReply::Resumed { .. }
            | super::protocol::ReconnectReply::Observed { .. }
            | super::protocol::ReconnectReply::MarkedUncertain { .. } => {
                Err(super::protocol::ReconnectTransportError::UnexpectedReply)
            }
        }
    }

    fn confirm_handoff(
        &mut self,
        params: &super::protocol::ConfirmHandoffParams,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let reply = self.exchange(&super::protocol::ReconnectCommand::ConfirmHandoff {
            schema: core_reconnect::GUEST_RECONNECT_SCHEMA.to_owned(),
            params: params.clone(),
        })?;
        match &reply {
            super::protocol::ReconnectReply::Resumed { binding, .. }
                if is_valid_binding_identity(binding, &params.session_id, None)
                    && binding.host_label == params.confirmed_host
                    && binding.epoch == params.confirmed_epoch
                    && binding.placement_fence == params.confirmed_fence =>
            {
                Ok(reply)
            }
            super::protocol::ReconnectReply::Refused { .. } => Ok(reply),
            super::protocol::ReconnectReply::Resumed { .. }
            | super::protocol::ReconnectReply::Registered { .. }
            | super::protocol::ReconnectReply::Delivered { .. }
            | super::protocol::ReconnectReply::Buffered { .. }
            | super::protocol::ReconnectReply::HandoffPending { .. }
            | super::protocol::ReconnectReply::Observed { .. }
            | super::protocol::ReconnectReply::MarkedUncertain { .. } => {
                Err(super::protocol::ReconnectTransportError::UnexpectedReply)
            }
        }
    }

    fn observe_session(
        &mut self,
        session_id: &str,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let reply = self.exchange(&super::protocol::ReconnectCommand::ObserveSession {
            schema: core_reconnect::GUEST_RECONNECT_SCHEMA.to_owned(),
            session_id: session_id.to_owned(),
        })?;
        match &reply {
            super::protocol::ReconnectReply::Observed { binding, .. }
                if is_valid_binding_identity(binding, session_id, None) =>
            {
                Ok(reply)
            }
            super::protocol::ReconnectReply::Refused { .. } => Ok(reply),
            super::protocol::ReconnectReply::Observed { .. }
            | super::protocol::ReconnectReply::Registered { .. }
            | super::protocol::ReconnectReply::Delivered { .. }
            | super::protocol::ReconnectReply::Buffered { .. }
            | super::protocol::ReconnectReply::HandoffPending { .. }
            | super::protocol::ReconnectReply::Resumed { .. }
            | super::protocol::ReconnectReply::MarkedUncertain { .. } => {
                Err(super::protocol::ReconnectTransportError::UnexpectedReply)
            }
        }
    }

    fn mark_uncertain(
        &mut self,
        session_id: &str,
        cause: &str,
    ) -> Result<super::protocol::ReconnectReply, super::protocol::ReconnectTransportError> {
        let reply = self.exchange(&super::protocol::ReconnectCommand::MarkUncertain {
            schema: core_reconnect::GUEST_RECONNECT_SCHEMA.to_owned(),
            session_id: session_id.to_owned(),
            cause: cause.to_owned(),
        })?;
        match &reply {
            super::protocol::ReconnectReply::MarkedUncertain { binding }
                if is_valid_binding_identity(binding, session_id, None) =>
            {
                Ok(reply)
            }
            super::protocol::ReconnectReply::Refused { .. } => Ok(reply),
            super::protocol::ReconnectReply::MarkedUncertain { .. }
            | super::protocol::ReconnectReply::Registered { .. }
            | super::protocol::ReconnectReply::Delivered { .. }
            | super::protocol::ReconnectReply::Buffered { .. }
            | super::protocol::ReconnectReply::HandoffPending { .. }
            | super::protocol::ReconnectReply::Resumed { .. }
            | super::protocol::ReconnectReply::Observed { .. } => {
                Err(super::protocol::ReconnectTransportError::UnexpectedReply)
            }
        }
    }
}

fn is_valid_binding_identity(
    binding: &core_reconnect::GuestSessionBinding,
    expected_session_id: &str,
    expected_guest_id: Option<&str>,
) -> bool {
    binding.schema == core_reconnect::GUEST_RECONNECT_SCHEMA
        && binding.session_id == expected_session_id
        && expected_guest_id.is_none_or(|guest_id| binding.guest_id == guest_id)
}

fn send_and_receive<S: std::io::Read + Write>(
    stream: &mut S,
    frame: &[u8],
    max_frame_bytes: u32,
) -> Result<Vec<u8>, super::protocol::ReconnectTransportError> {
    lattice_workflow_transport::write_frame(stream, frame)
        .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("reconnect frame write failed".into()))?;
    stream
        .flush()
        .map_err(|_| super::protocol::ReconnectTransportError::IoFailed("reconnect frame flush failed".into()))?;
    lattice_workflow_transport::read_frame(stream, max_frame_bytes).map_err(|failure| match failure {
        lattice_workflow_transport::FrameFailure::TooLarge
        | lattice_workflow_transport::FrameFailure::InvalidLength
        | lattice_workflow_transport::FrameFailure::Encoding => super::protocol::ReconnectTransportError::FrameTooLarge,
        lattice_workflow_transport::FrameFailure::InputEnded
        | lattice_workflow_transport::FrameFailure::ReadFailed
        | lattice_workflow_transport::FrameFailure::WriteFailed => {
            super::protocol::ReconnectTransportError::IoFailed("reconnect reply read failed".into())
        }
    })
}
