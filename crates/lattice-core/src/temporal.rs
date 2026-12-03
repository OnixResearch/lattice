//! Pure, zero-I/O, zero-clock Temporal-parity primitives for Lattice workflows.
//!
//! Covers four deterministic domain primitives:
//! - Typed retry policies and bounded exponential backoff with deterministic jitter (#57)
//! - Bounded dynamic map/scatter fan-out planning with disjoint-scope enforcement (#52)
//! - Activity heartbeats, bounded checkpoint payloads, and monotonic liveness math (#56)
//! - Indexed workflow search attributes with strict key/value bounds and filtering (#62)
//!
//! All timestamps are explicit `u64` epoch-millisecond arguments. No filesystem,
//! process, network, persistence, clock, provider, or terminal effects are performed.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;

use serde::Deserialize;
use serde::Serialize;

// ============================================================================
// Shared secret-key guard
// ============================================================================

/// Case-insensitive substrings forbidden in heartbeat metadata and search-attribute keys.
pub const FORBIDDEN_SECRET_PATTERNS: &[&str] = &["token", "secret", "password", "key"];

fn find_forbidden_secret_pattern(input: &str) -> Option<&'static str> {
    let lower = input.to_ascii_lowercase();
    FORBIDDEN_SECRET_PATTERNS
        .iter()
        .copied()
        .find(|pattern| lower.contains(pattern))
}

// ============================================================================
// #57 Typed Retry Policies
// ============================================================================

/// Minimum allowed `max_attempts` for a [`RetryPolicy`].
pub const MIN_RETRY_ATTEMPTS: u32 = 1;
/// Hard ceiling for `max_attempts` on a [`RetryPolicy`].
pub const MAX_RETRY_ATTEMPTS: u32 = 10;
/// Bounded jitter amplitude (`[-20%, +20%]`).
pub const RETRY_JITTER_FRACTION: f64 = 0.20;

const RETRY_JITTER_DOMAIN: &[u8] = b"lattice.temporal.retry-jitter.v1";

/// Declarative retry policy with hard attempt ceiling and bounded exponential backoff.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial_interval_ms: u64,
    pub backoff_coefficient: f64,
    pub max_interval_ms: u64,
    pub jitter: bool,
    pub non_retryable_error_codes: Vec<String>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_interval_ms: 1_000,
            backoff_coefficient: 2.0,
            max_interval_ms: 60_000,
            jitter: true,
            non_retryable_error_codes: Vec::new(),
        }
    }
}

/// Validation error for [`RetryPolicy`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryError {
    InvalidMaxAttempts { got: u32, min: u32, max: u32 },
    InvalidAttemptNumber { got: u32 },
    NonPositiveInterval { field: String },
    MaxIntervalBelowInitial { initial_interval_ms: u64, max_interval_ms: u64 },
    InvalidBackoffCoefficient { got: f64 },
    EmptyErrorCode,
}

impl fmt::Display for RetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMaxAttempts { got, min, max } => {
                write!(f, "max_attempts={got} outside allowed range {min}..={max}")
            }
            Self::InvalidAttemptNumber { got } => {
                write!(f, "attempt_number={got} must be >= 1")
            }
            Self::NonPositiveInterval { field } => {
                write!(f, "{field} must be greater than zero")
            }
            Self::MaxIntervalBelowInitial {
                initial_interval_ms,
                max_interval_ms,
            } => write!(
                f,
                "max_interval_ms ({max_interval_ms}) must be >= initial_interval_ms ({initial_interval_ms})"
            ),
            Self::InvalidBackoffCoefficient { got } => {
                write!(f, "backoff_coefficient ({got}) must be finite and >= 1.0")
            }
            Self::EmptyErrorCode => {
                write!(f, "non_retryable_error_codes must not contain empty entries")
            }
        }
    }
}

impl std::error::Error for RetryError {}

