//! Live Aspen compute allocation server backed by a bounded offer and
//! reservation ledger enforcing `molten.compute.offer.v1` pool capacities,
//! logical-tick expiry, and owner generation fencing.

use std::io::Write;

use lattice_core::execution_binding::lifecycle as core_lifecycle;
use lattice_core::execution_binding::model as core_model;

const ACCEPT_POLL_MS: u64 = 5;
const SERVER_IO_TIMEOUT_MS: u64 = 2_000;
/// Bounded to match `lattice_core::execution_binding::MAX_ITEMS` (128) so
/// `ReadbackProjection.row_count` never exceeds the validation ceiling.
const MAX_LEDGER_ALLOCATIONS: usize = 128;

/// One advertised capacity pool on an Aspen host offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspenPoolCapacity {
    pub pool_id: String,
    pub kind: core_model::PoolKind,
    pub authority_id: String,
    pub total_quantity: u64,
    pub reserved_quantity: u64,
}

/// Host compute capacity offer (`molten.compute.offer.v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspenHostOffer {
    pub host_id: String,
    pub host_incarnation: String,
    pub device_incarnation: String,
    pub revision: u64,
    pub topology_generation: u64,
    pub health: core_model::Health,
    pub label_authority: core_model::LabelAuthority,
    pub compatibility: core_model::OfferCompatibility,
    pub qualification_refs: Vec<String>,
    pub pools: Vec<AspenPoolCapacity>,
}

/// Authoritative in-memory Aspen compute ledger for live host serving & tests.
#[derive(Debug)]
pub struct AspenLedger {
    port_id: String,
    port_profile_ref: String,
    logical_now: u64,
    observation_sequence: u64,
    offers: std::collections::BTreeMap<String, AspenHostOffer>,
    allocations: std::collections::BTreeMap<String, core_model::AllocationRecord>,
}

impl AspenLedger {
    /// Construct a new Aspen ledger starting at `initial_logical_now`.
    #[must_use]
    pub fn new(port_id: String, port_profile_ref: String, initial_logical_now: u64) -> Self {
        Self {
            port_id,
            port_profile_ref,
            logical_now: initial_logical_now,
            observation_sequence: 0,
            offers: std::collections::BTreeMap::new(),
            allocations: std::collections::BTreeMap::new(),
        }
    }

    /// Register or update a host offer in the ledger.
    pub fn register_offer(&mut self, offer: AspenHostOffer) {
        let _previous = self.offers.insert(offer.host_id.clone(), offer);
    }

    /// Advance the ledger's logical clock tick.
    pub fn advance_logical_now(&mut self, new_logical_now: u64) {
        if new_logical_now > self.logical_now {
            self.logical_now = new_logical_now;
        }
    }

    /// Current logical clock tick.
    #[must_use]
    pub const fn logical_now(&self) -> u64 {
        self.logical_now
    }

    /// Handle one decoded Aspen port request deterministically.
    pub fn handle_request(&mut self, request: core_lifecycle::AspenPortRequest) -> core_lifecycle::AspenPortReply {
        match request {
            core_lifecycle::AspenPortRequest::Observe(query) => self.handle_observe(&query),
            core_lifecycle::AspenPortRequest::Reserve(reserve) => self.handle_reserve(&reserve),
            core_lifecycle::AspenPortRequest::Renew(renew) => self.handle_renew(&renew),
            core_lifecycle::AspenPortRequest::Release(release) => self.handle_release(&release),
        }
    }

    fn handle_observe(&mut self, query: &core_lifecycle::ObserveAllocationRequest) -> core_lifecycle::AspenPortReply {
        if let Err(rejection) = core_lifecycle::validate_observe_request(query) {
            return rejected(map_validation_rejection(rejection), "invalid observe query");
        }
        let Some(allocation) = self.allocations.get(&query.allocation_id).cloned() else {
            return core_lifecycle::AspenPortReply::NotFound {};
        };
        if allocation.host_id != query.host_id
            || allocation.consumer_id != query.consumer_id
            || allocation.attempt_id != query.attempt_id
        {
            return core_lifecycle::AspenPortReply::NotFound {};
        }
        let Some(observation) = self.build_observation(&allocation) else {
            return core_lifecycle::AspenPortReply::Unavailable {
                detail: "host offer unavailable".to_owned(),
            };
        };
        core_lifecycle::AspenPortReply::Observed {
            observation: Box::new(observation),
        }
    }

