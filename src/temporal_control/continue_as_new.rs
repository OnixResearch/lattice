//! `#58` First-class `Continue-As-New` generation ledger backed by `redb`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition, TableError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{TEMPORAL_CONTROL_DB_FILE, open_redb_file};

/// Minimum allowed value for [`ContinueAsNewPolicy::max_generations`].
pub const MIN_MAX_GENERATIONS: u32 = 1;
/// Maximum allowed value for [`ContinueAsNewPolicy::max_generations`].
pub const MAX_MAX_GENERATIONS: u32 = 100;

const CAN_EDGES_BY_PARENT: TableDefinition<u64, &[u8]> =
    TableDefinition::new("temporal_can_edges_by_parent_v1");
const CAN_PARENT_BY_CHILD: TableDefinition<u64, u64> =
    TableDefinition::new("temporal_can_parent_by_child_v1");
const CAN_HANDOFF_INPUTS: TableDefinition<u64, &[u8]> =
    TableDefinition::new("temporal_can_handoff_inputs_v1");
const CAN_COUNTERS: TableDefinition<&str, u64> = TableDefinition::new("temporal_can_counters_v1");

const NEXT_CHILD_RUN_ID_KEY: &str = "next_child_run_id";

/// Policy governing admission of `Continue-As-New` generation handoffs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinueAsNewPolicy {
    /// Maximum generation index bound (`1..=100`).
    pub max_generations: u32,
    /// Whether an explicit operator approval flag is required before admitting the handoff.
    pub require_operator_approval: bool,
}

impl ContinueAsNewPolicy {
    /// Constructs and validates a [`ContinueAsNewPolicy`].
    pub fn new(
        max_generations: u32,
        require_operator_approval: bool,
    ) -> Result<Self, ContinueAsNewError> {
        let policy = Self {
            max_generations,
            require_operator_approval,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Validates that `max_generations` is within `1..=100`.
    pub fn validate(&self) -> Result<(), ContinueAsNewError> {
        if !(MIN_MAX_GENERATIONS..=MAX_MAX_GENERATIONS).contains(&self.max_generations) {
            return Err(ContinueAsNewError::InvalidPolicy {
                max_generations: self.max_generations,
            });
        }
        Ok(())
    }
}

/// Input payload describing a requested `Continue-As-New` transition from a parent run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinueAsNewHandoff {
    pub parent_run_id: u64,
    pub workflow_name: String,
    pub workflow_revision: String,
    pub generation_index: u32,
    pub remaining_budget_units: u64,
    pub next_inputs: serde_json::Value,
    pub operator_approved: bool,
}

/// Immutable persisted generation link recorded when a handoff is admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationEdge {
    pub parent_run_id: u64,
    pub child_run_id: u64,
    pub workflow_name: String,
    pub workflow_revision: String,
    pub generation_index: u32,
    pub remaining_budget_units: u64,
    pub handoff_blake3: String,
}

