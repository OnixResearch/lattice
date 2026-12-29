//! Pure Lattice workflow decisions.
//!
//! This crate owns content-addressed values, expression mapping, control-flow
//! decisions, and Lattice schedule identity framing. It performs no filesystem,
//! process, network, persistence, clock, provider, or terminal effects.

#![forbid(unsafe_code)]

// r[impl lattice.architecture.core_crate]
// r[impl lattice.architecture.core_crate.pure]
pub mod agent_revision;
pub mod content_identity;
#[path = "control/flow.rs"]
pub mod control_flow;
// r[impl lattice.execution_binding.port_boundary]
pub mod execution_binding;
pub mod guest_reconnect;
#[path = "expression/dependencies.rs"]
pub mod mapping;
#[allow(
    unknown_lints,
    renamed_imports,
    clippy::useless_attribute,
    reason = "the compatibility name keeps the existing expression dependency API while the file uses a non-repeating module owner"
)]
pub use mapping as expression_dependencies;
pub mod expressions;
#[path = "frontier/planner.rs"]
pub mod scheduling;
pub mod temporal;
pub mod value;

pub use temporal::HeartbeatError;
pub use temporal::HeartbeatPolicy;
pub use temporal::HeartbeatRecord;
pub use temporal::HeartbeatStatus;
pub use temporal::RetryDecision;
pub use temporal::RetryError;
pub use temporal::RetryPolicy;
pub use temporal::ScatterError;
pub use temporal::ScatterItem;
pub use temporal::ScatterPlan;
pub use temporal::ScatterPolicy;
pub use temporal::ScatterSlice;
pub use temporal::SearchAttrError;
pub use temporal::SearchAttributeValue;
pub use temporal::SearchAttributes;
pub use temporal::SearchFilter;
pub use temporal::evaluate_heartbeat;
pub use temporal::evaluate_retry;
pub use temporal::matches_filters;
pub use temporal::plan_scatter;