    fn handle_reserve(&mut self, request: &core_lifecycle::ReserveAllocationRequest) -> core_lifecycle::AspenPortReply {
        if let Err(rejection) = core_lifecycle::validate_reserve_request(request) {
            return rejected(map_validation_rejection(rejection), "reserve request validation failed");
        }
        if self.allocations.contains_key(&request.allocation_id) {
            return rejected(core_lifecycle::MutationRejection::AlreadyExists, "allocation already exists");
        }
        if self.allocations.len() >= MAX_LEDGER_ALLOCATIONS {
            return rejected(core_lifecycle::MutationRejection::Oversubscribed, "ledger allocation ceiling reached");
        }
        let Some(valid_until) = self.logical_now.checked_add(request.lease_ticks) else {
            return rejected(core_lifecycle::MutationRejection::InvalidRequest, "lease_ticks overflow");
        };
        let Some(offer) = self.offers.get_mut(&request.host_id) else {
            return rejected(core_lifecycle::MutationRejection::HostUnavailable, "unknown host offer");
        };
        if offer.health == core_model::Health::Unavailable {
            return rejected(core_lifecycle::MutationRejection::HostUnavailable, "host offer unavailable");
        }
        if !offer_has_unique_pools(offer) {
            return rejected(core_lifecycle::MutationRejection::HostUnavailable, "host offer has duplicate pool_id");
        }
        if request.offer_revision != offer.revision || request.topology_generation != offer.topology_generation {
            return rejected(
                core_lifecycle::MutationRejection::InvalidRequest,
                "offer revision or topology generation mismatch",
            );
        }
        if !can_satisfy_claims(offer, &request.claims, &request.authority_ids) {
            return rejected(core_lifecycle::MutationRejection::Oversubscribed, "pool capacity oversubscribed");
        }
        apply_pool_claims(offer, &request.claims);
        let record = build_allocation_record(request, offer, self.logical_now, valid_until);
        let _prev = self.allocations.insert(record.id.clone(), record.clone());
        let Some(observation) = self.build_observation(&record) else {
            return core_lifecycle::AspenPortReply::Unavailable {
                detail: "observation build failed".to_owned(),
            };
        };
        core_lifecycle::AspenPortReply::Reserved {
            observation: Box::new(observation),
        }
    }

    fn handle_renew(&mut self, request: &core_lifecycle::RenewAllocationRequest) -> core_lifecycle::AspenPortReply {
        if let Err(rejection) = core_lifecycle::validate_renew_request(request) {
            return rejected(map_validation_rejection(rejection), "invalid renew request");
        }
        let Some(existing) = self.allocations.get_mut(&request.allocation_id) else {
            return rejected(core_lifecycle::MutationRejection::NotFound, "allocation not found");
        };
        if existing.host_id != request.host_id
            || existing.consumer_id != request.consumer_id
            || existing.attempt_id != request.attempt_id
        {
            return rejected(core_lifecycle::MutationRejection::NotFound, "allocation identity mismatch");
        }
        if existing.status != core_model::ReservationStatus::Active {
            return rejected(core_lifecycle::MutationRejection::Expired, "allocation is not active");
        }
        if self.logical_now >= existing.valid_until {
            return rejected(core_lifecycle::MutationRejection::Expired, "allocation lease already expired");
        }
        if existing.owner_generation != request.expected_owner_generation {
            return rejected(
                core_lifecycle::MutationRejection::StaleOwnerGeneration,
                "stale owner generation on renew",
            );
        }
        if !self.offers.contains_key(&existing.host_id) {
            return rejected(core_lifecycle::MutationRejection::HostUnavailable, "host offer unavailable");
        }
        let Some(new_valid_until) = existing.valid_until.checked_add(request.additional_lease_ticks) else {
            return rejected(core_lifecycle::MutationRejection::InvalidRequest, "lease overflow");
        };
        let Some(next_owner_generation) = existing.owner_generation.checked_add(1) else {
            return rejected(core_lifecycle::MutationRejection::InvalidRequest, "owner_generation overflow");
        };
        let Some(next_charge_cursor) = existing.charge_cursor.checked_add(1) else {
            return rejected(core_lifecycle::MutationRejection::InvalidRequest, "charge_cursor overflow");
        };
        existing.valid_until = new_valid_until;
        existing.owner_generation = next_owner_generation;
        existing.charge_cursor = next_charge_cursor;
        existing.record_ref = digest_ref("aspen-alloc-renew", &existing.id, existing.owner_generation);
        let updated = existing.clone();
        let Some(observation) = self.build_observation(&updated) else {
            return core_lifecycle::AspenPortReply::Unavailable {
                detail: "observation build failed".to_owned(),
            };
        };
        core_lifecycle::AspenPortReply::Renewed {
            observation: Box::new(observation),
        }
    }

