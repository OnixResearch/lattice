//! Lifecycle Hooks (#55) and Guaranteed `finally` Cleanup (#53).
//!
//! Enforces strict replay suppression (`is_replay == true` spawns zero processes),
//! fail-closed local-effects authority (`local_effects_allowed == false` returns
//! `DeniedAuthority`), bounded execution timeouts, secret-redacted JSON context
//! on stdin, and failure isolation so a failing hook never corrupts the DAG's
//! terminal outcome.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::Serialize;
use thiserror::Error;

use crate::temporal_runtime::cassette::redact_secrets;

/// Maximum allowed hook or compensation timeout in seconds (prevents `Instant` overflow).
pub const MAX_HOOK_TIMEOUT_SECS: u64 = 3_600;

/// Maximum stdout/stderr bytes captured per bounded hook or compensation invocation.
pub const MAX_HOOK_OUTPUT_BYTES: usize = 65_536;

/// Typed execution authority mode for lifecycle hooks, `finally` guards, and Saga compensations.
///
/// Replaces ambiguous caller booleans so replay suppression and authority denial are explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectExecutionMode {
    Replay,
    LiveDenied,
    LiveAuthorized,
}

impl EffectExecutionMode {
    /// Derives the typed mode from explicit executor flags (replay always overrides live authority).
    #[must_use]
    pub const fn from_executor_flags(local_effects_allowed: bool, is_replay: bool) -> Self {
        if is_replay {
            Self::Replay
        } else if local_effects_allowed {
            Self::LiveAuthorized
        } else {
            Self::LiveDenied
        }
    }
}

/// Lifecycle events emitted by the workflow runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleEvent {
    OnRunStart,
    OnNodeComplete,
    OnNodeFailure,
    OnNodeTimeout,
    OnRunComplete,
    OnRunFinally,
}

/// Validation errors for lifecycle hook specifications.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HookValidationError {
    #[error("lifecycle hook `{name}` sets allow_on_replay=true, which is strictly forbidden")]
    ReplayExecutionForbidden { name: String },

    #[error("lifecycle hook name must not be empty")]
    EmptyName,

    #[error("lifecycle hook `{name}` command must not be empty")]
    EmptyCommand { name: String },

    #[error("lifecycle hook `{name}` timeout_secs must be within 1..={MAX_HOOK_TIMEOUT_SECS}")]
    InvalidTimeout { name: String },

    #[error("finally guard hook `{name}` must target OnRunFinally, got {event:?}")]
    InvalidFinallyEvent { name: String, event: LifecycleEvent },
}

/// Declarative specification for a bounded lifecycle hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleHookSpec {
    pub name: String,
    pub event: LifecycleEvent,
    pub command: String,
    pub timeout_secs: u64,
    pub allow_on_replay: bool,
}

impl LifecycleHookSpec {
    /// Validates hook safety invariants.
    ///
    /// Rejects `allow_on_replay == true` because lifecycle hooks must NEVER
    /// execute during deterministic replay.
    pub fn validate(&self) -> Result<(), HookValidationError> {
        if self.name.trim().is_empty() {
            return Err(HookValidationError::EmptyName);
        }
        if self.allow_on_replay {
            return Err(HookValidationError::ReplayExecutionForbidden {
                name: self.name.clone(),
            });
        }
        if self.command.trim().is_empty() {
            return Err(HookValidationError::EmptyCommand {
                name: self.name.clone(),
            });
        }
        if self.timeout_secs == 0 || self.timeout_secs > MAX_HOOK_TIMEOUT_SECS {
            return Err(HookValidationError::InvalidTimeout {
                name: self.name.clone(),
            });
        }
        Ok(())
    }
}

/// Strictly non-secret metadata passed as redacted JSON on hook stdin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookContext {
    pub workflow_name: String,
    pub workflow_revision: String,
    pub run_id: u64,
    pub event: LifecycleEvent,
    pub node_id: Option<u64>,
    pub node_label: Option<String>,
    pub error_code: Option<String>,
    pub run_status: String,
}

