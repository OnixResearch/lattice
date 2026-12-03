//! `#59` Live Signals & Read-Only Queries + `#62` Indexed Run Search Attributes backed by `redb`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition, TableError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::open_redb_file;

/// Default filename for [`SignalQueryStore::open`].
pub const SIGNALS_DB_FILE: &str = "temporal_signals.redb";

const SIGNALS_BY_RUN_SEQ: TableDefinition<(u64, u64), &[u8]> =
    TableDefinition::new("temporal_signals_by_run_seq_v1");
const SIGNAL_SEQ_COUNTERS: TableDefinition<u64, u64> =
    TableDefinition::new("temporal_signal_seq_counters_v1");
pub(crate) const RUN_RECORDS: TableDefinition<u64, &[u8]> =
    TableDefinition::new("temporal_run_records_v1");
const RUN_ATTR_INDEX: TableDefinition<(&str, &str, u64), ()> =
    TableDefinition::new("temporal_run_attr_index_v1");
const CASSETTE_RECEIPTS: TableDefinition<u64, &[u8]> =
    TableDefinition::new("temporal_cassette_receipts_v1");

/// Hard upper bound on a single signal payload in bytes (64 KiB).
pub const MAX_SIGNAL_PAYLOAD_BYTES: usize = 65_536;

/// Trusted run-receipt pinning the BLAKE3 digest of a recorded cassette manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CassetteReceipt {
    pub run_id: u64,
    pub workflow_name: String,
    pub workflow_revision: String,
    pub manifest_blake3: String,
}

/// Validation schema for an incoming workflow signal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalSpec {
    pub name: String,
    pub required_keys: Vec<String>,
    pub max_payload_bytes: usize,
}

/// Persisted deterministic signal event ordered by per-run `seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalEvent {
    pub seq: u64,
    pub run_id: u64,
    pub signal_name: String,
    pub payload: serde_json::Value,
    pub received_at_ms: u64,
    pub event_blake3: String,
}

/// Persisted run metadata record with indexed search attributes and latest heartbeat snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSearchRecord {
    pub run_id: u64,
    pub workflow_name: String,
    pub status: String,
    pub search_attributes: BTreeMap<String, serde_json::Value>,
    pub latest_heartbeat: Option<serde_json::Value>,
}

