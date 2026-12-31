//! Read-only injected compute port for worker execution binding.
//!
//! Lattice obtains provider compute state only through
//! [`ComputeAllocationPort::observe_allocation`]. The trait has no reserve,
//! activate, drain, release, retire or probe method. The standalone CLI installs
//! [`UnavailableComputePort`], so a request that needs a provider allocation
//! fails closed before effects. An embedding host (for example a Kiln #49 host
//! composition or an Aspen client) supplies a real adapter through
//! `implementation_attempt::cli::run_command_with_ports`. Lattice adds no
//! Aspen crate, Preserves codec or sibling-path dependency for this boundary.

// r[impl lattice.execution_binding.port_boundary]
// r[impl lattice.execution_binding.port_boundary.scenario.read_only]

pub mod aspen;
pub mod aspen_iroh_exec;
pub mod format;
pub mod fs_cas_proof_store;
mod port;
pub mod serving;

pub use aspen::AllocationLifecycleReply;
pub use aspen::AspenComputeAllocationPort;
pub use aspen::AspenEndpoint;
pub use aspen::AspenPortConfig;
pub use aspen_iroh_exec::AspenIrohActionRequest;
pub use aspen_iroh_exec::AspenIrohCapturedExecOutcome;
pub use aspen_iroh_exec::AspenIrohCommandPlan;
pub use aspen_iroh_exec::AspenIrohExecError;
pub use aspen_iroh_exec::AspenIrohExecOutcome;
pub use aspen_iroh_exec::AspenIrohExecutionMode;
pub use aspen_iroh_exec::AspenIrohExecutorBridge;
pub use aspen_iroh_exec::BoundedCommandOutput;
pub use aspen_iroh_exec::BoundedCommandRunner;
pub use aspen_iroh_exec::ProcessBoundedCommandRunner;
pub use aspen_iroh_exec::SharedBoundedCommandRunner;
pub use aspen_iroh_exec::build_aspen_iroh_command_plan;
pub use fs_cas_proof_store::CA_BAO_16K_CHUNK_BYTES;
pub use fs_cas_proof_store::CA_BAO_16K_V1_SCHEME;
pub use fs_cas_proof_store::CAS_FORMAT_CA_BAO_16K_V1;
pub use fs_cas_proof_store::CAS_PROOF_ENVELOPE_SCHEMA_V1;
pub use fs_cas_proof_store::CaBao16kV1Outboard;
pub use fs_cas_proof_store::DEFAULT_KILN2_CAS_DIR;
pub use fs_cas_proof_store::FsCasProofStore;
pub use fs_cas_proof_store::LATTICE_CAS_DIR_ENV;
pub use fs_cas_proof_store::MAX_CAS_PROOF_RECORD_BYTES;
pub use fs_cas_proof_store::ShardedCasLookupOutcome;
pub use fs_cas_proof_store::ShardedCasProofEnvelope;
pub use fs_cas_proof_store::build_ca_bao_16k_v1_chunk_proof;
pub use fs_cas_proof_store::compute_ca_bao_16k_v1_outboard;
pub use fs_cas_proof_store::fs_cas_proof_cache;
pub use fs_cas_proof_store::fs_cas_proof_cache_from_env;
pub use fs_cas_proof_store::parse_and_verify_sharded_envelope;
pub use fs_cas_proof_store::sharded_proof_rel_path;
pub use fs_cas_proof_store::verify_ca_bao_16k_v1_chunk;
pub use fs_cas_proof_store::verify_ca_bao_16k_v1_outboard;
pub use lattice_workflow_contract::aspen_iroh::AspenIrohExecutorSpec;
pub use lattice_workflow_contract::aspen_iroh::AspenIrohSpecError;

/// The pure decision core, re-exported from `lattice-core`.
pub mod core {
    pub use lattice_core::execution_binding::*;
}

/// Most bytes of provider text a port issue may carry.
pub(crate) const MAX_ISSUE_DETAIL_BYTES: usize = 256;

/// Read-only observation of one declared allocation.
pub trait ComputeAllocationPort: Send {
    /// Observe the allocation. Never reserves, activates, releases or probes.
    fn observe_allocation(&mut self, query: &AllocationQuery) -> Result<AllocationReply, ComputePortIssue>;
}

/// Full compute allocation lifecycle boundary (`observe`, `reserve`, `renew`,
/// `release`) implemented by live Aspen compute ports while keeping
/// [`ComputeAllocationPort`] strictly read-only for observation consumers.
pub trait ComputeAllocationLifecyclePort: ComputeAllocationPort {
    /// Reserve compute capacity against a live Aspen host offer.
    fn reserve_allocation(
        &mut self,
        request: &lattice_core::execution_binding::lifecycle::ReserveAllocationRequest,
    ) -> Result<AllocationLifecycleReply, ComputePortIssue>;

    /// Renew an active compute allocation lease under an expected owner generation.
    fn renew_allocation(
        &mut self,
        request: &lattice_core::execution_binding::lifecycle::RenewAllocationRequest,
    ) -> Result<AllocationLifecycleReply, ComputePortIssue>;

    /// Release an active compute allocation and return its capacity to the host offer.
    fn release_allocation(
        &mut self,
        request: &lattice_core::execution_binding::lifecycle::ReleaseAllocationRequest,
    ) -> Result<AllocationLifecycleReply, ComputePortIssue>;
}

/// The dispatcher-declared allocation and the admitted Lattice attempt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AllocationQuery {
    pub allocation_id: String,
    pub host_id: String,
    pub consumer_id: String,
    pub attempt_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocationReply {
    Observed(Box<lattice_core::execution_binding::model::ComputeAllocationObservation>),
    NotFound,
    Unavailable { reason: PortUnavailableReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortUnavailableReason {
    ProviderNotConfigured,
    ProviderReportedUnavailable,
}

/// A transport-level failure. It never carries more than 256 bytes of
/// provider text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputePortIssue {
    pub kind: PortIssueKind,
    detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortIssueKind {
    Transport,
    Timeout,
    MalformedReply,
}

/// The standalone CLI's port: every observation is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnavailableComputePort;

/// Deterministic fixture port that replays scripted replies in order and
/// records every query. It is synthetic and never live evidence.
#[derive(Debug, Default)]
pub struct FixtureComputePort {
    replies: std::collections::VecDeque<Result<AllocationReply, ComputePortIssue>>,
    calls: Vec<AllocationQuery>,
}

/// Map one port result to the pure core's reading. `NotFound` rejects;
/// `Unavailable` and every transport issue block.
#[must_use]
pub fn reading(
    reply: &Result<AllocationReply, ComputePortIssue>,
) -> lattice_core::execution_binding::admission::ProviderReading<'_> {
    match reply {
        Ok(AllocationReply::Observed(observation)) => {
            lattice_core::execution_binding::admission::ProviderReading::Observed(observation)
        }
        Ok(AllocationReply::NotFound) => lattice_core::execution_binding::admission::ProviderReading::NotFound,
        Ok(AllocationReply::Unavailable { .. }) => {
            lattice_core::execution_binding::admission::ProviderReading::Unavailable
        }
        Err(_) => lattice_core::execution_binding::admission::ProviderReading::PortIssue,
    }
}