impl HookContext {
    /// Returns a cloned copy with all string fields passed through secret redaction.
    #[must_use]
    pub fn redacted(&self) -> Self {
        Self {
            workflow_name: redact_secrets(&self.workflow_name),
            workflow_revision: redact_secrets(&self.workflow_revision),
            run_id: self.run_id,
            event: self.event,
            node_id: self.node_id,
            node_label: self.node_label.as_deref().map(redact_secrets),
            error_code: self.error_code.as_deref().map(redact_secrets),
            run_status: redact_secrets(&self.run_status),
        }
    }

    /// Serializes the redacted context as compact JSON for stdin delivery.
    pub fn redacted_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.redacted())
    }
}

/// Result of dispatching a single lifecycle hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookOutcome {
    Succeeded {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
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
    ValidationRejected {
        reason: String,
    },
}

/// Recorded execution result for a single hook invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookExecutionRecord {
    pub hook_name: String,
    pub event: LifecycleEvent,
    pub outcome: HookOutcome,
}

/// Isolated report of all hook executions for a dispatch or guarded run.
///
/// Failures recorded here never overwrite or corrupt the underlying DAG's
/// terminal status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookExecutionReport {
    pub records: Vec<HookExecutionRecord>,
}

impl HookExecutionReport {
    /// Returns `true` if every recorded hook succeeded.
    #[must_use]
    pub fn all_succeeded(&self) -> bool {
        self.records
            .iter()
            .all(|record| matches!(record.outcome, HookOutcome::Succeeded { .. }))
    }

    /// Returns `true` if any hook failed, timed out, or was rejected.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.records.iter().any(|record| {
            matches!(
                record.outcome,
                HookOutcome::Failed { .. }
                    | HookOutcome::TimedOut { .. }
                    | HookOutcome::ValidationRejected { .. }
            )
        })
    }

    /// Counts how many hooks were suppressed due to replay mode.
    #[must_use]
    pub fn suppressed_count(&self) -> usize {
        self.records
            .iter()
            .filter(|record| matches!(record.outcome, HookOutcome::SuppressedReplay))
            .count()
    }

    /// Counts how many hooks were denied due to missing local-effects authority.
    #[must_use]
    pub fn denied_count(&self) -> usize {
        self.records
            .iter()
            .filter(|record| matches!(record.outcome, HookOutcome::DeniedAuthority))
            .count()
    }

    /// Counts how many hooks actually spawned a process (succeeded, failed, or timed out).
    #[must_use]
    pub fn executed_count(&self) -> usize {
        self.records
            .iter()
            .filter(|record| {
                matches!(
                    record.outcome,
                    HookOutcome::Succeeded { .. }
                        | HookOutcome::Failed { .. }
                        | HookOutcome::TimedOut { .. }
                )
            })
            .count()
    }

    /// Appends all records from another report into this one.
    pub fn extend_from(&mut self, other: Self) {
        self.records.extend(other.records);
    }
}

/// Dispatches lifecycle hooks with replay suppression, fail-closed authority
/// checks, bounded timeouts, and failure isolation.
#[derive(Debug, Clone)]
pub struct HookDispatcher {
    hooks: Vec<LifecycleHookSpec>,
    mode: EffectExecutionMode,
}

impl HookDispatcher {
    /// Creates a new `HookDispatcher` with an explicit typed [`EffectExecutionMode`],
    /// validating all hook specs upfront.
    pub fn with_mode(
        hooks: Vec<LifecycleHookSpec>,
        mode: EffectExecutionMode,
    ) -> Result<Self, HookValidationError> {
        for hook in &hooks {
            hook.validate()?;
        }
        Ok(Self { hooks, mode })
    }

    /// Creates a new `HookDispatcher` from executor flags, validating all hook specs upfront.
    pub fn new(
        hooks: Vec<LifecycleHookSpec>,
        local_effects_allowed: bool,
        is_replay: bool,
    ) -> Result<Self, HookValidationError> {
        Self::with_mode(
            hooks,
            EffectExecutionMode::from_executor_flags(local_effects_allowed, is_replay),
        )
    }

    /// Returns the typed execution authority mode.
    #[must_use]
    pub const fn mode(&self) -> EffectExecutionMode {
        self.mode
    }

