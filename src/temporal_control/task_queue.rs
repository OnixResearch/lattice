//! `#60` Capability-tagged multi-host fleet task queues + `#56` lease heartbeats backed by `redb`.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition, TableError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::open_redb_file;
use crate::temporal_control::signals::{RUN_RECORDS, RunSearchRecord};

/// Default filename for [`FleetTaskQueue::open`].
pub const TASK_QUEUE_DB_FILE: &str = "temporal_task_queue.redb";

/// Maximum number of heartbeat renewals permitted for a single lease attempt.
pub const MAX_LEASE_RENEWALS: u32 = 1024;

const TASK_ITEMS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("temporal_fleet_task_items_v1");
const TASK_COUNTERS: TableDefinition<&str, u64> =
    TableDefinition::new("temporal_fleet_task_counters_v1");
const TASK_QUEUE_POLICIES: TableDefinition<&str, &[u8]> =
    TableDefinition::new("temporal_fleet_task_queue_policies_v1");

const ENQUEUE_SEQ_KEY: &str = "enqueue_seq";

/// Queue concurrency and lease-timeout configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskQueueConfig {
    pub queue_name: String,
    pub max_concurrent: u32,
    pub lease_timeout_ms: u64,
}

impl TaskQueueConfig {
    /// Validates that queue name is non-empty and limits are strictly positive.
    pub fn validate(&self) -> Result<(), TaskQueueError> {
        if self.queue_name.trim().is_empty() {
            return Err(TaskQueueError::InvalidConfig(
                "queue_name must not be empty".to_string(),
            ));
        }
        if self.max_concurrent == 0 {
            return Err(TaskQueueError::InvalidConfig(
                "max_concurrent must be >= 1".to_string(),
            ));
        }
        if self.lease_timeout_ms == 0 {
            return Err(TaskQueueError::InvalidConfig(
                "lease_timeout_ms must be >= 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// Work item enqueued on a named fleet task queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedWorkItem {
    pub item_id: String,
    pub queue_name: String,
    pub workflow_name: String,
    pub workflow_revision: String,
    pub run_id: u64,
    pub node_id: u64,
    pub required_capabilities: Vec<String>,
    pub payload_blake3: String,
}

/// Exclusive lease granted to a worker, pinned to the item's `workflow_revision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLease {
    pub item_id: String,
    pub worker_id: String,
    pub lease_token: String,
    pub workflow_revision: String,
    pub expires_at_ms: u64,
}

/// Lifecycle state of a work item in [`FleetTaskQueue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkItemState {
    Queued,
    Leased,
    Completed,
}

/// Full persisted record for an enqueued, leased, or completed fleet work item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkItemRecord {
    pub item: QueuedWorkItem,
    pub state: WorkItemState,
    pub enqueued_at_ms: u64,
    pub enqueue_seq: u64,
    pub active_lease: Option<TaskLease>,
    pub attempt_count: u32,
    #[serde(default)]
    pub renewal_count: u32,
    pub last_heartbeat_ms: Option<u64>,
    pub progress: Option<serde_json::Value>,
    pub output_digest: Option<String>,
}

/// Errors returned by [`FleetTaskQueue`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TaskQueueError {
    #[error("invalid task queue config: {0}")]
    InvalidConfig(String),
    #[error("invalid work item: {0}")]
    InvalidItem(String),
    #[error("work item '{item_id}' already exists")]
    DuplicateItem { item_id: String },
    #[error("work item '{item_id}' not found")]
    ItemNotFound { item_id: String },
    #[error("invalid or inactive lease token for work item '{item_id}'")]
    InvalidLeaseToken { item_id: String },
    #[error("lease for work item '{item_id}' expired at {expires_at_ms}ms (now={now_ms}ms)")]
    LeaseExpired {
        item_id: String,
        expires_at_ms: u64,
        now_ms: u64,
    },
    #[error("queue policy violation for '{queue_name}': {reason}")]
    PolicyViolation { queue_name: String, reason: String },
    #[error("heartbeat payload rejected for work item '{item_id}': {reason}")]
    InvalidHeartbeat { item_id: String, reason: String },
    #[error("lease renewal limit ({max_renewals}) exceeded for work item '{item_id}'")]
    RenewalLimitExceeded { item_id: String, max_renewals: u32 },
    #[error("storage error: {0}")]
    Storage(String),
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// Durable `redb`-backed capability-tagged fleet task queue with exclusive leases, heartbeats,
/// progress tracking, and failover reclamation (`#60` + `#56`).
#[derive(Clone)]
pub struct FleetTaskQueue {
    db: Arc<Database>,
}

impl FleetTaskQueue {
    /// Opens or creates the task queue database at `<data_dir>/temporal_task_queue.redb`.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self, TaskQueueError> {
        let db_path = data_dir.as_ref().join(TASK_QUEUE_DB_FILE);
        Self::open_path(db_path)
    }

