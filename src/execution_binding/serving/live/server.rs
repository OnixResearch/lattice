//! Live serving-owner server backing `LiveServingOwnerPort` over Unix domain
//! or loopback TCP sockets for all six serving backends (`mesh-llm`, `vllm`,
//! `llamacpp-rpc`, `lemonade`, `omarchy-mlx`, `tt-model-owner`).

use std::io::Write;

use lattice_core::execution_binding::serving::live as core_live;

const ACCEPT_POLL_MS: u64 = 5;
const SERVER_IO_TIMEOUT_MS: u64 = 2_000;
const DEFAULT_GRANT_LEASE_TICKS: u64 = 30;

/// One live serving route registered with [`LiveServingRouteTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRouteEntry {
    pub backend: core_live::ServingBackend,
    pub service_id: String,
    pub endpoint_identity: String,
    pub deployment_id: String,
    pub deployment_generation: u64,
    pub locality: core_live::WireLocality,
    pub model_id: String,
    pub configuration_ref: String,
    pub attestation: core_live::WireAttestation,
    pub readiness: core_live::WireReadiness,
    pub capabilities: core_live::WireCapabilities,
    pub max_context_tokens: u32,
    pub max_output_tokens: u32,
    pub available_slots: u64,
    pub replica: Option<String>,
    pub resource_consumer_ref: Option<String>,
    pub admission_epoch: u64,
    pub policy_generation: Option<u64>,
    pub is_revoked: bool,
    pub observed_tick: u64,
    pub valid_until_tick: u64,
}

/// Authoritative route table for one live serving-owner server.
#[derive(Debug)]
pub struct LiveServingRouteTable {
    source_id: String,
    source_generation: u64,
    sequence: u64,
    now_tick: Option<u64>,
    grant_counter: u64,
    is_snapshot_revoked: bool,
    routes: std::collections::BTreeMap<String, LiveRouteEntry>,
}

impl LiveServingRouteTable {
    /// Create a route table at `initial_tick`.
    #[must_use]
    pub fn new(source_id: String, source_generation: u64, initial_tick: u64) -> Self {
        Self {
            source_id,
            source_generation,
            sequence: 0,
            now_tick: Some(initial_tick),
            grant_counter: 0,
            is_snapshot_revoked: false,
            routes: std::collections::BTreeMap::new(),
        }
    }

    /// Register or replace a live served route entry.
    pub fn register_route(&mut self, entry: LiveRouteEntry) {
        let _previous = self.routes.insert(entry.service_id.clone(), entry);
    }

    /// Set the owner's current logical clock tick (`None` simulates unknown freshness).
    pub fn set_now_tick(&mut self, now_tick: Option<u64>) {
        self.now_tick = now_tick;
    }

    /// Revoke a specific service assertion fail-closed.
    pub fn revoke_service(&mut self, service_id: &str) {
        if let Some(entry) = self.routes.get_mut(service_id) {
            entry.is_revoked = true;
            entry.admission_epoch = entry.admission_epoch.saturating_add(1);
        }
    }

    /// Revoke the entire snapshot source fail-closed.
    pub fn revoke_all(&mut self) {
        self.is_snapshot_revoked = true;
    }

    /// Advance a service's admission epoch (revoking previously issued grants).
    pub fn advance_admission_epoch(&mut self, service_id: &str) {
        if let Some(entry) = self.routes.get_mut(service_id) {
            entry.admission_epoch = entry.admission_epoch.saturating_add(1);
        }
    }

    /// Handle one framed `LiveServingRequest`.
    pub fn handle_request(&mut self, request: core_live::LiveServingRequest) -> core_live::LiveServingReply {
        match request {
            core_live::LiveServingRequest::ObserveSnapshot { schema, service_id, .. } => {
                self.handle_observe(&schema, &service_id)
            }
            core_live::LiveServingRequest::AdmitRequest {
                schema,
                request_id,
                service_id,
                deployment_id,
                deployment_generation,
                model_id,
                configuration_ref,
                input_tokens,
                output_tokens,
                replica,
                policy_generation,
            } => self.handle_admit(AdmitArgs {
                schema,
                request_id,
                service_id,
                deployment_id,
                deployment_generation,
                model_id,
                configuration_ref,
                input_tokens,
                output_tokens,
                replica,
                policy_generation,
            }),
            core_live::LiveServingRequest::Recheck {
                schema,
                service_id,
                policy_generation,
                ..
            } => self.handle_recheck(&schema, &service_id, policy_generation),
        }
    }