impl RetryPolicy {
    /// Validate policy bounds before executing retries.
    ///
    /// # Errors
    /// Returns [`RetryError`] if `max_attempts` is outside `1..=10`, intervals are
    /// non-positive or inverted, `backoff_coefficient` is non-finite or `< 1.0`,
    /// or any entry in `non_retryable_error_codes` is blank.
    pub fn validate(&self) -> Result<(), RetryError> {
        if !(MIN_RETRY_ATTEMPTS..=MAX_RETRY_ATTEMPTS).contains(&self.max_attempts) {
            return Err(RetryError::InvalidMaxAttempts {
                got: self.max_attempts,
                min: MIN_RETRY_ATTEMPTS,
                max: MAX_RETRY_ATTEMPTS,
            });
        }
        if self.initial_interval_ms == 0 {
            return Err(RetryError::NonPositiveInterval {
                field: "initial_interval_ms".to_owned(),
            });
        }
        if self.max_interval_ms == 0 {
            return Err(RetryError::NonPositiveInterval {
                field: "max_interval_ms".to_owned(),
            });
        }
        if self.max_interval_ms < self.initial_interval_ms {
            return Err(RetryError::MaxIntervalBelowInitial {
                initial_interval_ms: self.initial_interval_ms,
                max_interval_ms: self.max_interval_ms,
            });
        }
        if !self.backoff_coefficient.is_finite() || self.backoff_coefficient < 1.0 {
            return Err(RetryError::InvalidBackoffCoefficient {
                got: self.backoff_coefficient,
            });
        }
        if self
            .non_retryable_error_codes
            .iter()
            .any(|code| code.trim().is_empty())
        {
            return Err(RetryError::EmptyErrorCode);
        }
        Ok(())
    }
}

/// Pure retry evaluation decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryDecision {
    /// Never auto-retry an attempt whose external side-effect state is uncertain.
    StopUncertainEffect,
    /// Error code matched `non_retryable_error_codes`.
    StopNonRetryable,
    /// `attempt_number >= policy.max_attempts`.
    StopBudgetExhausted,
    /// Retry after the specified bounded backoff delay in milliseconds.
    RetryAfterMs(u64),
}

/// Evaluate whether a failed attempt should be retried and after what delay.
///
/// Validates `policy` and enforces 1-based `attempt_number >= 1` before evaluating.
/// Precedence is strict and fail-closed:
/// 1. `effect_uncertain` -> [`RetryDecision::StopUncertainEffect`]
/// 2. `error_code` in `policy.non_retryable_error_codes` -> [`RetryDecision::StopNonRetryable`]
/// 3. `attempt_number >= policy.max_attempts` -> [`RetryDecision::StopBudgetExhausted`]
/// 4. Bounded exponential backoff (`initial * coeff^(attempt-1)` clamped to `max_interval_ms`),
///    optionally perturbed by deterministic bounded jitter in `[-20%, +20%]` derived purely
///    from `blake3(jitter_seed, attempt_number)` and clamped to `[1, max_interval_ms]`.
///
/// # Errors
/// Returns [`RetryError`] if `policy` fails validation or `attempt_number == 0`.
pub fn evaluate_retry(
    policy: &RetryPolicy,
    attempt_number: u32,
    error_code: &str,
    effect_uncertain: bool,
    jitter_seed: u64,
) -> Result<RetryDecision, RetryError> {
    policy.validate()?;
    if attempt_number == 0 {
        return Err(RetryError::InvalidAttemptNumber { got: 0 });
    }
    if effect_uncertain {
        return Ok(RetryDecision::StopUncertainEffect);
    }
    if policy
        .non_retryable_error_codes
        .iter()
        .any(|code| code == error_code)
    {
        return Ok(RetryDecision::StopNonRetryable);
    }
    if attempt_number >= policy.max_attempts {
        return Ok(RetryDecision::StopBudgetExhausted);
    }

    let max_interval = policy.max_interval_ms;
    let max_f64 = max_interval as f64;
    let initial_f64 = policy.initial_interval_ms as f64;
    let coeff = policy.backoff_coefficient;

    let exponent = i32::try_from(attempt_number - 1).unwrap_or(i32::MAX);
    let raw_delay = initial_f64 * coeff.powi(exponent);
    let clamped_base = if !raw_delay.is_finite() || raw_delay >= max_f64 {
        max_f64
    } else {
        raw_delay.max(1.0)
    };

    let final_f64 = if policy.jitter {
        let jitter_factor = deterministic_jitter_factor(jitter_seed, attempt_number);
        (clamped_base * jitter_factor).round()
    } else {
        clamped_base.round()
    };

    let delay_ms = if !final_f64.is_finite() || final_f64 >= max_f64 {
        max_interval
    } else if final_f64 <= 1.0 {
        1
    } else {
        final_f64 as u64
    };

    Ok(RetryDecision::RetryAfterMs(delay_ms.clamp(1, max_interval)))
}