    /// Opens or creates the task queue database at an explicit `redb` file path.
    pub fn open_path(db_path: impl AsRef<Path>) -> Result<Self, TaskQueueError> {
        let db = open_redb_file(db_path.as_ref()).map_err(TaskQueueError::Storage)?;
        Self::from_database(db)
    }

    /// Wraps an already-opened `redb` database handle.
    pub fn from_database(db: Arc<Database>) -> Result<Self, TaskQueueError> {
        let txn = db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        {
            let _ = txn
                .open_table(TASK_ITEMS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(TASK_COUNTERS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let _ = txn
                .open_table(TASK_QUEUE_POLICIES)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        }
        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(Self { db })
    }

    /// Registers or updates the coordinator-owned queue policy for `config.queue_name`.
    pub fn register_queue_policy(&self, config: &TaskQueueConfig) -> Result<(), TaskQueueError> {
        config.validate()?;
        let encoded = serde_json::to_vec(config)
            .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
        let txn = self
            .db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        {
            let mut policies = txn
                .open_table(TASK_QUEUE_POLICIES)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            policies
                .insert(config.queue_name.as_str(), encoded.as_slice())
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        }
        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(())
    }

    /// Enqueues a new [`QueuedWorkItem`] atomically in `Queued` state.
    pub fn enqueue(
        &self,
        item: QueuedWorkItem,
        now_ms: u64,
    ) -> Result<WorkItemRecord, TaskQueueError> {
        validate_item(&item)?;

        let txn = self
            .db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

        let record = {
            let mut items = txn
                .open_table(TASK_ITEMS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let mut counters = txn
                .open_table(TASK_COUNTERS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

            if items
                .get(item.item_id.as_str())
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?
                .is_some()
            {
                return Err(TaskQueueError::DuplicateItem {
                    item_id: item.item_id,
                });
            }

            let prev_seq = counters
                .get(ENQUEUE_SEQ_KEY)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?
                .map(|guard| guard.value())
                .unwrap_or(0);
            let enqueue_seq = prev_seq
                .checked_add(1)
                .ok_or_else(|| TaskQueueError::Storage("enqueue sequence overflow".to_string()))?;

            let record = WorkItemRecord {
                item,
                state: WorkItemState::Queued,
                enqueued_at_ms: now_ms,
                enqueue_seq,
                active_lease: None,
                attempt_count: 0,
                renewal_count: 0,
                last_heartbeat_ms: None,
                progress: None,
                output_digest: None,
            };

            let encoded = serde_json::to_vec(&record)
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            items
                .insert(record.item.item_id.as_str(), encoded.as_slice())
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            counters
                .insert(ENQUEUE_SEQ_KEY, enqueue_seq)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

            record
        };

        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(record)
    }

    /// Atomically checks active non-expired leases `< queue_config.max_concurrent` and capability
    /// subset matching, granting a single exclusive [`TaskLease`] pinned to `workflow_revision`.
    pub fn lease_next(
        &self,
        worker_id: &str,
        worker_capabilities: &[String],
        queue_config: &TaskQueueConfig,
        now_ms: u64,
    ) -> Result<Option<TaskLease>, TaskQueueError> {
        queue_config.validate()?;
        if worker_id.trim().is_empty() {
            return Err(TaskQueueError::InvalidConfig(
                "worker_id must not be empty".to_string(),
            ));
        }

        let cap_set: BTreeSet<&str> = worker_capabilities.iter().map(String::as_str).collect();

        let txn = self
            .db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

        let granted = {
            let mut policies = txn
                .open_table(TASK_QUEUE_POLICIES)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let existing_policy: Option<TaskQueueConfig> = {
                match policies
                    .get(queue_config.queue_name.as_str())
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?
                {
                    Some(raw) => Some(
                        serde_json::from_slice(raw.value())
                            .map_err(|err| TaskQueueError::Serialization(err.to_string()))?,
                    ),
                    None => None,
                }
            };
            let effective_config = match existing_policy {
                Some(stored) => {
                    if queue_config.max_concurrent > stored.max_concurrent {
                        return Err(TaskQueueError::PolicyViolation {
                            queue_name: queue_config.queue_name.clone(),
                            reason: format!(
                                "requested max_concurrent={} exceeds registered policy max_concurrent={}",
                                queue_config.max_concurrent, stored.max_concurrent
                            ),
                        });
                    }
                    if queue_config.lease_timeout_ms > stored.lease_timeout_ms {
                        return Err(TaskQueueError::PolicyViolation {
                            queue_name: queue_config.queue_name.clone(),
                            reason: format!(
                                "requested lease_timeout_ms={} exceeds registered policy lease_timeout_ms={}",
                                queue_config.lease_timeout_ms, stored.lease_timeout_ms
                            ),
                        });
                    }
                    stored
                }
                None => {
                    let encoded = serde_json::to_vec(queue_config)
                        .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
                    policies
                        .insert(queue_config.queue_name.as_str(), encoded.as_slice())
                        .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                    queue_config.clone()
                }
            };
            drop(policies);

            let mut items = txn
                .open_table(TASK_ITEMS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

            let mut active_leases_count: u32 = 0;
            let mut best_candidate: Option<WorkItemRecord> = None;

            {
                let iter = items
                    .iter()
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                for entry in iter {
                    let (_key, raw) = entry.map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                    let record: WorkItemRecord = serde_json::from_slice(raw.value())
                        .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
                    if record.item.queue_name != effective_config.queue_name {
                        continue;
                    }
                    match record.state {
                        WorkItemState::Leased => {
                            if let Some(lease) = &record.active_lease
                                && lease.expires_at_ms > now_ms
                            {
                                active_leases_count = active_leases_count.saturating_add(1);
                            }
                        }
                        WorkItemState::Queued => {
                            let caps_ok = record
                                .item
                                .required_capabilities
                                .iter()
                                .all(|req| cap_set.contains(req.as_str()));
                            if caps_ok {
                                let replace = match &best_candidate {
                                    None => true,
                                    Some(current) => record.enqueue_seq < current.enqueue_seq,
                                };
                                if replace {
                                    best_candidate = Some(record);
                                }
                            }
                        }
                        WorkItemState::Completed => {}
                    }
                }
            }

            if active_leases_count >= effective_config.max_concurrent {
                None
            } else if let Some(mut candidate) = best_candidate {
                candidate.attempt_count = candidate.attempt_count.saturating_add(1);
                candidate.renewal_count = 0;
                let lease_token = generate_opaque_lease_token(
                    &candidate.item.item_id,
                    worker_id,
                    &candidate.item.workflow_revision,
                    candidate.attempt_count,
                    now_ms,
                )?;
                let lease_duration = queue_config
                    .lease_timeout_ms
                    .min(effective_config.lease_timeout_ms);
                let expires_at_ms = now_ms.saturating_add(lease_duration);
                let lease = TaskLease {
                    item_id: candidate.item.item_id.clone(),
                    worker_id: worker_id.to_string(),
                    lease_token,
                    workflow_revision: candidate.item.workflow_revision.clone(),
                    expires_at_ms,
                };
                candidate.state = WorkItemState::Leased;
                candidate.active_lease = Some(lease.clone());
                candidate.last_heartbeat_ms = Some(now_ms);

                let encoded = serde_json::to_vec(&candidate)
                    .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
                items
                    .insert(candidate.item.item_id.as_str(), encoded.as_slice())
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                Some(lease)
            } else {
                None
            }
        };

        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(granted)
    }

    /// Extends an active lease and records structured worker heartbeat progress (`#56`).
    pub fn heartbeat_lease(
        &self,
        item_id: &str,
        lease_token: &str,
        now_ms: u64,
        extend_ms: u64,
        progress_json: Option<serde_json::Value>,
    ) -> Result<TaskLease, TaskQueueError> {
        if extend_ms == 0 {
            return Err(TaskQueueError::InvalidConfig(
                "extend_ms must be >= 1".to_string(),
            ));
        }

        if let Some(progress) = &progress_json {
            let encoded_progress = serde_json::to_vec(progress)
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            if encoded_progress.len() > lattice_core::temporal::MAX_HEARTBEAT_PAYLOAD_BYTES {
                return Err(TaskQueueError::InvalidHeartbeat {
                    item_id: item_id.to_string(),
                    reason: format!(
                        "progress payload ({} B) exceeds MAX_HEARTBEAT_PAYLOAD_BYTES ({} B)",
                        encoded_progress.len(),
                        lattice_core::temporal::MAX_HEARTBEAT_PAYLOAD_BYTES
                    ),
                });
            }
        }

        let txn = self
            .db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

        let updated_lease = {
            let mut items = txn
                .open_table(TASK_ITEMS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let Some(raw) = items
                .get(item_id)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?
            else {
                return Err(TaskQueueError::ItemNotFound {
                    item_id: item_id.to_string(),
                });
            };
            let mut record: WorkItemRecord = serde_json::from_slice(raw.value())
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            drop(raw);

            if record.state != WorkItemState::Leased {
                return Err(TaskQueueError::InvalidLeaseToken {
                    item_id: item_id.to_string(),
                });
            }
            let Some(mut lease) = record.active_lease.take() else {
                return Err(TaskQueueError::InvalidLeaseToken {
                    item_id: item_id.to_string(),
                });
            };
            if lease.lease_token != lease_token {
                return Err(TaskQueueError::InvalidLeaseToken {
                    item_id: item_id.to_string(),
                });
            }
            if lease.expires_at_ms <= now_ms {
                return Err(TaskQueueError::LeaseExpired {
                    item_id: item_id.to_string(),
                    expires_at_ms: lease.expires_at_ms,
                    now_ms,
                });
            }
            if record.renewal_count >= MAX_LEASE_RENEWALS {
                return Err(TaskQueueError::RenewalLimitExceeded {
                    item_id: item_id.to_string(),
                    max_renewals: MAX_LEASE_RENEWALS,
                });
            }

            // Cap renewal extension against registered queue policy if present (fail closed on decode error).
            let mut effective_extend_ms = extend_ms;
            {
                let policies = txn
                    .open_table(TASK_QUEUE_POLICIES)
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                if let Some(policy_raw) = policies
                    .get(record.item.queue_name.as_str())
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?
                {
                    let stored: TaskQueueConfig = serde_json::from_slice(policy_raw.value())
                        .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
                    effective_extend_ms = effective_extend_ms.min(stored.lease_timeout_ms);
                }
            }

            let new_expiry = now_ms.saturating_add(effective_extend_ms);
            lease.expires_at_ms = lease.expires_at_ms.max(new_expiry);
            record.renewal_count = record.renewal_count.saturating_add(1);
            record.last_heartbeat_ms = Some(now_ms);
            if let Some(progress) = progress_json.clone() {
                record.progress = Some(progress);
            }
            record.active_lease = Some(lease.clone());

            let run_id = record.item.run_id;
            let node_id = record.item.node_id;
            let encoded = serde_json::to_vec(&record)
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            items
                .insert(item_id, encoded.as_slice())
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            drop(items);

            // Propagate latest heartbeat snapshot to RUN_RECORDS when co-located in the shared DB.
            if let Ok(mut runs) = txn.open_table(RUN_RECORDS) {
                let maybe_run: Option<RunSearchRecord> = runs
                    .get(run_id)
                    .ok()
                    .flatten()
                    .and_then(|run_raw| serde_json::from_slice(run_raw.value()).ok());
                if let Some(mut run_rec) = maybe_run {
                    run_rec.latest_heartbeat = Some(serde_json::json!({
                        "item_id": item_id,
                        "node_id": node_id,
                        "recorded_at_ms": now_ms,
                        "progress": progress_json,
                    }));
                    if let Ok(run_bytes) = serde_json::to_vec(&run_rec) {
                        let _ = runs.insert(run_id, run_bytes.as_slice());
                    }
                }
            }

            lease
        };

        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(updated_lease)
    }

    /// Completes an active lease inside the terminal write transaction after fencing both
    /// the bearer token and `now_ms < lease.expires_at_ms` (failing closed even before reclaim).
    pub fn complete_lease(
        &self,
        item_id: &str,
        lease_token: &str,
        output_digest: &str,
        now_ms: u64,
    ) -> Result<WorkItemRecord, TaskQueueError> {
        if output_digest.trim().is_empty() {
            return Err(TaskQueueError::InvalidItem(
                "output_digest must not be empty".to_string(),
            ));
        }

        let txn = self
            .db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

        let completed = {
            let mut items = txn
                .open_table(TASK_ITEMS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let Some(raw) = items
                .get(item_id)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?
            else {
                return Err(TaskQueueError::ItemNotFound {
                    item_id: item_id.to_string(),
                });
            };
            let mut record: WorkItemRecord = serde_json::from_slice(raw.value())
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            drop(raw);

            if record.state != WorkItemState::Leased {
                return Err(TaskQueueError::InvalidLeaseToken {
                    item_id: item_id.to_string(),
                });
            }
            let Some(lease) = &record.active_lease else {
                return Err(TaskQueueError::InvalidLeaseToken {
                    item_id: item_id.to_string(),
                });
            };
            if lease.lease_token != lease_token {
                return Err(TaskQueueError::InvalidLeaseToken {
                    item_id: item_id.to_string(),
                });
            }
            if lease.expires_at_ms <= now_ms {
                return Err(TaskQueueError::LeaseExpired {
                    item_id: item_id.to_string(),
                    expires_at_ms: lease.expires_at_ms,
                    now_ms,
                });
            }

            record.state = WorkItemState::Completed;
            record.active_lease = None;
            record.output_digest = Some(output_digest.to_string());

            let encoded = serde_json::to_vec(&record)
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            items
                .insert(item_id, encoded.as_slice())
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

            record
        };

        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(completed)
    }

    /// Reclaims expired leases belonging strictly to `queue_name`, returning them to `Queued` state.
    pub fn reclaim_expired_leases_for_queue(
        &self,
        queue_name: &str,
        now_ms: u64,
    ) -> Result<Vec<String>, TaskQueueError> {
        if queue_name.trim().is_empty() {
            return Err(TaskQueueError::InvalidConfig(
                "queue_name must not be empty".to_string(),
            ));
        }
        self.reclaim_expired_leases_filtered(Some(queue_name), now_ms)
    }

    /// Reclaims all leases across all queues whose `expires_at_ms <= now_ms`, returning them to `Queued` state.
    pub fn reclaim_expired_leases(&self, now_ms: u64) -> Result<Vec<String>, TaskQueueError> {
        self.reclaim_expired_leases_filtered(None, now_ms)
    }

    fn reclaim_expired_leases_filtered(
        &self,
        queue_filter: Option<&str>,
        now_ms: u64,
    ) -> Result<Vec<String>, TaskQueueError> {
        let txn = self
            .db
            .begin_write()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

        let reclaimed_ids = {
            let mut items = txn
                .open_table(TASK_ITEMS)
                .map_err(|err| TaskQueueError::Storage(err.to_string()))?;

            let mut expired_records = Vec::new();
            {
                let iter = items
                    .iter()
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                for entry in iter {
                    let (_key, raw) = entry.map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                    let record: WorkItemRecord = serde_json::from_slice(raw.value())
                        .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
                    if let Some(target_queue) = queue_filter
                        && record.item.queue_name != target_queue
                    {
                        continue;
                    }
                    if record.state == WorkItemState::Leased
                        && record
                            .active_lease
                            .as_ref()
                            .is_some_and(|lease| lease.expires_at_ms <= now_ms)
                    {
                        expired_records.push(record);
                    }
                }
            }

            let mut reclaimed = Vec::with_capacity(expired_records.len());
            for mut record in expired_records {
                record.state = WorkItemState::Queued;
                record.active_lease = None;
                let item_id = record.item.item_id.clone();
                let encoded = serde_json::to_vec(&record)
                    .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
                items
                    .insert(item_id.as_str(), encoded.as_slice())
                    .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
                reclaimed.push(item_id);
            }
            reclaimed.sort();
            reclaimed
        };

        txn.commit()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        Ok(reclaimed_ids)
    }

    /// Fetches a single persisted [`WorkItemRecord`] by `item_id`.
    pub fn get_item(&self, item_id: &str) -> Result<Option<WorkItemRecord>, TaskQueueError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        let items = match txn.open_table(TASK_ITEMS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(TaskQueueError::Storage(err.to_string())),
        };
        let Some(raw) = items
            .get(item_id)
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?
        else {
            return Ok(None);
        };
        let record: WorkItemRecord = serde_json::from_slice(raw.value())
            .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
        Ok(Some(record))
    }

    /// Lists all items belonging to `queue_name`, sorted by `enqueue_seq`.
    pub fn list_queue_items(&self, queue_name: &str) -> Result<Vec<WorkItemRecord>, TaskQueueError> {
        let txn = self
            .db
            .begin_read()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        let items = match txn.open_table(TASK_ITEMS) {
            Ok(table) => table,
            Err(TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
            Err(err) => return Err(TaskQueueError::Storage(err.to_string())),
        };
        let iter = items
            .iter()
            .map_err(|err| TaskQueueError::Storage(err.to_string()))?;
        let mut records = Vec::new();
        for entry in iter {
            let (_key, raw) = entry.map_err(|err| TaskQueueError::Storage(err.to_string()))?;
            let record: WorkItemRecord = serde_json::from_slice(raw.value())
                .map_err(|err| TaskQueueError::Serialization(err.to_string()))?;
            if record.item.queue_name == queue_name {
                records.push(record);
            }
        }
        records.sort_by_key(|r| r.enqueue_seq);
        Ok(records)
    }
}

fn validate_item(item: &QueuedWorkItem) -> Result<(), TaskQueueError> {
    if item.item_id.trim().is_empty() {
        return Err(TaskQueueError::InvalidItem(
            "item_id must not be empty".to_string(),
        ));
    }
    if item.queue_name.trim().is_empty() {
        return Err(TaskQueueError::InvalidItem(
            "queue_name must not be empty".to_string(),
        ));
    }
    if item.workflow_name.trim().is_empty() {
        return Err(TaskQueueError::InvalidItem(
            "workflow_name must not be empty".to_string(),
        ));
    }
    if item.workflow_revision.trim().is_empty() {
        return Err(TaskQueueError::InvalidItem(
            "workflow_revision must not be empty".to_string(),
        ));
    }
    if item.payload_blake3.trim().is_empty() {
        return Err(TaskQueueError::InvalidItem(
            "payload_blake3 must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn generate_opaque_lease_token(
    item_id: &str,
    worker_id: &str,
    workflow_revision: &str,
    attempt_count: u32,
    now_ms: u64,
) -> Result<String, TaskQueueError> {
    let mut secret_entropy = [0u8; 32];
    let mut urandom = std::fs::File::open("/dev/urandom").map_err(|err| {
        TaskQueueError::Storage(format!("failed to open OS entropy source /dev/urandom: {err}"))
    })?;
    urandom.read_exact(&mut secret_entropy).map_err(|err| {
        TaskQueueError::Storage(format!("failed to read OS entropy for lease token: {err}"))
    })?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.fleet_task_queue.opaque_lease.v2\0");
    hasher.update(&secret_entropy);
    hasher.update(&(item_id.len() as u64).to_le_bytes());
    hasher.update(item_id.as_bytes());
    hasher.update(&(worker_id.len() as u64).to_le_bytes());
    hasher.update(worker_id.as_bytes());
    hasher.update(&(workflow_revision.len() as u64).to_le_bytes());
    hasher.update(workflow_revision.as_bytes());
    hasher.update(&attempt_count.to_le_bytes());
    hasher.update(&now_ms.to_le_bytes());
    Ok(hasher.finalize().to_hex().to_string())
}