/// Errors returned by [`SignalQueryStore`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SignalError {
    #[error("unauthorized signal '{signal_name}' for run {run_id}")]
    Unauthorized { run_id: u64, signal_name: String },
    #[error("invalid signal specification: {0}")]
    InvalidSpec(String),
    #[error("signal payload size {actual_bytes} bytes exceeds max {max_bytes} bytes")]
    PayloadTooLarge {
        actual_bytes: usize,
        max_bytes: usize,
    },
    #[error("signal payload must be a JSON object when required_keys are specified")]
    PayloadNotObject,
    #[error("signal payload missing required key '{key}'")]
    MissingRequiredKey { key: String },
    #[error("run {run_id} not found")]
    RunNotFound { run_id: u64 },
    #[error("unknown read-only query '{query_name}'")]
    UnknownQuery { query_name: String },
    #[error("invalid search attributes: {0}")]
    InvalidSearchAttributes(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// Durable `redb`-backed store for workflow signals, read-only run queries, and indexed run
/// search attributes (`#59` + `#62`).
#[derive(Clone)]
pub struct SignalQueryStore {
    db: Arc<Database>,
}

impl SignalQueryStore {
    /// Opens or creates the store at `<data_dir>/temporal_signals.redb`.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, SignalError> {
        let db_path = data_dir.as_ref().join(SIGNALS_DB_FILE);
        Self::open_path(db_path)
    }

    /// Opens or creates the store at an explicit `redb` file path.
    pub fn open_path(db_path: impl AsRef<Path>) -> Result<Self, SignalError> {
        let db = open_redb_file(db_path.as_ref()).map_err(SignalError::Storage)?;
        Self::from_database(db)
    }

    /// Wraps an already-opened `redb` database handle.
    pub fn from_database(db: Arc<Database>) -> Result<Self, SignalError> {
        let txn = db
            .begin_write()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        {
            let _ = txn
                .open_table(SIGNALS_BY_RUN_SEQ)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(SIGNAL_SEQ_COUNTERS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(RUN_RECORDS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(RUN_ATTR_INDEX)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(CASSETTE_RECEIPTS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
        }
        txn.commit()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        Ok(Self { db })
    }

    /// Validates authorization, required keys, and payload size, then atomically persists a
    /// deterministically ordered [`SignalEvent`].
    pub fn send_signal(
        &self,
        run_id: u64,
        spec: &SignalSpec,
        payload: serde_json::Value,
        now_ms: u64,
        authorized: bool,
    ) -> Result<SignalEvent, SignalError> {
        if !authorized {
            return Err(SignalError::Unauthorized {
                run_id,
                signal_name: spec.name.clone(),
            });
        }
        if spec.name.trim().is_empty() {
            return Err(SignalError::InvalidSpec(
                "signal name must not be empty".to_string(),
            ));
        }
        if spec.max_payload_bytes == 0 || spec.max_payload_bytes > MAX_SIGNAL_PAYLOAD_BYTES {
            return Err(SignalError::InvalidSpec(format!(
                "max_payload_bytes ({}) must be within 1..={MAX_SIGNAL_PAYLOAD_BYTES}",
                spec.max_payload_bytes
            )));
        }

        let payload_bytes = serde_json::to_vec(&payload)
            .map_err(|err| SignalError::Serialization(err.to_string()))?;
        if payload_bytes.len() > spec.max_payload_bytes {
            return Err(SignalError::PayloadTooLarge {
                actual_bytes: payload_bytes.len(),
                max_bytes: spec.max_payload_bytes,
            });
        }

        if !spec.required_keys.is_empty() {
            let Some(obj) = payload.as_object() else {
                return Err(SignalError::PayloadNotObject);
            };
            for key in &spec.required_keys {
                if !obj.contains_key(key) {
                    return Err(SignalError::MissingRequiredKey { key: key.clone() });
                }
            }
        }

        let txn = self
            .db
            .begin_write()
            .map_err(|err| SignalError::Storage(err.to_string()))?;

        let event = {
            let mut counters = txn
                .open_table(SIGNAL_SEQ_COUNTERS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let mut signals = txn
                .open_table(SIGNALS_BY_RUN_SEQ)
                .map_err(|err| SignalError::Storage(err.to_string()))?;

            let prev_seq = counters
                .get(run_id)
                .map_err(|err| SignalError::Storage(err.to_string()))?
                .map(|guard| guard.value())
                .unwrap_or(0);
            let seq = prev_seq
                .checked_add(1)
                .ok_or_else(|| SignalError::Storage("signal sequence overflow".to_string()))?;

            let event_blake3 =
                compute_signal_blake3(seq, run_id, &spec.name, &payload_bytes, now_ms);
            let event = SignalEvent {
                seq,
                run_id,
                signal_name: spec.name.clone(),
                payload,
                received_at_ms: now_ms,
                event_blake3,
            };

            let event_bytes = serde_json::to_vec(&event)
                .map_err(|err| SignalError::Serialization(err.to_string()))?;
            signals
                .insert((run_id, seq), event_bytes.as_slice())
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            counters
                .insert(run_id, seq)
                .map_err(|err| SignalError::Storage(err.to_string()))?;

            event
        };

        txn.commit()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        Ok(event)
    }

    /// Lists persisted signals for `run_id` starting strictly after `after_seq`, bounded by `limit`.
    pub fn list_signals_paginated(
        &self,
        run_id: u64,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<SignalEvent>, SignalError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        read_signals_paginated_in_txn(&txn, run_id, after_seq, limit)
    }

    /// Lists all persisted signals for `run_id` in exact deterministic sequence order.
    pub fn list_signals(&self, run_id: u64) -> Result<Vec<SignalEvent>, SignalError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        read_signals_in_txn(&txn, run_id)
    }

    /// Persists a trusted cassette receipt digest bound to `run_id`.
    pub fn save_cassette_receipt(&self, receipt: &CassetteReceipt) -> Result<(), SignalError> {
        let encoded = serde_json::to_vec(receipt)
            .map_err(|err| SignalError::Serialization(err.to_string()))?;
        let txn = self
            .db
            .begin_write()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        {
            let mut table = txn
                .open_table(CASSETTE_RECEIPTS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            table
                .insert(receipt.run_id, encoded.as_slice())
                .map_err(|err| SignalError::Storage(err.to_string()))?;
        }
        txn.commit()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        Ok(())
    }

    /// Loads a trusted cassette receipt from a strictly read-only database handle.
    pub fn load_cassette_receipt_read_only(
        db: &redb::ReadOnlyDatabase,
        run_id: u64,
    ) -> Result<Option<CassetteReceipt>, SignalError> {
        let txn = db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        let table = match txn.open_table(CASSETTE_RECEIPTS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(SignalError::Storage(err.to_string())),
        };
        let Some(raw) = table
            .get(run_id)
            .map_err(|err| SignalError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };
        let receipt: CassetteReceipt = serde_json::from_slice(raw.value())
            .map_err(|err| SignalError::Serialization(err.to_string()))?;
        Ok(Some(receipt))
    }

    /// Executes a strictly read-only query against `run_id` on a `ReadOnlyDatabase` handle.
    pub fn query_run_read_only(
        db: &redb::ReadOnlyDatabase,
        run_id: u64,
        query_name: &str,
    ) -> Result<serde_json::Value, SignalError> {
        let txn = db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        query_run_in_txn(&txn, run_id, query_name)
    }

    /// Executes a strictly read-only query against `run_id` without opening any write transaction.
    pub fn query_run(
        &self,
        run_id: u64,
        query_name: &str,
    ) -> Result<serde_json::Value, SignalError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        query_run_in_txn(&txn, run_id, query_name)
    }

    /// Inserts or updates a [`RunSearchRecord`] after validating typed `SearchAttributes`
    /// at the durable boundary, atomically maintaining the secondary `redb` index (`#62`).
    pub fn upsert_run_record(&self, record: RunSearchRecord) -> Result<(), SignalError> {
        lattice_core::temporal::SearchAttributes::try_from_json_map(&record.search_attributes)
            .map_err(|err| SignalError::InvalidSearchAttributes(err.to_string()))?;

        let new_bytes = serde_json::to_vec(&record)
            .map_err(|err| SignalError::Serialization(err.to_string()))?;

        let txn = self
            .db
            .begin_write()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        {
            let mut runs = txn
                .open_table(RUN_RECORDS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let mut attr_index = txn
                .open_table(RUN_ATTR_INDEX)
                .map_err(|err| SignalError::Storage(err.to_string()))?;

            let old_record: Option<RunSearchRecord> = match runs
                .get(record.run_id)
                .map_err(|err| SignalError::Storage(err.to_string()))?
            {
                Some(raw) => Some(
                    serde_json::from_slice(raw.value())
                        .map_err(|err| SignalError::Serialization(err.to_string()))?,
                ),
                None => None,
            };

            if let Some(old) = old_record {
                for (key, value) in &old.search_attributes {
                    let encoded = encode_index_value(value)?;
                    let _ = attr_index
                        .remove((key.as_str(), encoded.as_str(), old.run_id))
                        .map_err(|err| SignalError::Storage(err.to_string()))?;
                }
            }

            runs.insert(record.run_id, new_bytes.as_slice())
                .map_err(|err| SignalError::Storage(err.to_string()))?;

            for (key, value) in &record.search_attributes {
                let encoded = encode_index_value(value)?;
                attr_index
                    .insert((key.as_str(), encoded.as_str(), record.run_id), ())
                    .map_err(|err| SignalError::Storage(err.to_string()))?;
            }
        }
        txn.commit()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        Ok(())
    }

    /// Queries persisted runs matching all `(key, value)` attribute filters (conjunction,
    /// preserving repeated keys) via a strictly read-only database handle.
    pub fn query_runs_where_clauses_read_only(
        db: &redb::ReadOnlyDatabase,
        clauses: &[(String, serde_json::Value)],
    ) -> Result<Vec<RunSearchRecord>, SignalError> {
        let txn = db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        query_runs_where_clauses_in_txn(&txn, clauses)
    }

    /// Queries persisted runs matching all `(key, value)` attribute filter clauses (logical AND,
    /// preserving repeated keys) via the secondary index (`#62`), in ascending `run_id` order.
    pub fn query_runs_where_clauses(
        &self,
        clauses: &[(String, serde_json::Value)],
    ) -> Result<Vec<RunSearchRecord>, SignalError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        query_runs_where_clauses_in_txn(&txn, clauses)
    }

    /// Queries persisted runs matching all `(key, value)` attribute filters via the `redb`
    /// secondary index (`#62`), returned in ascending `run_id` order.
    pub fn query_runs_where(
        &self,
        filters: &BTreeMap<String, serde_json::Value>,
    ) -> Result<Vec<RunSearchRecord>, SignalError> {
        let clauses: Vec<(String, serde_json::Value)> = filters
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.query_runs_where_clauses(&clauses)
    }

    /// Updates `latest_heartbeat` for an existing run record.
    pub fn update_heartbeat(
        &self,
        run_id: u64,
        heartbeat: serde_json::Value,
    ) -> Result<(), SignalError> {
        let txn = self
            .db
            .begin_write()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        {
            let mut runs = txn
                .open_table(RUN_RECORDS)
                .map_err(|err| SignalError::Storage(err.to_string()))?;
            let Some(raw) = runs
                .get(run_id)
                .map_err(|err| SignalError::Storage(err.to_string()))?
            else {
                return Err(SignalError::RunNotFound { run_id });
            };
            let mut record: RunSearchRecord = serde_json::from_slice(raw.value())
                .map_err(|err| SignalError::Serialization(err.to_string()))?;
            drop(raw);
            record.latest_heartbeat = Some(heartbeat);
            let updated_bytes = serde_json::to_vec(&record)
                .map_err(|err| SignalError::Serialization(err.to_string()))?;
            runs.insert(run_id, updated_bytes.as_slice())
                .map_err(|err| SignalError::Storage(err.to_string()))?;
        }
        txn.commit()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        Ok(())
    }
}

fn query_run_in_txn(
    txn: &redb::ReadTransaction,
    run_id: u64,
    query_name: &str,
) -> Result<serde_json::Value, SignalError> {
    let runs = match txn.open_table(RUN_RECORDS) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Err(SignalError::RunNotFound { run_id }),
        Err(err) => return Err(SignalError::Storage(err.to_string())),
    };
    let Some(raw) = runs
        .get(run_id)
        .map_err(|err| SignalError::Storage(err.to_string()))?
    else {
        return Err(SignalError::RunNotFound { run_id });
    };
    let record: RunSearchRecord = serde_json::from_slice(raw.value())
        .map_err(|err| SignalError::Serialization(err.to_string()))?;

    match query_name {
        "status" => Ok(serde_json::json!({
            "run_id": record.run_id,
            "workflow_name": record.workflow_name,
            "status": record.status,
        })),
        "pending_signals" => {
            let signals = read_signals_in_txn(txn, run_id)?;
            Ok(serde_json::json!({
                "run_id": record.run_id,
                "count": signals.len(),
                "signals": signals,
            }))
        }
        "latest_heartbeat" => Ok(serde_json::json!({
            "run_id": record.run_id,
            "latest_heartbeat": record.latest_heartbeat,
        })),
        "full" => {
            let signals = read_signals_in_txn(txn, run_id)?;
            Ok(serde_json::json!({
                "run_id": record.run_id,
                "workflow_name": record.workflow_name,
                "status": record.status,
                "search_attributes": record.search_attributes,
                "latest_heartbeat": record.latest_heartbeat,
                "pending_signals": signals,
            }))
        }
        other => Err(SignalError::UnknownQuery {
            query_name: other.to_string(),
        }),
    }
}

fn query_runs_where_clauses_in_txn(
    txn: &redb::ReadTransaction,
    clauses: &[(String, serde_json::Value)],
) -> Result<Vec<RunSearchRecord>, SignalError> {
    let runs = match txn.open_table(RUN_RECORDS) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(err) => return Err(SignalError::Storage(err.to_string())),
    };

    if clauses.is_empty() {
        let mut all = Vec::new();
        let iter = runs
            .iter()
            .map_err(|err| SignalError::Storage(err.to_string()))?;
        for entry in iter {
            let (_key, raw) = entry.map_err(|err| SignalError::Storage(err.to_string()))?;
            let record: RunSearchRecord = serde_json::from_slice(raw.value())
                .map_err(|err| SignalError::Serialization(err.to_string()))?;
            all.push(record);
        }
        return Ok(all);
    }

    let attr_index = match txn.open_table(RUN_ATTR_INDEX) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(err) => return Err(SignalError::Storage(err.to_string())),
    };

    let mut candidate_ids: Option<BTreeSet<u64>> = None;

    for (key, value) in clauses {
        let encoded = encode_index_value(value)?;
        let range = attr_index
            .range((key.as_str(), encoded.as_str(), 0)..=(key.as_str(), encoded.as_str(), u64::MAX))
            .map_err(|err| SignalError::Storage(err.to_string()))?;

        let mut clause_ids = BTreeSet::new();
        for entry in range {
            let (index_key, _unit) =
                entry.map_err(|err| SignalError::Storage(err.to_string()))?;
            let (_k, _v, run_id) = index_key.value();
            clause_ids.insert(run_id);
        }

        candidate_ids = match candidate_ids {
            None => Some(clause_ids),
            Some(existing) => Some(existing.intersection(&clause_ids).copied().collect()),
        };

        if candidate_ids.as_ref().is_some_and(BTreeSet::is_empty) {
            return Ok(Vec::new());
        }
    }

    let mut results = Vec::new();
    for run_id in candidate_ids.unwrap_or_default() {
        if let Some(raw) = runs
            .get(run_id)
            .map_err(|err| SignalError::Storage(err.to_string()))?
        {
            let record: RunSearchRecord = serde_json::from_slice(raw.value())
                .map_err(|err| SignalError::Serialization(err.to_string()))?;
            results.push(record);
        }
    }

    Ok(results)
}