fn deterministic_jitter_factor(jitter_seed: u64, attempt_number: u32) -> f64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(RETRY_JITTER_DOMAIN);
    hasher.update(&jitter_seed.to_le_bytes());
    hasher.update(&attempt_number.to_le_bytes());
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let sample = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    // Map [0, u64::MAX] -> [-1.0, +1.0] -> [1.0 - 0.20, 1.0 + 0.20].
    let unit = (sample as f64) / (u64::MAX as f64);
    1.0 + (unit * 2.0 - 1.0) * RETRY_JITTER_FRACTION
}

// ============================================================================
// #52 Bounded Dynamic Map/Scatter Fan-Out
// ============================================================================

/// Minimum allowed `max_parallel` for a [`ScatterPolicy`].
pub const MIN_SCATTER_PARALLEL: u32 = 1;
/// Hard ceiling for `max_parallel` on a [`ScatterPolicy`].
pub const MAX_SCATTER_PARALLEL: u32 = 64;
/// Minimum allowed `max_items` for a [`ScatterPolicy`].
pub const MIN_SCATTER_ITEMS: usize = 1;
/// Hard ceiling for `max_items` on a [`ScatterPolicy`].
pub const MAX_SCATTER_ITEMS: usize = 256;
/// Hard ceiling for aggregate scope entries across all items in a scatter plan.
pub const MAX_SCATTER_TOTAL_SCOPES: usize = 1024;
/// Hard ceiling for aggregate serialized JSON payload bytes across all scatter items (1 MiB).
pub const MAX_SCATTER_TOTAL_PAYLOAD_BYTES: usize = 1_048_576;

const SCATTER_SLICE_DOMAIN: &[u8] = b"lattice.temporal.scatter-slice.v1";

/// Policy bounding dynamic map/scatter fan-out parallelism, item count, and scope isolation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScatterPolicy {
    pub max_parallel: u32,
    pub max_items: usize,
    pub require_disjoint_scopes: bool,
}

impl Default for ScatterPolicy {
    fn default() -> Self {
        Self {
            max_parallel: 8,
            max_items: 64,
            require_disjoint_scopes: true,
        }
    }
}

/// One logical work item submitted to [`plan_scatter`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScatterItem {
    pub item_key: String,
    pub scopes: Vec<String>,
    pub payload: serde_json::Value,
}

/// One planned scatter slice assigned to a wave with a deterministic `slice_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScatterSlice {
    pub slice_id: String,
    pub index: usize,
    pub wave_index: usize,
    pub item_key: String,
    pub scopes: Vec<String>,
    pub payload: serde_json::Value,
}

/// Deterministic batched execution plan for a bounded scatter fan-out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScatterPlan {
    pub waves: Vec<Vec<ScatterSlice>>,
    pub total_items: usize,
    pub max_parallel: u32,
}

/// Typed failure returned by [`ScatterPolicy::validate`] or [`plan_scatter`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScatterError {
    InvalidMaxParallel {
        got: u32,
        min: u32,
        max: u32,
    },
    InvalidMaxItems {
        got: usize,
        min: usize,
        max: usize,
    },
    EmptyItems,
    ItemCountExceeded {
        got: usize,
        max: usize,
    },
    EmptyItemKey {
        index: usize,
    },
    DuplicateItemKey {
        item_key: String,
    },
    MissingScope {
        item_key: String,
    },
    EmptyScope {
        item_key: String,
    },
    InvalidScope {
        item_key: String,
        scope: String,
    },
    ScopeCountExceeded {
        got: usize,
        max: usize,
    },
    PayloadBytesExceeded {
        got: usize,
        max: usize,
    },
    OverlappingScope {
        first_item_key: String,
        second_item_key: String,
        first_scope: String,
        second_scope: String,
    },
}