    fn handle_observe(&mut self, schema: &str, service_id: &str) -> core_live::LiveServingReply {
        if schema != lattice_core::execution_binding::serving::DECLARATION_SCHEMA {
            return core_live::LiveServingReply::Unavailable {
                detail: "schema mismatch".to_owned(),
            };
        }
        let Some(entry) = self.routes.get(service_id).cloned() else {
            return core_live::LiveServingReply::Unavailable {
                detail: "service not registered".to_owned(),
            };
        };
        self.sequence = self.sequence.saturating_add(1);
        let observed_tick = entry.observed_tick;
        let wire_service = core_live::WireServiceAssertion {
            service_id: entry.service_id,
            endpoint_identity: entry.endpoint_identity,
            deployment_id: entry.deployment_id,
            deployment_generation: entry.deployment_generation,
            locality: entry.locality,
            model_id: Some(entry.model_id),
            configuration_ref: Some(entry.configuration_ref),
            attestation: entry.attestation,
            readiness: entry.readiness,
            capabilities: entry.capabilities,
            max_context_tokens: Some(entry.max_context_tokens),
            max_output_tokens: Some(entry.max_output_tokens),
            capacity: vec![core_live::WireCapacityEntry {
                kind: core_live::WireCapacityKind::RequestSlots,
                unit: core_live::WireCapacityUnit::Requests,
                scope: core_live::WireCapacityScope::Deployment,
                origin: core_live::WireCapacityOrigin::ServingOwner,
                value: Some(entry.available_slots),
                observed_tick,
                valid_until_tick: entry.valid_until_tick,
            }],
            admission: core_live::WireAdmissionOffer::OwnerAdmission,
            replica: entry.replica,
            resource_consumer_ref: entry.resource_consumer_ref,
            is_revoked: entry.is_revoked,
        };
        core_live::LiveServingReply::Snapshot(Box::new(core_live::WireSnapshotAssertion {
            schema: lattice_core::execution_binding::serving::DECLARATION_SCHEMA.to_owned(),
            backend: entry.backend,
            source_id: self.source_id.clone(),
            source_generation: self.source_generation,
            sequence: self.sequence,
            observed_tick,
            valid_until_tick: entry.valid_until_tick,
            now_tick: self.now_tick,
            is_revoked: self.is_snapshot_revoked || entry.is_revoked,
            services: vec![wire_service],
        }))
    }