    fn handle_release(&mut self, request: &core_lifecycle::ReleaseAllocationRequest) -> core_lifecycle::AspenPortReply {
        if let Err(rejection) = core_lifecycle::validate_release_request(request) {
            return rejected(map_validation_rejection(rejection), "invalid release request");
        }
        let Some(existing) = self.allocations.get_mut(&request.allocation_id) else {
            return rejected(core_lifecycle::MutationRejection::NotFound, "allocation not found");
        };
        if existing.host_id != request.host_id
            || existing.consumer_id != request.consumer_id
            || existing.attempt_id != request.attempt_id
        {
            return rejected(core_lifecycle::MutationRejection::NotFound, "allocation identity mismatch");
        }
        if existing.owner_generation != request.expected_owner_generation {
            return rejected(
                core_lifecycle::MutationRejection::StaleOwnerGeneration,
                "stale owner generation on release",
            );
        }
        if existing.status == core_model::ReservationStatus::Released {
            return rejected(core_lifecycle::MutationRejection::Expired, "allocation already released");
        }
        if !self.offers.contains_key(&existing.host_id) {
            return rejected(core_lifecycle::MutationRejection::HostUnavailable, "host offer unavailable");
        }
        let Some(next_owner_generation) = existing.owner_generation.checked_add(1) else {
            return rejected(core_lifecycle::MutationRejection::InvalidRequest, "owner_generation overflow");
        };
        let claims = existing.claims.clone();
        let host_id = existing.host_id.clone();
        existing.status = core_model::ReservationStatus::Released;
        existing.owner_generation = next_owner_generation;
        existing.record_ref = digest_ref("aspen-alloc-release", &existing.id, existing.owner_generation);
        let released = existing.clone();
        if let Some(offer) = self.offers.get_mut(&host_id) {
            release_pool_claims(offer, &claims);
        }
        let Some(observation) = self.build_observation(&released) else {
            return core_lifecycle::AspenPortReply::Unavailable {
                detail: "observation build failed".to_owned(),
            };
        };
        core_lifecycle::AspenPortReply::Released {
            observation: Box::new(observation),
        }
    }

    fn build_observation(
        &mut self,
        allocation: &core_model::AllocationRecord,
    ) -> Option<core_model::ComputeAllocationObservation> {
        let offer = self.offers.get(&allocation.host_id)?;
        self.observation_sequence = self.observation_sequence.saturating_add(1);
        let row_count =
            u64::try_from(self.allocations.values().filter(|entry| entry.host_id == allocation.host_id).count().max(1))
                .ok()?;
        let claimed_pools = allocation
            .claims
            .iter()
            .filter_map(|claim| {
                offer.pools.iter().find(|pool| pool.pool_id == claim.pool_id).map(|pool| core_model::ClaimedPool {
                    pool_id: pool.pool_id.clone(),
                    kind: pool.kind,
                    authority_id: pool.authority_id.clone(),
                })
            })
            .collect::<Vec<_>>();
        Some(core_model::ComputeAllocationObservation {
            schema: core_model::OBSERVATION_SCHEMA.to_owned(),
            producer: core_model::ProducerCohort {
                allocation_label: core_model::ALLOCATION_LABEL.to_owned(),
                readback_label: core_model::READBACK_LABEL.to_owned(),
                offer_label: core_model::OFFER_LABEL.to_owned(),
                reservation_schema: core_model::RESERVATION_SCHEMA.to_owned(),
                offer_schema: core_model::OFFER_SCHEMA.to_owned(),
                time_domain: core_model::TIME_DOMAIN.to_owned(),
            },
            port: core_model::PortProvenance {
                port_id: self.port_id.clone(),
                port_profile_ref: self.port_profile_ref.clone(),
                observation_sequence: self.observation_sequence,
                provider_logical_now: Some(self.logical_now),
            },
            allocation: allocation.clone(),
            readback: core_model::ReadbackProjection {
                record_ref: digest_ref("aspen-readback", &allocation.id, self.observation_sequence),
                host_id: allocation.host_id.clone(),
                revision: offer.revision.max(allocation.offer_revision),
                is_fresh: true,
                health: offer.health,
                qualification_refs: offer.qualification_refs.clone(),
                row_count,
                row: core_model::ReadbackRow {
                    id: allocation.id.clone(),
                    consumer_id: allocation.consumer_id.clone(),
                    owner_generation: allocation.owner_generation,
                    granularity: allocation.granularity,
                    status: allocation.status,
                    is_logically_fenced: allocation.status != core_model::ReservationStatus::Released,
                    enforcement: allocation.enforcement,
                },
            },
            offer: Some(core_model::OfferPoolFacts {
                record_ref: digest_ref("aspen-offer", &offer.host_id, offer.revision),
                host_id: offer.host_id.clone(),
                host_incarnation: offer.host_incarnation.clone(),
                device_incarnation: offer.device_incarnation.clone(),
                revision: offer.revision,
                topology_generation: offer.topology_generation,
                health: offer.health,
                label_authority: offer.label_authority,
                compatibility: offer.compatibility.clone(),
                claimed_pools,
            }),
        })
    }
}