impl fmt::Display for ScatterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMaxParallel { got, min, max } => {
                write!(f, "max_parallel={got} outside allowed range {min}..={max}")
            }
            Self::InvalidMaxItems { got, min, max } => {
                write!(f, "max_items={got} outside allowed range {min}..={max}")
            }
            Self::EmptyItems => write!(f, "scatter requires at least one item"),
            Self::ItemCountExceeded { got, max } => {
                write!(f, "scatter item count ({got}) exceeds policy max_items ({max})")
            }
            Self::EmptyItemKey { index } => {
                write!(f, "scatter item at index {index} has an empty item_key")
            }
            Self::DuplicateItemKey { item_key } => {
                write!(f, "duplicate scatter item_key `{item_key}`")
            }
            Self::MissingScope { item_key } => {
                write!(
                    f,
                    "scatter item `{item_key}` must declare at least one scope when require_disjoint_scopes is enabled"
                )
            }
            Self::EmptyScope { item_key } => {
                write!(f, "scatter item `{item_key}` contains an empty scope entry")
            }
            Self::InvalidScope { item_key, scope } => {
                write!(
                    f,
                    "scatter item `{item_key}` contains non-canonical or unsafe scope `{scope}`"
                )
            }
            Self::ScopeCountExceeded { got, max } => {
                write!(f, "scatter aggregate scope count ({got}) exceeds limit ({max})")
            }
            Self::PayloadBytesExceeded { got, max } => {
                write!(
                    f,
                    "scatter aggregate payload size ({got} B) exceeds limit ({max} B)"
                )
            }
            Self::OverlappingScope {
                first_item_key,
                second_item_key,
                first_scope,
                second_scope,
            } => write!(
                f,
                "scatter items `{first_item_key}` (`{first_scope}`) and `{second_item_key}` (`{second_scope}`) have overlapping scopes"
            ),
        }
    }
}

impl std::error::Error for ScatterError {}

impl ScatterPolicy {
    /// Validate scatter policy hard ceilings (`1..=64` parallel, `1..=256` items).
    ///
    /// # Errors
    /// Returns [`ScatterError`] if `max_parallel` or `max_items` falls outside hard ceilings.
    pub fn validate(&self) -> Result<(), ScatterError> {
        if !(MIN_SCATTER_PARALLEL..=MAX_SCATTER_PARALLEL).contains(&self.max_parallel) {
            return Err(ScatterError::InvalidMaxParallel {
                got: self.max_parallel,
                min: MIN_SCATTER_PARALLEL,
                max: MAX_SCATTER_PARALLEL,
            });
        }
        if !(MIN_SCATTER_ITEMS..=MAX_SCATTER_ITEMS).contains(&self.max_items) {
            return Err(ScatterError::InvalidMaxItems {
                got: self.max_items,
                min: MIN_SCATTER_ITEMS,
                max: MAX_SCATTER_ITEMS,
            });
        }
        Ok(())
    }
}