    fn handle_admit(&mut self, args: AdmitArgs) -> core_live::LiveServingReply {
        if args.schema != lattice_core::execution_binding::serving::DECLARATION_SCHEMA {
            return core_live::LiveServingReply::Unavailable {
                detail: "schema mismatch".to_owned(),
            };
        }
        let Some(entry) = self.routes.get_mut(&args.service_id) else {
            return core_live::LiveServingReply::Unavailable {
                detail: "service not registered".to_owned(),
            };
        };
        let backend = entry.backend;
        if self.is_snapshot_revoked || entry.is_revoked {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::PolicyDenied,
            });
        }
        if entry.readiness != core_live::WireReadiness::Ready {
            let reason = if entry.readiness == core_live::WireReadiness::Draining {
                core_live::WireOwnerRejection::Draining
            } else {
                core_live::WireOwnerRejection::NotReady
            };
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected { reason });
        }
        if entry.available_slots == 0 {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::Saturated,
            });
        }
        if entry.deployment_id != args.deployment_id
            || entry.deployment_generation != args.deployment_generation
            || entry.model_id != args.model_id
            || entry.configuration_ref != args.configuration_ref
        {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::ModelNotLoaded,
            });
        }
        let Some(envelope) = core_live::TokenEnvelopeLimit::new(
            entry.max_context_tokens,
            entry.max_output_tokens,
            entry.max_context_tokens,
        ) else {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::PolicyDenied,
            });
        };
        if !envelope.admits(args.input_tokens, args.output_tokens) {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::PolicyDenied,
            });
        }
        let Some(now_tick) = self.now_tick else {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::NotReady,
            });
        };
        if now_tick < entry.observed_tick || now_tick >= entry.valid_until_tick {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::NotReady,
            });
        }
        let issued_tick = now_tick;
        let Some(lease_end) = issued_tick.checked_add(DEFAULT_GRANT_LEASE_TICKS) else {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::PolicyDenied,
            });
        };
        let valid_until_tick = lease_end.min(entry.valid_until_tick);
        if valid_until_tick <= issued_tick {
            return admit_reply(backend, core_live::WireAdmitDecision::Rejected {
                reason: core_live::WireOwnerRejection::NotReady,
            });
        }
        entry.available_slots = entry.available_slots.saturating_sub(1);
        self.grant_counter = self.grant_counter.saturating_add(1);
        let grant_ref = format!("grant-{}-{}", backend.as_str(), self.grant_counter);
        let grant = core_live::WireGrantAssertion {
            grant_ref,
            request_id: args.request_id,
            service_id: entry.service_id.clone(),
            deployment_id: entry.deployment_id.clone(),
            deployment_generation: entry.deployment_generation,
            model_id: entry.model_id.clone(),
            configuration_ref: entry.configuration_ref.clone(),
            admission_epoch: entry.admission_epoch,
            issued_tick,
            valid_until_tick,
            now_tick: self.now_tick,
            locality: entry.locality,
            max_context_tokens: entry.max_context_tokens,
            max_output_tokens: entry.max_output_tokens,
            replica: args.replica.or_else(|| entry.replica.clone()),
            policy_generation: entry.policy_generation.or(args.policy_generation),
            is_revoked: entry.is_revoked,
        };
        admit_reply(backend, core_live::WireAdmitDecision::Granted(Box::new(grant)))
    }

    fn handle_recheck(
        &self,
        schema: &str,
        service_id: &str,
        requested_policy_generation: Option<u64>,
    ) -> core_live::LiveServingReply {
        if schema != lattice_core::execution_binding::serving::DECLARATION_SCHEMA {
            return core_live::LiveServingReply::Unavailable {
                detail: "schema mismatch".to_owned(),
            };
        }
        let Some(entry) = self.routes.get(service_id) else {
            return core_live::LiveServingReply::Unavailable {
                detail: "service not registered".to_owned(),
            };
        };
        core_live::LiveServingReply::Recheck {
            schema: lattice_core::execution_binding::serving::DECLARATION_SCHEMA.to_owned(),
            backend: entry.backend,
            current: Box::new(core_live::WireCurrentAssertion {
                service_id: entry.service_id.clone(),
                endpoint_identity: entry.endpoint_identity.clone(),
                deployment_id: entry.deployment_id.clone(),
                deployment_generation: entry.deployment_generation,
                model_id: entry.model_id.clone(),
                configuration_ref: entry.configuration_ref.clone(),
                readiness: entry.readiness,
                locality: entry.locality,
                admission_epoch: entry.admission_epoch,
                valid_until_tick: entry.valid_until_tick,
                now_tick: self.now_tick,
                policy_generation: entry.policy_generation.or(requested_policy_generation),
                is_revoked: self.is_snapshot_revoked || entry.is_revoked,
            }),
        }
    }
}

struct AdmitArgs {
    schema: String,
    request_id: String,
    service_id: String,
    deployment_id: String,
    deployment_generation: u64,
    model_id: String,
    configuration_ref: String,
    input_tokens: u32,
    output_tokens: u32,
    replica: Option<String>,
    policy_generation: Option<u64>,
}

fn admit_reply(
    backend: core_live::ServingBackend,
    decision: core_live::WireAdmitDecision,
) -> core_live::LiveServingReply {
    core_live::LiveServingReply::Admit {
        schema: lattice_core::execution_binding::serving::DECLARATION_SCHEMA.to_owned(),
        backend,
        decision,
    }
}

/// Handle to a running background [`LiveServingOwnerServer`].
pub struct LiveServingServerHandle {
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    table: std::sync::Arc<parking_lot::Mutex<LiveServingRouteTable>>,
    thread: Option<std::thread::JoinHandle<()>>,
    endpoint: super::ServingEndpoint,
}

impl LiveServingServerHandle {
    /// Endpoint clients connect to.
    #[must_use]
    pub fn endpoint(&self) -> super::ServingEndpoint {
        self.endpoint.clone()
    }