fn can_satisfy_claims(offer: &AspenHostOffer, claims: &[core_model::Claim], authority_ids: &[String]) -> bool {
    claims.iter().zip(authority_ids.iter()).all(|(claim, authority)| {
        offer.pools.iter().any(|pool| {
            pool.pool_id == claim.pool_id
                && pool.authority_id == *authority
                && pool.total_quantity.saturating_sub(pool.reserved_quantity) >= claim.quantity
        })
    })
}

fn offer_has_unique_pools(offer: &AspenHostOffer) -> bool {
    let unique = offer.pools.iter().map(|pool| pool.pool_id.as_str()).collect::<std::collections::BTreeSet<_>>();
    unique.len() == offer.pools.len()
}

fn map_validation_rejection(
    rejection: lattice_core::execution_binding::validation::ObservationRejection,
) -> core_lifecycle::MutationRejection {
    if matches!(
        rejection,
        lattice_core::execution_binding::validation::ObservationRejection::ProducerLabel { .. }
            | lattice_core::execution_binding::validation::ObservationRejection::Schema
    ) {
        core_lifecycle::MutationRejection::SchemaMismatch
    } else {
        core_lifecycle::MutationRejection::InvalidRequest
    }
}

fn apply_pool_claims(offer: &mut AspenHostOffer, claims: &[core_model::Claim]) {
    for claim in claims {
        if let Some(pool) = offer.pools.iter_mut().find(|pool| pool.pool_id == claim.pool_id) {
            pool.reserved_quantity = pool.reserved_quantity.saturating_add(claim.quantity);
        }
    }
}

fn release_pool_claims(offer: &mut AspenHostOffer, claims: &[core_model::Claim]) {
    for claim in claims {
        if let Some(pool) = offer.pools.iter_mut().find(|pool| pool.pool_id == claim.pool_id) {
            pool.reserved_quantity = pool.reserved_quantity.saturating_sub(claim.quantity);
        }
    }
}

fn build_allocation_record(
    request: &core_lifecycle::ReserveAllocationRequest,
    offer: &AspenHostOffer,
    logical_now: u64,
    valid_until: u64,
) -> core_model::AllocationRecord {
    core_model::AllocationRecord {
        record_ref: digest_ref("aspen-alloc-reserve", &request.allocation_id, request.owner_generation),
        schema: core_model::RESERVATION_SCHEMA.to_owned(),
        id: request.allocation_id.clone(),
        host_id: request.host_id.clone(),
        host_incarnation: offer.host_incarnation.clone(),
        device_incarnation: offer.device_incarnation.clone(),
        offer_revision: offer.revision,
        topology_generation: offer.topology_generation,
        charge_cursor: 1,
        charge_at: logical_now,
        valid_until,
        authority_ids: request.authority_ids.clone(),
        view_id: request.view_id.clone(),
        granularity: request.granularity,
        consumer_id: request.consumer_id.clone(),
        operation_id: request.operation_id.clone(),
        attempt_id: request.attempt_id.clone(),
        owner_generation: request.owner_generation,
        grant_ref: request.grant_ref.clone(),
        claims: request.claims.clone(),
        serving_allocation_id: request.serving_allocation_id.clone(),
        kind: request.kind,
        status: core_model::ReservationStatus::Active,
        enforcement: request.enforcement,
        activation_backend_ref: Some(format!("backend-ref:{}", request.allocation_id)),
    }
}

fn rejected(reason: core_lifecycle::MutationRejection, detail: &str) -> core_lifecycle::AspenPortReply {
    core_lifecycle::AspenPortReply::Rejected {
        reason,
        detail: detail.to_owned(),
    }
}

fn digest_ref(domain: &str, key: &str, sequence: u64) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    hasher.update(key.as_bytes());
    hasher.update(b"\0");
    hasher.update(&sequence.to_be_bytes());
    format!("blake3:{}", hasher.finalize().to_hex())
}

/// Handle to a running background [`AspenComputeServer`].
pub struct AspenServerHandle {
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ledger: std::sync::Arc<parking_lot::Mutex<AspenLedger>>,
    thread: Option<std::thread::JoinHandle<()>>,
    endpoint: super::AspenEndpoint,
}

