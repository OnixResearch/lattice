//! Per-Node Saga Compensations (#61).
//!
//! Records completed compensatable steps in forward execution order and
//! executes paired undo handlers strictly in reverse (LIFO) order ONLY for
//! steps that actually completed. Never runs during replay (`SuppressedReplay`),
//! fails closed without authority (`DeniedAuthority`), and continues remaining
//! compensations even if an individual undo handler fails.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;
use thiserror::Error;

use crate::temporal_runtime::hooks::EffectExecutionMode;
use crate::temporal_runtime::hooks::HookContext;
use crate::temporal_runtime::hooks::HookOutcome;
use crate::temporal_runtime::hooks::MAX_HOOK_TIMEOUT_SECS;
use crate::temporal_runtime::hooks::run_bounded_shell_command;

/// Validation errors for saga compensation specifications.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SagaValidationError {
    #[error("compensation step_id must not be empty")]
    EmptyStepId,

    #[error("compensation `{step_id}` command must not be empty")]
    EmptyCommand { step_id: String },

    #[error("compensation `{step_id}` timeout_secs must be within 1..={MAX_HOOK_TIMEOUT_SECS}")]
    InvalidTimeout { step_id: String },

    #[error("compensation step `{step_id}` was already recorded as completed")]
    DuplicateStep { step_id: String },

    #[error("saga journal has already entered rollback and cannot record new completed steps")]
    AlreadyFinalized,
}

/// Declarative specification of a single node's compensating undo handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompensationSpec {
    pub step_id: String,
    pub node_id: u64,
    pub command: String,
    pub timeout_secs: u64,
}

impl CompensationSpec {
    /// Validates basic invariants on the compensation spec.
    pub fn validate(&self) -> Result<(), SagaValidationError> {
        if self.step_id.trim().is_empty() {
            return Err(SagaValidationError::EmptyStepId);
        }
        if self.command.trim().is_empty() {
            return Err(SagaValidationError::EmptyCommand {
                step_id: self.step_id.clone(),
            });
        }
        if self.timeout_secs == 0 || self.timeout_secs > MAX_HOOK_TIMEOUT_SECS {
            return Err(SagaValidationError::InvalidTimeout {
                step_id: self.step_id.clone(),
            });
        }
        Ok(())
    }
}

/// Outcome of attempting to run a single compensating undo handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompensationOutcome {
    Succeeded {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    AlreadyCompensated,
    Failed {
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
        reason: String,
    },
    TimedOut {
        timeout_secs: u64,
    },
    SuppressedReplay,
    DeniedAuthority,
}

/// Logged result for a single step during LIFO saga rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompensationRecord {
    pub step_id: String,
    pub node_id: u64,
    pub outcome: CompensationOutcome,
}

/// Complete report of a LIFO saga rollback pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SagaRollbackReport {
    pub records: Vec<CompensationRecord>,
}

impl SagaRollbackReport {
    /// Returns `true` if every attempted compensation succeeded.
    #[must_use]
    pub fn all_succeeded(&self) -> bool {
        self.records.iter().all(|record| {
            matches!(
                record.outcome,
                CompensationOutcome::Succeeded { .. } | CompensationOutcome::AlreadyCompensated
            )
        })
    }

    /// Returns `true` if any compensation failed or timed out.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.records.iter().any(|record| {
            matches!(
                record.outcome,
                CompensationOutcome::Failed { .. } | CompensationOutcome::TimedOut { .. }
            )
        })
    }

    /// Returns the step IDs in the exact order they were processed (LIFO).
    #[must_use]
    pub fn processed_step_ids(&self) -> Vec<&str> {
        self.records
            .iter()
            .map(|record| record.step_id.as_str())
            .collect()
    }

    /// Counts how many compensations were suppressed due to replay mode.
    #[must_use]
    pub fn suppressed_count(&self) -> usize {
        self.records
            .iter()
            .filter(|record| matches!(record.outcome, CompensationOutcome::SuppressedReplay))
            .count()
    }

    /// Counts how many compensations were denied due to missing authority.
    #[must_use]
    pub fn denied_count(&self) -> usize {
        self.records
            .iter()
            .filter(|record| matches!(record.outcome, CompensationOutcome::DeniedAuthority))
            .count()
    }
}

/// Append-only journal of completed compensatable workflow steps with
/// per-step idempotency tracking so successful undos never double-fire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SagaJournal {
    completed_steps: Vec<CompensationSpec>,
    #[serde(default)]
    recorded_step_ids: BTreeSet<String>,
    #[serde(default)]
    compensated_step_ids: BTreeSet<String>,
    #[serde(default)]
    finalized: bool,
}

