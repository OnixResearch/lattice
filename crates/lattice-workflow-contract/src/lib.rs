//! Versioned workflow request and observation contract for Lattice consumers.
//!
//! This crate owns bounded wire values, deterministic BLAKE3 identities, and
//! pure admission decisions. It performs no workflow execution, persistence,
//! transport, credential access, clock access, filesystem access, or provider
//! calls. Lattice remains the workflow runtime owner. Consumers retain their
//! domain state, authority, outcome policy, and evidence claims.

#![no_std]
#![forbid(unsafe_code)]
#![allow(
    unknown_lints,
    reason = "the transport deny-all runner compiles this dependency without loading its Dylint driver"
)]

extern crate alloc;

// r[impl lattice.workflow_interchange.contract]
mod admission;
mod identity;
mod model;
mod observation;
#[path = "rising/tide.rs"]
pub mod rising_tide;

pub use admission::validate_accepted;
pub use admission::validate_control_request;
pub use admission::validate_log_read_request;
pub use admission::validate_profile;
pub use admission::validate_request;
pub use identity::graph_identity;
pub use identity::observation_identity;
pub use identity::profile_identity;
pub use identity::request_identity;
pub use model::*;
pub use observation::validate_observation;
pub use rising_tide::EvidenceProvenanceClass;
pub use rising_tide::HostEndpointObservation;
pub use rising_tide::RISING_TIDE_GATE_SCHEMA;
pub use rising_tide::RisingTideGateVerdict;
pub use rising_tide::RisingTidePromotionGate;
pub use rising_tide::RisingTideViolation;
pub use rising_tide::RisingTideViolationCode;
pub use rising_tide::StageEvidenceObservation;
pub use rising_tide::StageExecutionStatus;
pub use rising_tide::evaluate_rising_tide_promotion_gate;
pub use rising_tide::is_forbidden_shell_glue_executable;

#[cfg(test)]
mod tests;