impl AspenServerHandle {
    /// Endpoint clients connect to.
    #[must_use]
    pub fn endpoint(&self) -> super::AspenEndpoint {
        self.endpoint.clone()
    }

    /// Shared ledger handle (for advancing logical time or inspecting state).
    #[must_use]
    pub fn ledger(&self) -> std::sync::Arc<parking_lot::Mutex<AspenLedger>> {
        std::sync::Arc::clone(&self.ledger)
    }

    /// Stop the server loop and join its worker thread cleanly.
    pub fn shutdown(mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join();
        }
    }
}

impl Drop for AspenServerHandle {
    fn drop(&mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _joined = handle.join();
        }
    }
}

/// Live framed Aspen compute allocation server over Unix or loopback TCP sockets.
pub struct AspenComputeServer;

impl AspenComputeServer {
    /// Spawn a live Unix domain socket Aspen server (mode `0600`, symlink refused).
    #[cfg(unix)]
    pub fn spawn_unix(
        socket_path: std::path::PathBuf,
        ledger: AspenLedger,
    ) -> Result<AspenServerHandle, crate::execution_binding::ComputePortIssue> {
        super::reject_symlink_path(&socket_path)?;
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen unix listener bind failed",
            )
        })?;
        if std::fs::set_permissions(&socket_path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).is_err() {
            let _removed = std::fs::remove_file(&socket_path);
            return Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen unix listener chmod failed",
            ));
        }
        if listener.set_nonblocking(true).is_err() {
            let _removed = std::fs::remove_file(&socket_path);
            return Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen unix listener nonblocking failed",
            ));
        }
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared_ledger = std::sync::Arc::new(parking_lot::Mutex::new(ledger));
        let stop_flag = std::sync::Arc::clone(&stopped);
        let worker_ledger = std::sync::Arc::clone(&shared_ledger);
        let thread = std::thread::spawn(move || {
            serve_unix_loop(&listener, &stop_flag, &worker_ledger);
        });
        Ok(AspenServerHandle {
            stopped,
            ledger: shared_ledger,
            thread: Some(thread),
            endpoint: super::AspenEndpoint::UnixSocket(socket_path),
        })
    }

    /// Spawn a live loopback TCP Aspen server (`127.0.0.1:0` or explicit loopback).
    pub fn spawn_loopback_tcp(
        bind_addr: std::net::SocketAddr,
        ledger: AspenLedger,
    ) -> Result<AspenServerHandle, crate::execution_binding::ComputePortIssue> {
        if !bind_addr.ip().is_loopback() {
            return Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen server TCP bind must be loopback",
            ));
        }
        let listener = std::net::TcpListener::bind(bind_addr).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen TCP listener bind failed",
            )
        })?;
        let local_addr = listener.local_addr().map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen TCP listener local_addr failed",
            )
        })?;
        listener.set_nonblocking(true).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen TCP listener nonblocking failed",
            )
        })?;
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared_ledger = std::sync::Arc::new(parking_lot::Mutex::new(ledger));
        let stop_flag = std::sync::Arc::clone(&stopped);
        let worker_ledger = std::sync::Arc::clone(&shared_ledger);
        let thread = std::thread::spawn(move || {
            serve_tcp_loop(&listener, &stop_flag, &worker_ledger);
        });
        Ok(AspenServerHandle {
            stopped,
            ledger: shared_ledger,
            thread: Some(thread),
            endpoint: super::AspenEndpoint::LoopbackTcp(local_addr),
        })
    }
}

#[cfg(unix)]
fn serve_unix_loop(
    listener: &std::os::unix::net::UnixListener,
    stopped: &std::sync::atomic::AtomicBool,
    ledger: &parking_lot::Mutex<AspenLedger>,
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
                handle_connection(&mut stream, ledger);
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
    ledger: &parking_lot::Mutex<AspenLedger>,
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
                handle_connection(&mut stream, ledger);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(poll),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn handle_connection<S: std::io::Read + Write>(stream: &mut S, ledger: &parking_lot::Mutex<AspenLedger>) {
    let Ok(body) = lattice_workflow_transport::read_frame(stream, super::MAX_FRAME_BYTES) else {
        return;
    };
    let Ok(request) = serde_json::from_slice::<core_lifecycle::AspenPortRequest>(&body) else {
        return;
    };
    let reply = ledger.lock().handle_request(request);
    if let Ok(frame) = lattice_workflow_transport::encode_frame(&reply, super::MAX_FRAME_BYTES) {
        let _written = lattice_workflow_transport::write_frame(stream, &frame);
        let _flushed = stream.flush();
    }
}
