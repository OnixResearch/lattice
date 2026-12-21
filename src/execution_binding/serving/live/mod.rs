//! Live `lattice.serving-binding.v1` serving-owner port and server supporting
//! `mesh-llm`, `vllm`, `llamacpp-rpc`, `lemonade`, `omarchy-mlx`, and
//! `tt-model-owner` with privacy-band, token-envelope, revocation, and
//! freshness enforcement.

pub mod client;
pub mod server;

pub use client::LiveServingOwnerPort;
use lattice_core::execution_binding::serving::live as core_live;
pub use server::LiveRouteEntry;
pub use server::LiveServingOwnerServer;
pub use server::LiveServingRouteTable;
pub use server::LiveServingServerHandle;

/// Default socket I/O timeout in milliseconds.
pub const DEFAULT_IO_TIMEOUT_MS: u64 = 5_000;
/// Maximum socket I/O timeout in milliseconds.
pub const MAX_IO_TIMEOUT_MS: u64 = 60_000;
/// Maximum wire frame size in bytes.
pub const MAX_FRAME_BYTES: u32 = core_live::MAX_SERVING_FRAME_BYTES;

/// Transport endpoint for a live serving owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServingEndpoint {
    #[cfg(unix)]
    UnixSocket(std::path::PathBuf),
    LoopbackTcp(std::net::SocketAddr),
}

/// Validated configuration for [`LiveServingOwnerPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveServingConfig {
    pub endpoint: ServingEndpoint,
    pub policy: core_live::LiveServingPolicy,
    pub io_timeout_ms: u64,
    pub max_frame_bytes: u32,
}

impl LiveServingConfig {
    /// Construct a validated live serving configuration.
    pub fn new(
        endpoint: ServingEndpoint,
        policy: core_live::LiveServingPolicy,
        io_timeout_ms: u64,
        max_frame_bytes: u32,
    ) -> Result<Self, String> {
        let config = Self {
            endpoint,
            policy,
            io_timeout_ms,
            max_frame_bytes,
        };
        config.validate()?;
        Ok(config)
    }

    /// Re-validate all config bounds, policy bounds, and endpoint invariants fail-closed.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_IO_TIMEOUT_MS).contains(&self.io_timeout_ms) {
            return Err("live serving io_timeout_ms out of bounds".into());
        }
        if self.max_frame_bytes == 0 || self.max_frame_bytes > MAX_FRAME_BYTES {
            return Err("live serving max_frame_bytes out of bounds".into());
        }
        self.policy.validate().map_err(|reason| format!("live serving policy invalid: {reason:?}"))?;
        validate_endpoint(&self.endpoint)
    }

    /// Construct a configuration using default 5s timeout and 64 KiB frame bound.
    pub fn with_defaults(endpoint: ServingEndpoint, policy: core_live::LiveServingPolicy) -> Result<Self, String> {
        Self::new(endpoint, policy, DEFAULT_IO_TIMEOUT_MS, MAX_FRAME_BYTES)
    }
}

pub(crate) fn validate_endpoint(endpoint: &ServingEndpoint) -> Result<(), String> {
    match endpoint {
        #[cfg(unix)]
        ServingEndpoint::UnixSocket(path) => reject_symlink_path(path),
        ServingEndpoint::LoopbackTcp(addr) => {
            if !addr.ip().is_loopback() {
                return Err("live serving TCP endpoint must be loopback".into());
            }
            Ok(())
        }
    }
}

pub(crate) fn reject_symlink_path(path: &std::path::Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("live serving socket path must not be empty".into());
    }
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(ancestor)
            && meta.file_type().is_symlink()
        {
            return Err("live serving socket path or ancestor symlink refused".into());
        }
    }
    Ok(())
}

pub(crate) const fn to_locality(locality: core_live::WireLocality) -> animus_adapters::serving::Locality {
    match locality {
        core_live::WireLocality::Local => animus_adapters::serving::Locality::Local,
        core_live::WireLocality::PrivateRemote => animus_adapters::serving::Locality::PrivateRemote,
        core_live::WireLocality::HostedRemote => animus_adapters::serving::Locality::HostedRemote,
    }
}

pub(crate) const fn to_readiness(readiness: core_live::WireReadiness) -> animus_adapters::serving::Readiness {
    match readiness {
        core_live::WireReadiness::Absent => animus_adapters::serving::Readiness::Absent,
        core_live::WireReadiness::Unknown => animus_adapters::serving::Readiness::Unknown,
        core_live::WireReadiness::Loading => animus_adapters::serving::Readiness::Loading,
        core_live::WireReadiness::Ready => animus_adapters::serving::Readiness::Ready,
        core_live::WireReadiness::Draining => animus_adapters::serving::Readiness::Draining,
        core_live::WireReadiness::Unavailable => animus_adapters::serving::Readiness::Unavailable,
        core_live::WireReadiness::Stale => animus_adapters::serving::Readiness::Stale,
    }
}