/// Build a deterministic, wave-batched [`ScatterPlan`] from `items` under `policy`.
///
/// # Errors
/// Fails closed on invalid policy bounds, empty or oversized item lists, blank or
/// duplicate item keys, and (when `policy.require_disjoint_scopes` is true) missing,
/// empty, or overlapping scopes across items.
pub fn plan_scatter(
    items: &[ScatterItem],
    policy: &ScatterPolicy,
) -> Result<ScatterPlan, ScatterError> {
    policy.validate()?;

    if items.is_empty() {
        return Err(ScatterError::EmptyItems);
    }
    if items.len() > policy.max_items {
        return Err(ScatterError::ItemCountExceeded {
            got: items.len(),
            max: policy.max_items,
        });
    }

    let mut seen_keys = BTreeSet::new();
    let mut normalized_items: Vec<(String, Vec<String>)> = Vec::with_capacity(items.len());
    let mut total_scopes: usize = 0;
    let mut total_payload_bytes: usize = 0;

    for (index, item) in items.iter().enumerate() {
        let key = item.item_key.trim();
        if key.is_empty() {
            return Err(ScatterError::EmptyItemKey { index });
        }
        if !seen_keys.insert(key.to_owned()) {
            return Err(ScatterError::DuplicateItemKey {
                item_key: key.to_owned(),
            });
        }

        let payload_len = serde_json::to_vec(&item.payload)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        total_payload_bytes = total_payload_bytes.saturating_add(payload_len);
        if total_payload_bytes > MAX_SCATTER_TOTAL_PAYLOAD_BYTES {
            return Err(ScatterError::PayloadBytesExceeded {
                got: total_payload_bytes,
                max: MAX_SCATTER_TOTAL_PAYLOAD_BYTES,
            });
        }

        let mut normalized_scopes = Vec::with_capacity(item.scopes.len());
        for raw_scope in &item.scopes {
            let trimmed = raw_scope.trim();
            if trimmed.is_empty() {
                return Err(ScatterError::EmptyScope {
                    item_key: key.to_owned(),
                });
            }
            let Some(norm) = normalize_scope(trimmed) else {
                return Err(ScatterError::InvalidScope {
                    item_key: key.to_owned(),
                    scope: raw_scope.clone(),
                });
            };
            total_scopes = total_scopes.saturating_add(1);
            if total_scopes > MAX_SCATTER_TOTAL_SCOPES {
                return Err(ScatterError::ScopeCountExceeded {
                    got: total_scopes,
                    max: MAX_SCATTER_TOTAL_SCOPES,
                });
            }
            normalized_scopes.push(norm);
        }

        if policy.require_disjoint_scopes && normalized_scopes.is_empty() {
            return Err(ScatterError::MissingScope {
                item_key: key.to_owned(),
            });
        }

        normalized_items.push((key.to_owned(), normalized_scopes));
    }

    if policy.require_disjoint_scopes {
        for i in 0..normalized_items.len() {
            let (first_key, first_scopes) = &normalized_items[i];
            for (second_key, second_scopes) in &normalized_items[(i + 1)..] {
                for s1 in first_scopes {
                    for s2 in second_scopes {
                        if scopes_overlap(s1, s2) {
                            return Err(ScatterError::OverlappingScope {
                                first_item_key: first_key.clone(),
                                second_item_key: second_key.clone(),
                                first_scope: s1.clone(),
                                second_scope: s2.clone(),
                            });
                        }
                    }
                }
            }
        }
    }

    let wave_width = usize::try_from(policy.max_parallel).unwrap_or(1).max(1);
    let mut waves: Vec<Vec<ScatterSlice>> = Vec::with_capacity(items.len().div_ceil(wave_width));

    for (index, item) in items.iter().enumerate() {
        let wave_index = index / wave_width;
        let (key, norm_scopes) = &normalized_items[index];
        let slice_id = compute_slice_id(index, key, norm_scopes, &item.payload);
        let slice = ScatterSlice {
            slice_id,
            index,
            wave_index,
            item_key: key.clone(),
            scopes: norm_scopes.clone(),
            payload: item.payload.clone(),
        };
        if waves.len() <= wave_index {
            waves.push(Vec::with_capacity(wave_width));
        }
        waves[wave_index].push(slice);
    }

    Ok(ScatterPlan {
        waves,
        total_items: items.len(),
        max_parallel: policy.max_parallel,
    })
}

fn normalize_scope(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return None;
    }
    if trimmed.starts_with('/') {
        return None;
    }
    let mut components: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        components.push(part);
    }
    if components.is_empty() {
        Some(".".to_owned())
    } else {
        Some(components.join("/"))
    }
}

fn scopes_overlap(a: &str, b: &str) -> bool {
    if a == b || a == "." || b == "." || a == "/" || b == "/" {
        return true;
    }
    is_path_prefix(a, b) || is_path_prefix(b, a)
}

fn is_path_prefix(prefix: &str, candidate: &str) -> bool {
    candidate
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn compute_slice_id(
    index: usize,
    item_key: &str,
    scopes: &[String],
    payload: &serde_json::Value,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(SCATTER_SLICE_DOMAIN);
    hasher.update(&(index as u64).to_le_bytes());
    hasher.update(&(item_key.len() as u64).to_le_bytes());
    hasher.update(item_key.as_bytes());
    hasher.update(&(scopes.len() as u64).to_le_bytes());
    for scope in scopes {
        hasher.update(&(scope.len() as u64).to_le_bytes());
        hasher.update(scope.as_bytes());
    }
    let payload_json = serde_json::to_string(payload).unwrap_or_default();
    hasher.update(&(payload_json.len() as u64).to_le_bytes());
    hasher.update(payload_json.as_bytes());

    let digest = hasher.finalize();
    let hex = digest.to_hex();
    format!("slice-{}", &hex[..32])
}

// ============================================================================
// #56 Activity Heartbeats & Checkpoint Payload
// ============================================================================

/// Hard ceiling for serialized heartbeat payload size in bytes.
pub const MAX_HEARTBEAT_PAYLOAD_BYTES: usize = 4096;

/// Policy bounding heartbeat liveness timeout and checkpoint payload size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatPolicy {
    pub heartbeat_timeout_ms: u64,
    pub max_payload_bytes: usize,
}