    /// Returns whether local side effects are permitted by this dispatcher.
    #[must_use]
    pub const fn local_effects_allowed(&self) -> bool {
        matches!(self.mode, EffectExecutionMode::LiveAuthorized)
    }

    /// Returns whether this dispatcher is running in replay mode.
    #[must_use]
    pub const fn is_replay(&self) -> bool {
        matches!(self.mode, EffectExecutionMode::Replay)
    }

    /// Dispatches all registered hooks matching `event`.
    ///
    /// Hook failures are isolated inside the returned `HookExecutionReport` so
    /// they never propagate into or corrupt the DAG's terminal status.
    #[must_use]
    pub fn dispatch(&self, event: LifecycleEvent, context: &HookContext) -> HookExecutionReport {
        let mut report = HookExecutionReport::default();

        for hook in self.hooks.iter().filter(|hook| hook.event == event) {
            if let Err(err) = hook.validate() {
                report.records.push(HookExecutionRecord {
                    hook_name: hook.name.clone(),
                    event,
                    outcome: HookOutcome::ValidationRejected {
                        reason: err.to_string(),
                    },
                });
                continue;
            }

            match self.mode {
                EffectExecutionMode::Replay => {
                    report.records.push(HookExecutionRecord {
                        hook_name: hook.name.clone(),
                        event,
                        outcome: HookOutcome::SuppressedReplay,
                    });
                    continue;
                }
                EffectExecutionMode::LiveDenied => {
                    report.records.push(HookExecutionRecord {
                        hook_name: hook.name.clone(),
                        event,
                        outcome: HookOutcome::DeniedAuthority,
                    });
                    continue;
                }
                EffectExecutionMode::LiveAuthorized => {}
            }

            let mut event_ctx = context.clone();
            event_ctx.event = event;
            let payload = match event_ctx.redacted_json() {
                Ok(json) => json,
                Err(err) => {
                    report.records.push(HookExecutionRecord {
                        hook_name: hook.name.clone(),
                        event,
                        outcome: HookOutcome::Failed {
                            exit_code: None,
                            stdout: String::new(),
                            stderr: String::new(),
                            reason: format!("failed to serialize hook context: {err}"),
                        },
                    });
                    continue;
                }
            };

            let outcome = run_bounded_shell_command(&hook.command, &payload, hook.timeout_secs);
            report.records.push(HookExecutionRecord {
                hook_name: hook.name.clone(),
                event,
                outcome,
            });
        }

        report
    }
}

/// Guaranteed `finally` cleanup guard (#53).
///
/// Ensures `OnRunFinally` cleanup commands (such as Kiln claim release or
/// ephemeral worktree pruning) execute even when the main DAG fails, times out,
/// or exits early — while strictly suppressing execution during replay or when
/// local effects authority is denied.
#[derive(Debug)]
pub struct FinallyGuard {
    dispatcher: HookDispatcher,
    base_context: HookContext,
    disarmed: bool,
}

impl FinallyGuard {
    /// Creates a new `FinallyGuard` after validating that every spec is a valid
    /// `LifecycleEvent::OnRunFinally` hook with `allow_on_replay == false`.
    pub fn new(
        specs: Vec<LifecycleHookSpec>,
        local_effects_allowed: bool,
        is_replay: bool,
        base_context: HookContext,
    ) -> Result<Self, HookValidationError> {
        for spec in &specs {
            spec.validate()?;
            if spec.event != LifecycleEvent::OnRunFinally {
                return Err(HookValidationError::InvalidFinallyEvent {
                    name: spec.name.clone(),
                    event: spec.event,
                });
            }
        }
        let dispatcher = HookDispatcher::new(specs, local_effects_allowed, is_replay)?;
        Ok(Self {
            dispatcher,
            base_context,
            disarmed: false,
        })
    }