pub(crate) const fn to_capability(capability: core_live::WireCapability) -> animus_adapters::mesh::Capability {
    match capability {
        core_live::WireCapability::Supported => animus_adapters::mesh::Capability::Supported,
        core_live::WireCapability::Unsupported => animus_adapters::mesh::Capability::Unsupported,
        core_live::WireCapability::Unknown => animus_adapters::mesh::Capability::Unknown,
    }
}

pub(crate) const fn to_capabilities(
    capabilities: core_live::WireCapabilities,
) -> animus_adapters::serving::CapabilitySet {
    animus_adapters::serving::CapabilitySet {
        text: to_capability(capabilities.text),
        tools: to_capability(capabilities.tools),
        streaming: to_capability(capabilities.streaming),
        structured_output: to_capability(capabilities.structured_output),
        developer_role: to_capability(capabilities.developer_role),
    }
}

pub(crate) const fn to_attestation(attestation: core_live::WireAttestation) -> animus_adapters::serving::Attestation {
    match attestation {
        core_live::WireAttestation::Claimed => animus_adapters::serving::Attestation::Claimed,
        core_live::WireAttestation::Observed => animus_adapters::serving::Attestation::Observed,
    }
}

pub(crate) const fn to_capacity_kind(kind: core_live::WireCapacityKind) -> animus_adapters::serving::CapacityKind {
    match kind {
        core_live::WireCapacityKind::RequestSlots => animus_adapters::serving::CapacityKind::RequestSlots,
        core_live::WireCapacityKind::QueueDepth => animus_adapters::serving::CapacityKind::QueueDepth,
        core_live::WireCapacityKind::KvCacheTokens => animus_adapters::serving::CapacityKind::KvCacheTokens,
        core_live::WireCapacityKind::RequestQuota => animus_adapters::serving::CapacityKind::RequestQuota,
        core_live::WireCapacityKind::TokenQuota => animus_adapters::serving::CapacityKind::TokenQuota,
        core_live::WireCapacityKind::FreeMemory => animus_adapters::serving::CapacityKind::FreeMemory,
    }
}

pub(crate) const fn to_capacity_unit(unit: core_live::WireCapacityUnit) -> animus_adapters::serving::CapacityUnit {
    match unit {
        core_live::WireCapacityUnit::Requests => animus_adapters::serving::CapacityUnit::Requests,
        core_live::WireCapacityUnit::Tokens => animus_adapters::serving::CapacityUnit::Tokens,
        core_live::WireCapacityUnit::Bytes => animus_adapters::serving::CapacityUnit::Bytes,
    }
}

pub(crate) const fn to_capacity_scope(scope: core_live::WireCapacityScope) -> animus_adapters::serving::CapacityScope {
    match scope {
        core_live::WireCapacityScope::Replica => animus_adapters::serving::CapacityScope::Replica,
        core_live::WireCapacityScope::Deployment => animus_adapters::serving::CapacityScope::Deployment,
        core_live::WireCapacityScope::Service => animus_adapters::serving::CapacityScope::Service,
        core_live::WireCapacityScope::Account => animus_adapters::serving::CapacityScope::Account,
    }
}

pub(crate) const fn to_capacity_origin(
    origin: core_live::WireCapacityOrigin,
) -> animus_adapters::serving::CapacityOrigin {
    match origin {
        core_live::WireCapacityOrigin::ServingOwner => animus_adapters::serving::CapacityOrigin::ServingOwner,
        core_live::WireCapacityOrigin::ProviderApi => animus_adapters::serving::CapacityOrigin::ProviderApi,
        core_live::WireCapacityOrigin::HostProbe => animus_adapters::serving::CapacityOrigin::HostProbe,
    }
}

pub(crate) const fn to_admission_offer(
    offer: core_live::WireAdmissionOffer,
) -> animus_adapters::serving::AdmissionOffer {
    match offer {
        core_live::WireAdmissionOffer::OwnerAdmission => animus_adapters::serving::AdmissionOffer::OwnerAdmission,
        core_live::WireAdmissionOffer::NotOffered => animus_adapters::serving::AdmissionOffer::NotOffered,
    }
}

pub(crate) const fn to_owner_rejection(
    rejection: core_live::WireOwnerRejection,
) -> animus_adapters::serving::OwnerRejection {
    match rejection {
        core_live::WireOwnerRejection::Saturated => animus_adapters::serving::OwnerRejection::Saturated,
        core_live::WireOwnerRejection::QuotaExhausted => animus_adapters::serving::OwnerRejection::QuotaExhausted,
        core_live::WireOwnerRejection::NotReady => animus_adapters::serving::OwnerRejection::NotReady,
        core_live::WireOwnerRejection::Draining => animus_adapters::serving::OwnerRejection::Draining,
        core_live::WireOwnerRejection::ModelNotLoaded => animus_adapters::serving::OwnerRejection::ModelNotLoaded,
        core_live::WireOwnerRejection::PolicyDenied => animus_adapters::serving::OwnerRejection::PolicyDenied,
        core_live::WireOwnerRejection::Unspecified => animus_adapters::serving::OwnerRejection::Unspecified,
    }
}