impl Default for HeartbeatPolicy {
    fn default() -> Self {
        Self {
            heartbeat_timeout_ms: 30_000,
            max_payload_bytes: MAX_HEARTBEAT_PAYLOAD_BYTES,
        }
    }
}

/// Bounded activity heartbeat and checkpoint progress payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatRecord {
    pub run_id: u64,
    pub node_id: u64,
    pub recorded_at_ms: u64,
    pub step: u64,
    pub total_steps: Option<u64>,
    pub checkpoint_ref: Option<String>,
    pub progress_summary: Option<String>,
}

/// Monotonic heartbeat liveness status computed purely from explicit timestamps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HeartbeatStatus {
    Alive { remaining_ms: u64 },
    TimedOut { overdue_ms: u64 },
}

/// Typed validation error for [`HeartbeatPolicy`] and [`HeartbeatRecord`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeartbeatError {
    NonPositiveTimeout,
    InvalidMaxPayloadBytes { got: usize, max: usize },
    StepExceedsTotal { step: u64, total_steps: u64 },
    PayloadTooLarge { got: usize, max: usize },
    ForbiddenSecretPattern { field: String, pattern: String },
}

impl fmt::Display for HeartbeatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonPositiveTimeout => write!(f, "heartbeat_timeout_ms must be greater than zero"),
            Self::InvalidMaxPayloadBytes { got, max } => {
                write!(f, "max_payload_bytes ({got}) must be within 1..={max}")
            }
            Self::StepExceedsTotal { step, total_steps } => {
                write!(f, "heartbeat step ({step}) exceeds total_steps ({total_steps})")
            }
            Self::PayloadTooLarge { got, max } => {
                write!(f, "serialized heartbeat payload ({got} B) exceeds limit ({max} B)")
            }
            Self::ForbiddenSecretPattern { field, pattern } => {
                write!(
                    f,
                    "heartbeat field `{field}` contains forbidden secret pattern `{pattern}`"
                )
            }
        }
    }
}

impl std::error::Error for HeartbeatError {}

impl HeartbeatPolicy {
    /// Validate heartbeat timeout and payload byte ceiling (`1..=4096`).
    ///
    /// # Errors
    /// Returns [`HeartbeatError`] if `heartbeat_timeout_ms == 0` or `max_payload_bytes`
    /// is outside `1..=4096`.
    pub fn validate(&self) -> Result<(), HeartbeatError> {
        if self.heartbeat_timeout_ms == 0 {
            return Err(HeartbeatError::NonPositiveTimeout);
        }
        if self.max_payload_bytes == 0 || self.max_payload_bytes > MAX_HEARTBEAT_PAYLOAD_BYTES {
            return Err(HeartbeatError::InvalidMaxPayloadBytes {
                got: self.max_payload_bytes,
                max: MAX_HEARTBEAT_PAYLOAD_BYTES,
            });
        }
        Ok(())
    }
}

