//! Bounded advisory memoization for immutable DAG node results.
//!
//! The core owns deterministic identity and retention decisions. The store owns
//! synchronization, bounded storage, executor calls, and deferred release.

// r[impl lattice.node_result_cache.verification]
pub mod core;
pub mod iroh_cas_memo;
mod store;

pub use core::Config;
pub use core::ConfigError;
pub use core::Key;
pub use core::ProjectionError;
pub use core::RequestProjection;
pub use core::project_key;

pub use iroh_cas_memo::ExecuteNodeReason;
pub use iroh_cas_memo::IROH_CAS_MEMO_ENTRY_SCHEMA;
pub use iroh_cas_memo::IROH_ONLY_TRANSPORT;
pub use iroh_cas_memo::IrohCasMemoEntryV1;
pub use iroh_cas_memo::IrohCasMemoError;
pub use iroh_cas_memo::IrohCasMemoStore;
pub use iroh_cas_memo::IrohCasMeshConfig;
pub use iroh_cas_memo::IrohCasPeerConfig;
pub use iroh_cas_memo::MANTLE_CAS_PEERS_SCHEMA;
pub use iroh_cas_memo::MemoEarlyCutoffDecision;
pub use iroh_cas_memo::compute_b3_digest;
pub use iroh_cas_memo::format_cache_key;
pub use iroh_cas_memo::is_valid_b3_digest;
pub use iroh_cas_memo::parse_mantle_cas_mesh_json;
pub use iroh_cas_memo::parse_mantle_cas_peers_json;

pub use store::Error;
pub use store::InsertReport;
pub use store::Inserted;
pub use store::Memoizer;