/// Errors returned by [`ContinueAsNewLedger`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ContinueAsNewError {
    #[error(
        "invalid continue-as-new policy: max_generations={max_generations} must be in {MIN_MAX_GENERATIONS}..={MAX_MAX_GENERATIONS}"
    )]
    InvalidPolicy { max_generations: u32 },
    #[error("invalid continue-as-new handoff: {0}")]
    InvalidHandoff(String),
    #[error(
        "max generations reached: generation_index={generation_index} >= max_generations={max_generations}"
    )]
    MaxGenerationsReached {
        generation_index: u32,
        max_generations: u32,
    },
    #[error("remaining budget exhausted for parent run {parent_run_id}")]
    BudgetExhausted { parent_run_id: u64 },
    #[error("operator approval required to continue parent run {parent_run_id}")]
    ApprovalRequired { parent_run_id: u64 },
    #[error("parent run {parent_run_id} has already continued to a child generation")]
    AlreadyContinued { parent_run_id: u64 },
    #[error("child run id space exhausted (u64::MAX reached)")]
    RunIdExhausted,
    #[error("allocated child run id {child_run_id} is already occupied")]
    ChildRunIdOccupied { child_run_id: u64 },
    #[error("lineage consistency violation: {0}")]
    LineageConsistencyViolation(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// Durable `redb`-backed ledger of `Continue-As-New` generation transitions.
#[derive(Clone)]
pub struct ContinueAsNewLedger {
    db: Arc<Database>,
}

impl ContinueAsNewLedger {
    /// Opens or creates the ledger at `<data_dir>/temporal_control.redb`.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, ContinueAsNewError> {
        let db_path = data_dir.as_ref().join(TEMPORAL_CONTROL_DB_FILE);
        Self::open_path(db_path)
    }

    /// Opens or creates the ledger at an explicit `redb` file path.
    pub fn open_path(db_path: impl AsRef<Path>) -> Result<Self, ContinueAsNewError> {
        let db = open_redb_file(db_path.as_ref()).map_err(ContinueAsNewError::Storage)?;
        Self::from_database(db)
    }

    /// Wraps an already-opened `redb` database handle.
    pub fn from_database(db: Arc<Database>) -> Result<Self, ContinueAsNewError> {
        let txn = db
            .begin_write()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        {
            let _ = txn
                .open_table(CAN_EDGES_BY_PARENT)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(CAN_PARENT_BY_CHILD)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(CAN_HANDOFF_INPUTS)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(CAN_COUNTERS)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        }
        txn.commit()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        Ok(Self { db })
    }

    /// Atomically validates policy/budget/approval/uniqueness invariants, allocates the next
    /// deterministic `child_run_id`, and persists an immutable [`GenerationEdge`].
    pub fn admit_next_generation(
        &self,
        handoff: ContinueAsNewHandoff,
        policy: &ContinueAsNewPolicy,
    ) -> Result<GenerationEdge, ContinueAsNewError> {
        policy.validate()?;

        if handoff.workflow_name.trim().is_empty() {
            return Err(ContinueAsNewError::InvalidHandoff(
                "workflow_name must not be empty".to_string(),
            ));
        }
        if handoff.workflow_revision.trim().is_empty() {
            return Err(ContinueAsNewError::InvalidHandoff(
                "workflow_revision must not be empty".to_string(),
            ));
        }
        if handoff.generation_index >= policy.max_generations {
            return Err(ContinueAsNewError::MaxGenerationsReached {
                generation_index: handoff.generation_index,
                max_generations: policy.max_generations,
            });
        }
        if handoff.remaining_budget_units == 0 {
            return Err(ContinueAsNewError::BudgetExhausted {
                parent_run_id: handoff.parent_run_id,
            });
        }
        if policy.require_operator_approval && !handoff.operator_approved {
            return Err(ContinueAsNewError::ApprovalRequired {
                parent_run_id: handoff.parent_run_id,
            });
        }

        let inputs_bytes = serde_json::to_vec(&handoff.next_inputs)
            .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;
        let handoff_blake3 = compute_handoff_blake3(&handoff, &inputs_bytes);

        let txn = self
            .db
            .begin_write()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;

        let edge = {
            let mut edges = txn
                .open_table(CAN_EDGES_BY_PARENT)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            let mut parent_by_child = txn
                .open_table(CAN_PARENT_BY_CHILD)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            let mut handoff_inputs = txn
                .open_table(CAN_HANDOFF_INPUTS)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            let mut counters = txn
                .open_table(CAN_COUNTERS)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;

            if edges
                .get(handoff.parent_run_id)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
                .is_some()
            {
                return Err(ContinueAsNewError::AlreadyContinued {
                    parent_run_id: handoff.parent_run_id,
                });
            }

            // If parent_run_id itself arrived via an earlier Continue-As-New edge, verify
            // monotonic generation increment, strict budget decrement, and workflow continuity.
            if let Some(grandparent_guard) = parent_by_child
                .get(handoff.parent_run_id)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
            {
                let grandparent_id = grandparent_guard.value();
                drop(grandparent_guard);
                if let Some(prev_raw) = edges
                    .get(grandparent_id)
                    .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
                {
                    let prev_edge: GenerationEdge = serde_json::from_slice(prev_raw.value())
                        .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;
                    drop(prev_raw);
                    if prev_edge.workflow_name != handoff.workflow_name {
                        return Err(ContinueAsNewError::LineageConsistencyViolation(format!(
                            "parent run {} belongs to workflow '{}', cannot continue as '{}'",
                            handoff.parent_run_id, prev_edge.workflow_name, handoff.workflow_name
                        )));
                    }
                    let expected_gen = prev_edge
                        .generation_index
                        .checked_add(1)
                        .ok_or(ContinueAsNewError::RunIdExhausted)?;
                    if handoff.generation_index != expected_gen {
                        return Err(ContinueAsNewError::LineageConsistencyViolation(format!(
                            "expected generation_index={expected_gen} after parent G{}, got {}",
                            prev_edge.generation_index, handoff.generation_index
                        )));
                    }
                    if handoff.remaining_budget_units >= prev_edge.remaining_budget_units {
                        return Err(ContinueAsNewError::LineageConsistencyViolation(format!(
                            "remaining_budget_units ({}) must strictly decrease below parent budget ({})",
                            handoff.remaining_budget_units, prev_edge.remaining_budget_units
                        )));
                    }
                }
            }

            let current_next = counters
                .get(NEXT_CHILD_RUN_ID_KEY)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
                .map(|guard| guard.value())
                .unwrap_or(1);

            let min_next = handoff
                .parent_run_id
                .checked_add(1)
                .ok_or(ContinueAsNewError::RunIdExhausted)?;
            let child_run_id = current_next.max(min_next);
            let next_counter = child_run_id
                .checked_add(1)
                .ok_or(ContinueAsNewError::RunIdExhausted)?;

            if parent_by_child
                .get(child_run_id)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
                .is_some()
                || edges
                    .get(child_run_id)
                    .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
                    .is_some()
            {
                return Err(ContinueAsNewError::ChildRunIdOccupied { child_run_id });
            }

            let edge = GenerationEdge {
                parent_run_id: handoff.parent_run_id,
                child_run_id,
                workflow_name: handoff.workflow_name,
                workflow_revision: handoff.workflow_revision,
                generation_index: handoff.generation_index,
                remaining_budget_units: handoff.remaining_budget_units,
                handoff_blake3,
            };

            let edge_bytes = serde_json::to_vec(&edge)
                .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;

            edges
                .insert(edge.parent_run_id, edge_bytes.as_slice())
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            parent_by_child
                .insert(edge.child_run_id, edge.parent_run_id)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            handoff_inputs
                .insert(edge.child_run_id, inputs_bytes.as_slice())
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
            counters
                .insert(NEXT_CHILD_RUN_ID_KEY, next_counter)
                .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;

            edge
        };

        txn.commit()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        Ok(edge)
    }

    /// Returns the ordered `G0 -> G1 -> G2 ...` generation chain starting at `root_run_id`
    /// using a strictly read-only database handle (zero writes, zero table creation).
    pub fn lineage_read_only(
        db: &redb::ReadOnlyDatabase,
        root_run_id: u64,
    ) -> Result<Vec<GenerationEdge>, ContinueAsNewError> {
        let txn = db
            .begin_read()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        read_lineage_in_txn(&txn, root_run_id)
    }

    /// Returns the incoming edge that produced `run_id`, if `run_id` was admitted via Continue-As-New.
    pub fn incoming_edge_for_child(
        &self,
        child_run_id: u64,
    ) -> Result<Option<GenerationEdge>, ContinueAsNewError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        let parent_by_child = match txn.open_table(CAN_PARENT_BY_CHILD) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(ContinueAsNewError::Storage(err.to_string())),
        };
        let Some(parent_guard) = parent_by_child
            .get(child_run_id)
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };
        let parent_id = parent_guard.value();
        let edges = match txn.open_table(CAN_EDGES_BY_PARENT) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(ContinueAsNewError::Storage(err.to_string())),
        };
        let Some(raw) = edges
            .get(parent_id)
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };
        let edge: GenerationEdge = serde_json::from_slice(raw.value())
            .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;
        Ok(Some(edge))
    }

    /// Returns the ordered `G0 -> G1 -> G2 ...` generation chain starting at `root_run_id`.
    pub fn lineage(&self, root_run_id: u64) -> Result<Vec<GenerationEdge>, ContinueAsNewError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        read_lineage_in_txn(&txn, root_run_id)
    }

    /// Returns the direct outgoing [`GenerationEdge`] for `parent_run_id`, if any.
    pub fn get_edge(
        &self,
        parent_run_id: u64,
    ) -> Result<Option<GenerationEdge>, ContinueAsNewError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        let edges = match txn.open_table(CAN_EDGES_BY_PARENT) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(ContinueAsNewError::Storage(err.to_string())),
        };
        let Some(raw) = edges
            .get(parent_run_id)
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };
        let edge: GenerationEdge = serde_json::from_slice(raw.value())
            .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;
        Ok(Some(edge))
    }

    /// Returns the persisted `next_inputs` payload handed off to `child_run_id`, if present.
    pub fn child_inputs(
        &self,
        child_run_id: u64,
    ) -> Result<Option<serde_json::Value>, ContinueAsNewError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?;
        let inputs = match txn.open_table(CAN_HANDOFF_INPUTS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(ContinueAsNewError::Storage(err.to_string())),
        };
        let Some(raw) = inputs
            .get(child_run_id)
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };
        let value: serde_json::Value = serde_json::from_slice(raw.value())
            .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;
        Ok(Some(value))
    }
}