impl SagaJournal {
    /// Creates an empty saga journal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a step that has actually completed, appending its compensation
    /// handler in forward execution order. Rejects duplicates and post-rollback appends.
    pub fn record_completed(&mut self, spec: CompensationSpec) -> Result<(), SagaValidationError> {
        if self.finalized {
            return Err(SagaValidationError::AlreadyFinalized);
        }
        spec.validate()?;
        if !self.recorded_step_ids.insert(spec.step_id.clone()) {
            return Err(SagaValidationError::DuplicateStep {
                step_id: spec.step_id,
            });
        }
        self.completed_steps.push(spec);
        Ok(())
    }

    /// Returns the recorded completed steps in forward execution order.
    #[must_use]
    pub fn completed_steps(&self) -> &[CompensationSpec] {
        &self.completed_steps
    }

    /// Returns the number of completed compensatable steps in the journal.
    #[must_use]
    pub fn len(&self) -> usize {
        self.completed_steps.len()
    }

    /// Returns `true` if no compensatable steps have been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.completed_steps.is_empty()
    }

    /// Executes paired undo handlers strictly in reverse (LIFO) order ONLY for
    /// steps recorded as completed that have not already succeeded on an earlier pass.
    #[must_use]
    pub fn compensate_lifo_with_mode(
        &mut self,
        mode: EffectExecutionMode,
        ctx: &HookContext,
    ) -> SagaRollbackReport {
        self.finalized = true;
        let mut report = SagaRollbackReport::default();

        for spec in self.completed_steps.iter().rev() {
            if self.compensated_step_ids.contains(&spec.step_id) {
                report.records.push(CompensationRecord {
                    step_id: spec.step_id.clone(),
                    node_id: spec.node_id,
                    outcome: CompensationOutcome::AlreadyCompensated,
                });
                continue;
            }

            match mode {
                EffectExecutionMode::Replay => {
                    report.records.push(CompensationRecord {
                        step_id: spec.step_id.clone(),
                        node_id: spec.node_id,
                        outcome: CompensationOutcome::SuppressedReplay,
                    });
                    continue;
                }
                EffectExecutionMode::LiveDenied => {
                    report.records.push(CompensationRecord {
                        step_id: spec.step_id.clone(),
                        node_id: spec.node_id,
                        outcome: CompensationOutcome::DeniedAuthority,
                    });
                    continue;
                }
                EffectExecutionMode::LiveAuthorized => {}
            }

            let mut step_ctx = ctx.clone();
            step_ctx.node_id = Some(spec.node_id);
            step_ctx.node_label = Some(spec.step_id.clone());

            let payload = match step_ctx.redacted_json() {
                Ok(json) => json,
                Err(err) => {
                    report.records.push(CompensationRecord {
                        step_id: spec.step_id.clone(),
                        node_id: spec.node_id,
                        outcome: CompensationOutcome::Failed {
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            reason: format!("failed to serialize compensation context: {err}"),
                        },
                    });
                    continue;
                }
            };

            let outcome = match run_bounded_shell_command(&spec.command, &payload, spec.timeout_secs)
            {
                HookOutcome::Succeeded {
                    exit_code,
                    stdout,
                    stderr,
                } => {
                    self.compensated_step_ids.insert(spec.step_id.clone());
                    CompensationOutcome::Succeeded {
                        exit_code,
                        stdout,
                        stderr,
                    }
                }
                HookOutcome::Failed {
                    exit_code,
                    stdout,
                    stderr,
                    reason,
                } => CompensationOutcome::Failed {
                    exit_code,
                    stdout,
                    stderr,
                    reason,
                },
                HookOutcome::TimedOut { timeout_secs } => {
                    CompensationOutcome::TimedOut { timeout_secs }
                }
                HookOutcome::SuppressedReplay => CompensationOutcome::SuppressedReplay,
                HookOutcome::DeniedAuthority => CompensationOutcome::DeniedAuthority,
                HookOutcome::ValidationRejected { reason } => CompensationOutcome::Failed {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    reason,
                },
            };

            report.records.push(CompensationRecord {
                step_id: spec.step_id.clone(),
                node_id: spec.node_id,
                outcome,
            });
        }

        report
    }

    /// Executes paired undo handlers strictly in reverse (LIFO) order ONLY for
    /// steps recorded as completed.
    #[must_use]
    pub fn compensate_lifo(
        &mut self,
        local_effects_allowed: bool,
        is_replay: bool,
        ctx: &HookContext,
    ) -> SagaRollbackReport {
        self.compensate_lifo_with_mode(
            EffectExecutionMode::from_executor_flags(local_effects_allowed, is_replay),
            ctx,
        )
    }
}