    /// Shared route table handle for dynamic updates, revocations, or clock advances.
    #[must_use]
    pub fn table(&self) -> std::sync::Arc<parking_lot::Mutex<LiveServingRouteTable>> {
        std::sync::Arc::clone(&self.table)
    }

    /// Stop the server loop cleanly.
    pub fn shutdown(mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join();
        }
    }
}

impl Drop for LiveServingServerHandle {
    fn drop(&mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join();
        }
    }
}

/// Live framed serving-owner server over Unix or loopback TCP sockets.
pub struct LiveServingOwnerServer;

impl LiveServingOwnerServer {
    /// Spawn a live Unix domain socket serving-owner server (mode `0600`, symlink refused).
    #[cfg(unix)]
    pub fn spawn_unix(
        socket_path: std::path::PathBuf,
        table: LiveServingRouteTable,
    ) -> Result<LiveServingServerHandle, String> {
        super::reject_symlink_path(&socket_path)?;
        let listener =
            std::os::unix::net::UnixListener::bind(&socket_path).map_err(|_| "serving unix listener bind failed")?;
        if std::fs::set_permissions(&socket_path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).is_err() {
            let _removed = std::fs::remove_file(&socket_path);
            return Err("serving unix listener chmod failed".into());
        }
        if listener.set_nonblocking(true).is_err() {
            let _removed = std::fs::remove_file(&socket_path);
            return Err("serving unix listener nonblocking failed".into());
        }
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = std::sync::Arc::new(parking_lot::Mutex::new(table));
        let stop_flag = std::sync::Arc::clone(&stopped);
        let worker_table = std::sync::Arc::clone(&shared);
        let thread = std::thread::spawn(move || {
            serve_unix_loop(&listener, &stop_flag, &worker_table);
        });
        Ok(LiveServingServerHandle {
            stopped,
            table: shared,
            thread: Some(thread),
            endpoint: super::ServingEndpoint::UnixSocket(socket_path),
        })
    }

    /// Spawn a live loopback TCP serving-owner server.
    pub fn spawn_loopback_tcp(
        bind_addr: std::net::SocketAddr,
        table: LiveServingRouteTable,
    ) -> Result<LiveServingServerHandle, String> {
        if !bind_addr.ip().is_loopback() {
            return Err("serving TCP bind must be loopback".into());
        }
        let listener = std::net::TcpListener::bind(bind_addr).map_err(|_| "serving TCP listener bind failed")?;
        let local_addr = listener.local_addr().map_err(|_| "serving TCP local_addr failed")?;
        listener.set_nonblocking(true).map_err(|_| "serving TCP nonblocking failed")?;
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = std::sync::Arc::new(parking_lot::Mutex::new(table));
        let stop_flag = std::sync::Arc::clone(&stopped);
        let worker_table = std::sync::Arc::clone(&shared);
        let thread = std::thread::spawn(move || {
            serve_tcp_loop(&listener, &stop_flag, &worker_table);
        });
        Ok(LiveServingServerHandle {
            stopped,
            table: shared,
            thread: Some(thread),
            endpoint: super::ServingEndpoint::LoopbackTcp(local_addr),
        })
    }
}

#[cfg(unix)]
fn serve_unix_loop(
    listener: &std::os::unix::net::UnixListener,
    stopped: &std::sync::atomic::AtomicBool,
    table: &parking_lot::Mutex<LiveServingRouteTable>,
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
                handle_connection(&mut stream, table);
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
    table: &parking_lot::Mutex<LiveServingRouteTable>,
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
                handle_connection(&mut stream, table);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(poll),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn handle_connection<S: std::io::Read + Write>(stream: &mut S, table: &parking_lot::Mutex<LiveServingRouteTable>) {
    let Ok(body) = lattice_workflow_transport::read_frame(stream, super::MAX_FRAME_BYTES) else {
        return;
    };
    let Ok(request) = serde_json::from_slice::<core_live::LiveServingRequest>(&body) else {
        return;
    };
    let reply = table.lock().handle_request(request);
    if let Ok(frame) = lattice_workflow_transport::encode_frame(&reply, super::MAX_FRAME_BYTES) {
        let _written = lattice_workflow_transport::write_frame(stream, &frame);
        let _flushed = stream.flush();
    }
}
