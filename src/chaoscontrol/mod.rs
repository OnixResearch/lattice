//! Opt-in deterministic simulation exploration profile (`chaoscontrol.explore`)
//! on the existing guarded `process` operation route.
//!
//! This module declares the closed operation contract, argument validation, and
//! catalog/instance authoring (`route`), and implements the thin imperative
//! process-request builder and fail-closed `chaoscontrol.run-summary.v1` /
//! `chaoscontrol.campaign-summary.v1` /
//! `chaoscontrol.explorer-repeatability-gate.v1` observation classifier
//! (`worker`). Admission, durable start, effect authority, process execution,
//! and workflow scheduling remain with the existing operation and engine
//! owners.

pub mod route;
mod types;
pub mod worker;

#[cfg(test)]
mod tests;

pub use route::BOUNDS;
pub use route::BoundedCampaignSeeds;
pub use route::BoundedMaxFrontier;
pub use route::BoundedMemoryMb;
pub use route::BoundedTimeoutSecs;
pub use route::BoundedVmCount;
pub use route::BoundedWorkersPerSeed;
pub use route::CAMPAIGN_METHOD;
pub use route::CAMPAIGN_SUMMARY_SCHEMA;
pub use route::ChaoscontrolMethod;
pub use route::METHOD;
pub use route::NormalizedAbsPath;
pub use route::PinnedBlake3Identity;
pub use route::REPEATABILITY_GATE_METHOD;
pub use route::REPEATABILITY_GATE_SCHEMA;
pub use route::RUNTIME_KEY;
pub use route::RUNTIME_KIND;
pub use route::SUMMARY_SCHEMA;
pub use route::ScenarioFamily;
pub use route::TYPE_ID;
pub use route::ValidatedSeedSet;
pub use route::WorkloadName;
pub use worker::FrontierPolicy;
pub use worker::NonEmptyNonClaims;

/// Refusals of the `chaoscontrol.explore` operation profile.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum Error {
    #[error("chaoscontrol invocation arguments are malformed or outside the closed contract")]
    InvalidArguments,
    #[error("chaoscontrol artifact is missing, linked, unbounded, or unreadable")]
    ArtifactUnavailable,
    #[error("chaoscontrol artifact content identity does not match the pinned BLAKE3 digest")]
    IdentityMismatch,
    #[error("chaoscontrol output directory is unsafe or could not be created")]
    UnsafeOutputDir,
    #[error("chaoscontrol catalog or instance could not be authored")]
    CatalogAuthoring,
}