impl HeartbeatRecord {
    /// Validate this heartbeat record against `policy`.
    ///
    /// Checks policy bounds, `step <= total_steps` (when present), secret-key guard
    /// on `checkpoint_ref` and `progress_summary`, and bounded serialized byte size.
    ///
    /// # Errors
    /// Returns [`HeartbeatError`] on any policy, progress, secret-guard, or size violation.
    pub fn validate(&self, policy: &HeartbeatPolicy) -> Result<(), HeartbeatError> {
        policy.validate()?;

        if let Some(total_steps) = self.total_steps
            && self.step > total_steps
        {
            return Err(HeartbeatError::StepExceedsTotal {
                step: self.step,
                total_steps,
            });
        }

        if let Some(checkpoint_ref) = &self.checkpoint_ref
            && let Some(pattern) = find_forbidden_secret_pattern(checkpoint_ref)
        {
            return Err(HeartbeatError::ForbiddenSecretPattern {
                field: "checkpoint_ref".to_owned(),
                pattern: pattern.to_owned(),
            });
        }

        if let Some(progress_summary) = &self.progress_summary
            && let Some(pattern) = find_forbidden_secret_pattern(progress_summary)
        {
            return Err(HeartbeatError::ForbiddenSecretPattern {
                field: "progress_summary".to_owned(),
                pattern: pattern.to_owned(),
            });
        }

        let payload_bytes = serde_json::to_vec(self).map_or(usize::MAX, |bytes| bytes.len());
        if payload_bytes > policy.max_payload_bytes {
            return Err(HeartbeatError::PayloadTooLarge {
                got: payload_bytes,
                max: policy.max_payload_bytes,
            });
        }

        Ok(())
    }
}

/// Evaluate heartbeat liveness using pure monotonic epoch-millisecond arithmetic.
#[must_use]
pub const fn evaluate_heartbeat(
    last_beat_ms: u64,
    now_ms: u64,
    timeout_ms: u64,
) -> HeartbeatStatus {
    let elapsed = now_ms.saturating_sub(last_beat_ms);
    if elapsed < timeout_ms {
        HeartbeatStatus::Alive {
            remaining_ms: timeout_ms - elapsed,
        }
    } else {
        HeartbeatStatus::TimedOut {
            overdue_ms: elapsed - timeout_ms,
        }
    }
}

// ============================================================================
// #62 Indexed Search Attributes
// ============================================================================

/// Hard ceiling on the number of indexed search attributes per workflow run.
pub const MAX_SEARCH_ATTRIBUTES: usize = 32;
/// Maximum byte length of a search attribute key (`^[a-z][a-z0-9_.-]{0,63}$`).
pub const MAX_SEARCH_ATTR_KEY_BYTES: usize = 64;
/// Maximum byte length of a `SearchAttributeValue::String` value.
pub const MAX_SEARCH_ATTR_STRING_VALUE_BYTES: usize = 256;

/// Bounded typed value stored in [`SearchAttributes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchAttributeValue {
    String(String),
    Int(i64),
    Bool(bool),
}

/// Bounded map of validated workflow search attributes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchAttributes {
    attributes: BTreeMap<String, SearchAttributeValue>,
}

/// Exact-match predicate evaluated against [`SearchAttributes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilter {
    pub key: String,
    pub expected: SearchAttributeValue,
}

/// Typed validation error for [`SearchAttributes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchAttrError {
    TooManyAttributes { got: usize, max: usize },
    InvalidKey { key: String },
    ForbiddenSecretKey { key: String, pattern: String },
    ValueTooLarge { key: String, got: usize, max: usize },
    UnsupportedValueType { key: String },
}

impl fmt::Display for SearchAttrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyAttributes { got, max } => {
                write!(f, "search attribute count ({got}) exceeds limit ({max})")
            }
            Self::InvalidKey { key } => {
                write!(
                    f,
                    "search attribute key `{key}` does not match ^[a-z][a-z0-9_.-]{{0,63}}$"
                )
            }
            Self::ForbiddenSecretKey { key, pattern } => {
                write!(
                    f,
                    "search attribute key `{key}` contains forbidden secret pattern `{pattern}`"
                )
            }
            Self::ValueTooLarge { key, got, max } => {
                write!(
                    f,
                    "search attribute `{key}` string value ({got} B) exceeds limit ({max} B)"
                )
            }
            Self::UnsupportedValueType { key } => {
                write!(
                    f,
                    "search attribute `{key}` must be a scalar string, signed integer, or boolean"
                )
            }
        }
    }
}

impl std::error::Error for SearchAttrError {}