fn read_lineage_in_txn(
    txn: &redb::ReadTransaction,
    root_run_id: u64,
) -> Result<Vec<GenerationEdge>, ContinueAsNewError> {
    let edges = match txn.open_table(CAN_EDGES_BY_PARENT) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(err) => return Err(ContinueAsNewError::Storage(err.to_string())),
    };

    let mut chain = Vec::new();
    let mut visited = BTreeSet::new();
    let mut cursor = root_run_id;

    while visited.insert(cursor) {
        let Some(raw) = edges
            .get(cursor)
            .map_err(|err| ContinueAsNewError::Storage(err.to_string()))?
        else {
            break;
        };
        let edge: GenerationEdge = serde_json::from_slice(raw.value())
            .map_err(|err| ContinueAsNewError::Serialization(err.to_string()))?;
        cursor = edge.child_run_id;
        chain.push(edge);
    }

    Ok(chain)
}

fn compute_handoff_blake3(handoff: &ContinueAsNewHandoff, inputs_bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.continue_as_new.handoff.v1\0");
    hasher.update(&handoff.parent_run_id.to_le_bytes());
    hasher.update(&(handoff.workflow_name.len() as u64).to_le_bytes());
    hasher.update(handoff.workflow_name.as_bytes());
    hasher.update(&(handoff.workflow_revision.len() as u64).to_le_bytes());
    hasher.update(handoff.workflow_revision.as_bytes());
    hasher.update(&handoff.generation_index.to_le_bytes());
    hasher.update(&handoff.remaining_budget_units.to_le_bytes());
    hasher.update(&[u8::from(handoff.operator_approved)]);
    hasher.update(&(inputs_bytes.len() as u64).to_le_bytes());
    hasher.update(inputs_bytes);
    hasher.finalize().to_hex().to_string()
}