    /// Executes `dag_fn` and unconditionally runs all `OnRunFinally` cleanup
    /// specs afterward, preserving the exact `Result<T, E>` returned by `dag_fn`
    /// even if a cleanup hook fails.
    pub fn run_guarded<T, E, F>(
        specs: Vec<LifecycleHookSpec>,
        local_effects_allowed: bool,
        is_replay: bool,
        base_context: HookContext,
        dag_fn: F,
    ) -> Result<(Result<T, E>, HookExecutionReport), HookValidationError>
    where
        F: FnOnce() -> Result<T, E>,
        E: std::fmt::Display,
    {
        let guard = Self::new(specs, local_effects_allowed, is_replay, base_context)?;
        let dag_result = dag_fn();
        let (run_status, error_code) = match &dag_result {
            Ok(_) => ("completed".to_owned(), None),
            Err(err) => ("failed".to_owned(), Some(err.to_string())),
        };
        let report = guard.finish(run_status, error_code);
        Ok((dag_result, report))
    }

    /// Explicitly finishes the guard, dispatching all `OnRunFinally` hooks with
    /// the provided terminal `run_status` and optional `error_code`.
    #[must_use]
    pub fn finish(
        mut self,
        run_status: impl Into<String>,
        error_code: Option<String>,
    ) -> HookExecutionReport {
        self.disarmed = true;
        let mut ctx = self.base_context.clone();
        ctx.event = LifecycleEvent::OnRunFinally;
        ctx.run_status = run_status.into();
        if error_code.is_some() {
            ctx.error_code = error_code;
        }
        self.dispatcher.dispatch(LifecycleEvent::OnRunFinally, &ctx)
    }
}

impl Drop for FinallyGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.disarmed = true;
            let mut ctx = self.base_context.clone();
            ctx.event = LifecycleEvent::OnRunFinally;
            ctx.run_status = "aborted".to_owned();
            let _ = self.dispatcher.dispatch(LifecycleEvent::OnRunFinally, &ctx);
        }
    }
}

/// Runs a shell command through Lattice's bounded process-group runner
/// (`crate::process::shell::run_bounded_clear_environment_observed_with_cancellation`)
/// with a cleared/admitted minimal environment, strict byte limits, process-group
/// teardown on timeout, and redacted JSON on stdin.
pub(crate) fn run_bounded_shell_command(
    command: &str,
    stdin_payload: &str,
    timeout_secs: u64,
) -> HookOutcome {
    if timeout_secs == 0 || timeout_secs > MAX_HOOK_TIMEOUT_SECS {
        return HookOutcome::ValidationRejected {
            reason: format!("timeout_secs={timeout_secs} outside 1..={MAX_HOOK_TIMEOUT_SECS}"),
        };
    }

    let config = crate::process::core::RuntimeConfig::default();
    let mut admitted_env = BTreeMap::new();
    let path_value = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned());
    admitted_env.insert("PATH".to_owned(), path_value);

    let request = crate::agent_node::ProcessRequest {
        program: config.shell_program.clone(),
        args: vec!["-c".to_owned(), command.to_owned()],
        cwd: None,
        env: admitted_env,
        stdin: stdin_payload.as_bytes().to_vec(),
        timeout_secs,
        output_limit_bytes: MAX_HOOK_OUTPUT_BYTES,
    };

    match crate::process::shell::run_bounded_clear_environment_observed_with_cancellation(
        &request,
        &config,
        None,
    ) {
        Ok(observation) => {
            let stdout = redact_secrets(&String::from_utf8_lossy(&observation.output.stdout));
            let stderr = redact_secrets(&String::from_utf8_lossy(&observation.output.stderr));
            match observation.stop {
                None => match observation.output.status_code {
                    Some(0) => HookOutcome::Succeeded {
                        exit_code: 0,
                        stdout,
                        stderr,
                    },
                    code => HookOutcome::Failed {
                        exit_code: code,
                        stdout,
                        stderr,
                        reason: format!("command exited with status {code:?}"),
                    },
                },
                Some(crate::agent_node::ProcessError::Timeout) => {
                    HookOutcome::TimedOut { timeout_secs }
                }
                Some(err) => HookOutcome::Failed {
                    exit_code: observation.output.status_code,
                    stdout,
                    stderr,
                    reason: err.to_string(),
                },
            }
        }
        Err(crate::agent_node::ProcessError::Timeout) => HookOutcome::TimedOut { timeout_secs },
        Err(err) => HookOutcome::Failed {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            reason: err.to_string(),
        },
    }
}