fn read_signals_in_txn(
    txn: &redb::ReadTransaction,
    run_id: u64,
) -> Result<Vec<SignalEvent>, SignalError> {
    read_signals_paginated_in_txn(txn, run_id, 0, usize::MAX)
}

fn read_signals_paginated_in_txn(
    txn: &redb::ReadTransaction,
    run_id: u64,
    after_seq: u64,
    limit: usize,
) -> Result<Vec<SignalEvent>, SignalError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let signals = match txn.open_table(SIGNALS_BY_RUN_SEQ) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(err) => return Err(SignalError::Storage(err.to_string())),
    };
    let Some(start_seq) = after_seq.checked_add(1) else {
        return Ok(Vec::new());
    };
    let range = signals
        .range((run_id, start_seq)..=(run_id, u64::MAX))
        .map_err(|err| SignalError::Storage(err.to_string()))?;
    let mut out = Vec::new();
    for entry in range {
        if out.len() >= limit {
            break;
        }
        let (_key, raw) = entry.map_err(|err| SignalError::Storage(err.to_string()))?;
        let event: SignalEvent = serde_json::from_slice(raw.value())
            .map_err(|err| SignalError::Serialization(err.to_string()))?;
        out.push(event);
    }
    Ok(out)
}

fn encode_index_value(value: &serde_json::Value) -> Result<String, SignalError> {
    serde_json::to_string(value).map_err(|err| SignalError::Serialization(err.to_string()))
}

fn compute_signal_blake3(
    seq: u64,
    run_id: u64,
    signal_name: &str,
    payload_bytes: &[u8],
    received_at_ms: u64,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.signals.event.v1\0");
    hasher.update(&seq.to_le_bytes());
    hasher.update(&run_id.to_le_bytes());
    hasher.update(&(signal_name.len() as u64).to_le_bytes());
    hasher.update(signal_name.as_bytes());
    hasher.update(&received_at_ms.to_le_bytes());
    hasher.update(&(payload_bytes.len() as u64).to_le_bytes());
    hasher.update(payload_bytes);
    hasher.finalize().to_hex().to_string()
}