impl SearchAttributes {
    /// Construct an empty [`SearchAttributes`] collection.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            attributes: BTreeMap::new(),
        }
    }

    /// Insert or update a validated search attribute.
    ///
    /// # Errors
    /// Fails closed if `key` violates `^[a-z][a-z0-9_.-]{0,63}$`, matches a forbidden
    /// secret pattern (`token`/`secret`/`password`/`key`), exceeds the 32-attribute
    /// ceiling, or stores a string longer than 256 bytes.
    pub fn insert(
        &mut self,
        key: impl Into<String>,
        value: SearchAttributeValue,
    ) -> Result<(), SearchAttrError> {
        let key = key.into();
        validate_search_attr_entry(&key, &value)?;
        if !self.attributes.contains_key(&key) && self.attributes.len() >= MAX_SEARCH_ATTRIBUTES {
            return Err(SearchAttrError::TooManyAttributes {
                got: self.attributes.len() + 1,
                max: MAX_SEARCH_ATTRIBUTES,
            });
        }
        self.attributes.insert(key, value);
        Ok(())
    }

    /// Look up an attribute value by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&SearchAttributeValue> {
        self.attributes.get(key)
    }

    /// Number of stored search attributes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.attributes.len()
    }

    /// Whether no search attributes are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.attributes.is_empty()
    }

    /// Iterate over stored `(key, value)` pairs in deterministic sorted key order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &SearchAttributeValue)> {
        self.attributes.iter()
    }

    /// Validate all entries and count limits (e.g. after deserialization).
    ///
    /// # Errors
    /// Returns [`SearchAttrError`] on any count, key, secret-pattern, or value-size violation.
    pub fn validate(&self) -> Result<(), SearchAttrError> {
        if self.attributes.len() > MAX_SEARCH_ATTRIBUTES {
            return Err(SearchAttrError::TooManyAttributes {
                got: self.attributes.len(),
                max: MAX_SEARCH_ATTRIBUTES,
            });
        }
        for (key, value) in &self.attributes {
            validate_search_attr_entry(key, value)?;
        }
        Ok(())
    }

    /// Construct validated [`SearchAttributes`] from a raw JSON attribute map.
    ///
    /// # Errors
    /// Fails closed on any unsupported JSON type (null, float, array, object) or attribute bound violation.
    pub fn try_from_json_map(
        raw: &BTreeMap<String, serde_json::Value>,
    ) -> Result<Self, SearchAttrError> {
        let mut attrs = Self::new();
        for (key, value) in raw {
            let typed = match value {
                serde_json::Value::String(s) => SearchAttributeValue::String(s.clone()),
                serde_json::Value::Bool(b) => SearchAttributeValue::Bool(*b),
                serde_json::Value::Number(n) => {
                    let Some(i) = n.as_i64() else {
                        return Err(SearchAttrError::UnsupportedValueType { key: key.clone() });
                    };
                    SearchAttributeValue::Int(i)
                }
                serde_json::Value::Null
                | serde_json::Value::Array(_)
                | serde_json::Value::Object(_) => {
                    return Err(SearchAttrError::UnsupportedValueType { key: key.clone() });
                }
            };
            attrs.insert(key.clone(), typed)?;
        }
        attrs.validate()?;
        Ok(attrs)
    }
}

fn validate_search_attr_entry(
    key: &str,
    value: &SearchAttributeValue,
) -> Result<(), SearchAttrError> {
    if !is_valid_search_attr_key(key) {
        return Err(SearchAttrError::InvalidKey {
            key: key.to_owned(),
        });
    }
    if let Some(pattern) = find_forbidden_secret_pattern(key) {
        return Err(SearchAttrError::ForbiddenSecretKey {
            key: key.to_owned(),
            pattern: pattern.to_owned(),
        });
    }
    if let SearchAttributeValue::String(s) = value
        && s.len() > MAX_SEARCH_ATTR_STRING_VALUE_BYTES
    {
        return Err(SearchAttrError::ValueTooLarge {
            key: key.to_owned(),
            got: s.len(),
            max: MAX_SEARCH_ATTR_STRING_VALUE_BYTES,
        });
    }
    Ok(())
}

fn is_valid_search_attr_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SEARCH_ATTR_KEY_BYTES {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-'))
}

/// Evaluate whether `attrs` satisfies every predicate in `filters` (logical AND).
#[must_use]
pub fn matches_filters(attrs: &SearchAttributes, filters: &[SearchFilter]) -> bool {
    filters
        .iter()
        .all(|filter| attrs.get(&filter.key) == Some(&filter.expected))
}
