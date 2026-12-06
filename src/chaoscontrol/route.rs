//! Closed operation contract, argument decoding, and catalog authoring for the
//! `chaoscontrol.explore` deterministic exploration profile on the existing
//! `process` route.

pub use super::types::Blake3Hex;
pub use super::types::BoundedCampaignSeeds;
pub use super::types::BoundedMaxFrontier;
pub use super::types::BoundedMemoryMb;
pub use super::types::BoundedTimeoutSecs;
pub use super::types::BoundedVmCount;
pub use super::types::BoundedWorkersPerSeed;
pub use super::types::ExplorationMode;
pub use super::types::NormalizedAbsPath;
pub use super::types::PinnedBlake3Identity;
pub use super::types::ScenarioFamily;
pub use super::types::ValidatedExtraCmdline;
pub use super::types::ValidatedSeedSet;
pub use super::types::WorkloadName;

/// The sole operation type id of this profile.
pub const TYPE_ID: &str = "chaoscontrol.explore";
/// The existing process runtime class.
pub const RUNTIME_KIND: &str = "process";
/// The closed launch key for the `chaoscontrol-explore` executable.
pub const RUNTIME_KEY: &str = "chaoscontrol-explore-v1";
/// Admitted multi-seed exploration campaign method.
pub const CAMPAIGN_METHOD: &str = "campaign";
/// Admitted exploration campaign method.
pub const METHOD: &str = "run";
/// Admitted fresh-process seed-repeatability gate method.
pub const REPEATABILITY_GATE_METHOD: &str = "repeatability_gate";
/// The expected JSON summary schema emitted by `chaoscontrol-explore run --json`.
pub const SUMMARY_SCHEMA: &str = "chaoscontrol.run-summary.v1";
/// The expected JSON summary schema emitted by `chaoscontrol-explore campaign --json`.
pub const CAMPAIGN_SUMMARY_SCHEMA: &str = "chaoscontrol.campaign-summary.v1";
/// The expected JSON receipt schema emitted by `chaoscontrol-explore repeatability-gate --json`.
pub const REPEATABILITY_GATE_SCHEMA: &str = "chaoscontrol.explorer-repeatability-gate.v1";
/// The instance target key naming the absolute working directory.
pub const REPOSITORY_ROOT_TARGET: &str = crate::operation::runtime::REPOSITORY_ROOT_TARGET;

/// Process bounds for one deterministic exploration invocation.
pub const BOUNDS: crate::operation::Bounds = crate::operation::Bounds {
    timeout_seconds: BoundedTimeoutSecs::DEFAULT_TIMEOUT_SECS,
    input_bytes: 16_384,
    output_bytes: 262_144,
    artifact_bytes: 1_048_576,
};

const PREFLIGHT: [crate::operation::model::PreflightCheck; 4] = [
    crate::operation::model::PreflightCheck::RuntimeAvailable,
    crate::operation::model::PreflightCheck::ExecutableAvailable,
    crate::operation::model::PreflightCheck::RepositoryRootAdmitted,
    crate::operation::model::PreflightCheck::CredentialReferencesValid,
];

const MEMORY_LIMIT_BYTES: u64 = 4_294_967_296;
const STORAGE_LIMIT_BYTES: u64 = 1_073_741_824;
const CPU_LIMIT_MILLISECONDS: u64 = 600_000;
const WALL_LIMIT_MILLISECONDS: u64 = 600_000;

const PATH_FIELD_MAX_BYTES: usize = 2_048;
const CMDLINE_FIELD_MAX_BYTES: usize = 1_040;
const IDENTITY_FIELD_MAX_BYTES: usize = 80;
const SHORT_STRING_FIELD_MAX_BYTES: usize = 64;
const WORKLOAD_FIELD_MAX_BYTES: usize = 256;
const MODE_FIELD_MAX_BYTES: usize = 32;
const INTEGER_FIELD_MAX_BYTES: usize = 24;
const BOOLEAN_FIELD_MAX_BYTES: usize = 8;
const NON_CLAIMS_FIELD_MAX_BYTES: usize = 8_192;
const SEEDS_FIELD_MAX_BYTES: usize = 24_576;
const REPEATABILITY_CONFIG_FIELD_MAX_BYTES: usize = 8_192;
const REPEATABILITY_RUN_FACTS_FIELD_MAX_BYTES: usize = 4_096;
const REPEATABILITY_VERDICT_FIELD_MAX_BYTES: usize = 512;

pub const MAX_PATH_BYTES: usize = 1_024;
pub const MAX_EXTRA_CMDLINE_BYTES: usize = 512;
pub const MAX_WORKLOAD_BYTES: usize = 128;
pub const MAX_SEEDS_CSV_BYTES: usize = 24_576;
pub const MIN_BOOTSTRAP_BUDGET: u64 = 100;
pub const MAX_BOOTSTRAP_BUDGET: u64 = 1_000_000;
pub const MIN_BRANCHES: u64 = 1;
pub const MAX_BRANCHES: u64 = 64;
pub const MIN_CAMPAIGN_SEEDS: u64 = 1;
pub const MAX_CAMPAIGN_SEEDS: u64 = 1_024;
pub const MIN_ASSERTION_EXERCISE: u64 = 0;
pub const MAX_ASSERTION_EXERCISE: u64 = 1_000;
pub const MIN_MAX_FRONTIER: u64 = 1;
pub const MAX_MAX_FRONTIER: u64 = 512;
pub const MIN_MEMORY_MB: u64 = 64;
pub const MAX_MEMORY_MB: u64 = 1_024;
pub const MIN_QUANTUM: u64 = 1;
pub const MAX_QUANTUM: u64 = 100_000;
pub const MIN_ROUNDS: u64 = 1;
pub const MAX_ROUNDS: u64 = 10_000;
pub const MIN_TICKS: u64 = 1;
pub const MAX_TICKS: u64 = 1_000_000;
pub const MIN_TIMEOUT_SECS: u64 = BoundedTimeoutSecs::MIN_TIMEOUT_SECS;
pub const MAX_TIMEOUT_SECS: u64 = BoundedTimeoutSecs::MAX_TIMEOUT_SECS;
pub const DEFAULT_TIMEOUT_SECS: u64 = BoundedTimeoutSecs::DEFAULT_TIMEOUT_SECS;
pub const MIN_VMS: u64 = 1;
pub const MAX_VMS: u64 = 8;
pub const MIN_WORKERS_PER_SEED: u64 = BoundedWorkersPerSeed::MIN_WORKERS_PER_SEED;
pub const MAX_WORKERS_PER_SEED: u64 = BoundedWorkersPerSeed::MAX_WORKERS_PER_SEED;

const ALLOWED_ARGUMENT_KEYS: &[&str] = &[
    "bootstrap_budget",
    "branches",
    "disk_image",
    "disk_image_blake3",
    "extra_cmdline",
    "initrd",
    "initrd_blake3",
    "kernel",
    "kernel_blake3",
    "max_frontier",
    "memory_mb",
    "min_assertion_exercise",
    "mode",
    "output_dir",
    "quantum",
    "random_faults",
    "rounds",
    "scenario",
    "scenario_phase_ticks",
    "scenario_turns",
    "seed",
    "ticks",
    "timeout_secs",
    "vms",
];

const ALLOWED_CAMPAIGN_ARGUMENT_KEYS: &[&str] = &[
    "auto_minimize",
    "bootstrap_budget",
    "branches",
    "campaign_seeds",
    "disk_image",
    "disk_image_blake3",
    "extra_cmdline",
    "initrd",
    "initrd_blake3",
    "kernel",
    "kernel_blake3",
    "max_frontier",
    "memory_mb",
    "min_assertion_exercise",
    "mode",
    "output_dir",
    "quantum",
    "random_faults",
    "rounds",
    "scenario",
    "scenario_phase_ticks",
    "scenario_turns",
    "seed",
    "seeds",
    "ticks",
    "timeout_secs",
    "vms",
    "workers_per_seed",
];

const ALLOWED_REPEATABILITY_ARGUMENT_KEYS: &[&str] = &[
    "bootstrap_budget",
    "branches",
    "disk_image",
    "disk_image_blake3",
    "extra_cmdline",
    "initrd",
    "initrd_blake3",
    "kernel",
    "kernel_blake3",
    "max_frontier",
    "memory_mb",
    "mode",
    "output_root",
    "quantum",
    "random_faults",
    "rounds",
    "scenario",
    "scenario_phase_ticks",
    "scenario_turns",
    "seed",
    "ticks",
    "timeout_secs",
    "vms",
    "workload",
];

/// Closed set of admitted methods on `chaoscontrol.explore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChaoscontrolMethod {
    Campaign,
    RepeatabilityGate,
    Run,
}

impl ChaoscontrolMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            CAMPAIGN_METHOD => Some(Self::Campaign),
            REPEATABILITY_GATE_METHOD => Some(Self::RepeatabilityGate),
            METHOD => Some(Self::Run),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Campaign => CAMPAIGN_METHOD,
            Self::RepeatabilityGate => REPEATABILITY_GATE_METHOD,
            Self::Run => METHOD,
        }
    }
}

/// Exhaustive seed selection for `chaoscontrol.explore:campaign`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CampaignSeedSpec {
    /// Contiguous sequence `seed .. seed + campaign_seeds` (overflow-checked).
    Range {
        seed: u64,
        campaign_seeds: BoundedCampaignSeeds,
    },
    /// Explicit validated non-empty unique seed set (`--seeds`).
    Explicit(ValidatedSeedSet),
}

impl CampaignSeedSpec {
    /// Construct an overflow-checked contiguous campaign seed range.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `seed + campaign_seeds - 1`
    /// overflows `u64`.
    pub fn range(seed: u64, campaign_seeds: BoundedCampaignSeeds) -> Result<Self, super::Error> {
        let span = campaign_seeds.get().saturating_sub(1);
        if seed.checked_add(span).is_none() {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self::Range { seed, campaign_seeds })
    }

    /// Return the expected number of seeds executed by this campaign (`1..=1024`).
    #[must_use]
    pub fn expected_seed_count(&self) -> u64 {
        match self {
            Self::Range { campaign_seeds, .. } => campaign_seeds.get(),
            Self::Explicit(seeds) => u64::try_from(seeds.len()).unwrap_or(0),
        }
    }

    /// Expand the exact expected seed sequence for receipt verification.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if a manually constructed range
    /// would overflow `u64` or `usize`.
    pub fn expected_seeds(&self) -> Result<Vec<u64>, super::Error> {
        match self {
            Self::Range { seed, campaign_seeds } => {
                let count = usize::try_from(campaign_seeds.get()).map_err(|_| super::Error::InvalidArguments)?;
                let mut out = Vec::with_capacity(count);
                for offset in 0..campaign_seeds.get() {
                    let value = seed.checked_add(offset).ok_or(super::Error::InvalidArguments)?;
                    out.push(value);
                }
                Ok(out)
            }
            Self::Explicit(seeds) => Ok(seeds.as_slice().to_vec()),
        }
    }
}

/// Validated invocation request decoded from an admitted `InvocationPlan` for `run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExploreRequest {
    pub repository_root: NormalizedAbsPath,
    pub kernel: NormalizedAbsPath,
    pub kernel_blake3: Option<PinnedBlake3Identity>,
    pub initrd: NormalizedAbsPath,
    pub initrd_blake3: Option<PinnedBlake3Identity>,
    pub disk_image: Option<NormalizedAbsPath>,
    pub disk_image_blake3: Option<PinnedBlake3Identity>,
    pub output_dir: NormalizedAbsPath,
    pub seed: u64,
    pub vms: BoundedVmCount,
    pub rounds: u64,
    pub branches: u64,
    pub ticks: u64,
    pub quantum: u64,
    pub mode: ExplorationMode,
    pub scenario: Option<ScenarioFamily>,
    pub scenario_phase_ticks: Option<u64>,
    pub scenario_turns: Option<usize>,
    pub min_assertion_exercise: u64,
    pub random_faults: bool,
    pub bootstrap_budget: Option<u64>,
    pub max_frontier: Option<BoundedMaxFrontier>,
    pub memory_mb: Option<BoundedMemoryMb>,
    pub extra_cmdline: Option<ValidatedExtraCmdline>,
    pub timeout_secs: Option<BoundedTimeoutSecs>,
}

/// Validated invocation request decoded from an admitted `InvocationPlan` for `campaign`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignRequest {
    pub repository_root: NormalizedAbsPath,
    pub kernel: NormalizedAbsPath,
    pub kernel_blake3: Option<PinnedBlake3Identity>,
    pub initrd: NormalizedAbsPath,
    pub initrd_blake3: Option<PinnedBlake3Identity>,
    pub disk_image: Option<NormalizedAbsPath>,
    pub disk_image_blake3: Option<PinnedBlake3Identity>,
    pub output_dir: NormalizedAbsPath,
    pub seed_spec: CampaignSeedSpec,
    pub vms: BoundedVmCount,
    pub rounds: u64,
    pub branches: u64,
    pub ticks: u64,
    pub quantum: u64,
    pub mode: ExplorationMode,
    pub scenario: Option<ScenarioFamily>,
    pub scenario_phase_ticks: Option<u64>,
    pub scenario_turns: Option<usize>,
    pub min_assertion_exercise: u64,
    pub random_faults: bool,
    pub auto_minimize: bool,
    pub bootstrap_budget: Option<u64>,
    pub max_frontier: Option<BoundedMaxFrontier>,
    pub memory_mb: Option<BoundedMemoryMb>,
    pub extra_cmdline: Option<ValidatedExtraCmdline>,
    pub timeout_secs: Option<BoundedTimeoutSecs>,
    pub workers_per_seed: Option<BoundedWorkersPerSeed>,
}

/// Validated invocation request decoded from an admitted `InvocationPlan` for `repeatability_gate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatabilityGateRequest {
    pub repository_root: NormalizedAbsPath,
    pub kernel: NormalizedAbsPath,
    pub kernel_blake3: Option<PinnedBlake3Identity>,
    pub initrd: NormalizedAbsPath,
    pub initrd_blake3: Option<PinnedBlake3Identity>,
    pub disk_image: Option<NormalizedAbsPath>,
    pub disk_image_blake3: Option<PinnedBlake3Identity>,
    pub workload: WorkloadName,
    pub output_root: NormalizedAbsPath,
    pub seed: u64,
    pub vms: BoundedVmCount,
    pub rounds: u64,
    pub branches: u64,
    pub ticks: u64,
    pub quantum: u64,
    pub mode: ExplorationMode,
    pub scenario: Option<ScenarioFamily>,
    pub scenario_phase_ticks: Option<u64>,
    pub scenario_turns: Option<usize>,
    pub bootstrap_budget: u64,
    pub random_faults: bool,
    pub max_frontier: Option<BoundedMaxFrontier>,
    pub memory_mb: Option<BoundedMemoryMb>,
    pub extra_cmdline: Option<ValidatedExtraCmdline>,
    pub timeout_secs: Option<BoundedTimeoutSecs>,
}

/// Exhaustive decoded request for an admitted `chaoscontrol.explore` invocation plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedRequest {
    Campaign(CampaignRequest),
    RepeatabilityGate(RepeatabilityGateRequest),
    Run(ExploreRequest),
}

pub fn is_runtime(runtime: &crate::operation::model::RuntimeRequirement) -> bool {
    runtime.kind == RUNTIME_KIND && runtime.key == RUNTIME_KEY
}

pub fn uses_runtime(plan: &crate::operation::InvocationPlan) -> bool {
    plan.runtime.kind == RUNTIME_KIND && plan.runtime.key == RUNTIME_KEY
}

/// Return the validated, lexically normalized isolated output directory key
/// (`output_dir` for `campaign` and `run`, `output_root` for `repeatability_gate`)
/// so ready-frontier scheduling can safely run disjoint invocations in parallel
/// and serialize colliding targets fail-closed.
pub fn isolated_output_dir(plan: &crate::operation::InvocationPlan) -> Option<NormalizedAbsPath> {
    if !uses_runtime(plan) {
        return None;
    }
    let key = match ChaoscontrolMethod::parse(&plan.method)? {
        ChaoscontrolMethod::Campaign | ChaoscontrolMethod::Run => "output_dir",
        ChaoscontrolMethod::RepeatabilityGate => "output_root",
    };
    let raw = plan.arguments.get(key).and_then(serde_json::Value::as_str)?;
    NormalizedAbsPath::parse(raw).ok()
}

/// Execution requirements for the local guarded KVM exploration process tree.
pub fn requirements() -> crate::operation::ExecutionRequirements {
    crate::operation::backend::ExecutionRequirements {
        format: crate::operation::backend::ExecutionFormat::NativeBinary,
        filesystem: crate::operation::backend::FilesystemSemantics::WritableWorkspace,
        network: crate::operation::backend::NetworkPosture::NetworkDenied,
        process: crate::operation::backend::ProcessModel::ProcessTree,
        terminal: crate::operation::backend::TerminalNeed::NoTerminal,
        peripheral: crate::operation::backend::PeripheralNeed::NoPeripheral,
        persistence: crate::operation::backend::PersistenceNeed::DurableWorkspace,
        isolation: crate::operation::backend::IsolationClaim::GuardedProcessIsolation,
        resources: crate::operation::backend::ResourceRequirements {
            memory_bytes: MEMORY_LIMIT_BYTES,
            storage_bytes: STORAGE_LIMIT_BYTES,
            cpu_milliseconds: CPU_LIMIT_MILLISECONDS,
            wall_milliseconds: WALL_LIMIT_MILLISECONDS,
        },
    }
}

fn field(
    name: &str,
    value_type: crate::operation::model::ValueType,
    max_bytes: usize,
) -> crate::operation::model::FieldContract {
    crate::operation::model::FieldContract {
        name: name.to_string(),
        value_type,
        required: true,
        max_bytes,
    }
}

fn optional(field_contract: crate::operation::model::FieldContract) -> crate::operation::model::FieldContract {
    crate::operation::model::FieldContract {
        required: false,
        ..field_contract
    }
}

/// Closed argument contract for `chaoscontrol.explore:run` in canonical field order.
pub fn arguments_contract() -> crate::operation::model::RecordContract {
    let string = crate::operation::model::ValueType::String;
    let integer = crate::operation::model::ValueType::Integer;
    let boolean = crate::operation::model::ValueType::Boolean;
    const { assert!(PATH_FIELD_MAX_BYTES > MAX_PATH_BYTES) };
    const { assert!(CMDLINE_FIELD_MAX_BYTES > MAX_EXTRA_CMDLINE_BYTES) };
    crate::operation::model::RecordContract {
        fields: vec![
            optional(field("bootstrap_budget", integer, INTEGER_FIELD_MAX_BYTES)),
            field("branches", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("disk_image", string, PATH_FIELD_MAX_BYTES)),
            optional(field("disk_image_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            optional(field("extra_cmdline", string, CMDLINE_FIELD_MAX_BYTES)),
            field("initrd", string, PATH_FIELD_MAX_BYTES),
            optional(field("initrd_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            field("kernel", string, PATH_FIELD_MAX_BYTES),
            optional(field("kernel_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            optional(field("max_frontier", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("memory_mb", integer, INTEGER_FIELD_MAX_BYTES)),
            field("min_assertion_exercise", integer, INTEGER_FIELD_MAX_BYTES),
            field("mode", string, MODE_FIELD_MAX_BYTES),
            field("output_dir", string, PATH_FIELD_MAX_BYTES),
            field("quantum", integer, INTEGER_FIELD_MAX_BYTES),
            field("random_faults", boolean, BOOLEAN_FIELD_MAX_BYTES),
            field("rounds", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("scenario", string, SHORT_STRING_FIELD_MAX_BYTES)),
            optional(field("scenario_phase_ticks", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("scenario_turns", integer, INTEGER_FIELD_MAX_BYTES)),
            field("seed", integer, INTEGER_FIELD_MAX_BYTES),
            field("ticks", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("timeout_secs", integer, INTEGER_FIELD_MAX_BYTES)),
            field("vms", integer, INTEGER_FIELD_MAX_BYTES),
        ],
        deny_unknown_fields: true,
    }
}

/// Closed argument contract for `chaoscontrol.explore:campaign` in canonical field order.
pub fn campaign_arguments_contract() -> crate::operation::model::RecordContract {
    let string = crate::operation::model::ValueType::String;
    let integer = crate::operation::model::ValueType::Integer;
    let boolean = crate::operation::model::ValueType::Boolean;
    let array = crate::operation::model::ValueType::Array;
    const { assert!(PATH_FIELD_MAX_BYTES > MAX_PATH_BYTES) };
    const { assert!(CMDLINE_FIELD_MAX_BYTES > MAX_EXTRA_CMDLINE_BYTES) };
    crate::operation::model::RecordContract {
        fields: vec![
            optional(field("auto_minimize", boolean, BOOLEAN_FIELD_MAX_BYTES)),
            optional(field("bootstrap_budget", integer, INTEGER_FIELD_MAX_BYTES)),
            field("branches", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("campaign_seeds", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("disk_image", string, PATH_FIELD_MAX_BYTES)),
            optional(field("disk_image_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            optional(field("extra_cmdline", string, CMDLINE_FIELD_MAX_BYTES)),
            field("initrd", string, PATH_FIELD_MAX_BYTES),
            optional(field("initrd_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            field("kernel", string, PATH_FIELD_MAX_BYTES),
            optional(field("kernel_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            optional(field("max_frontier", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("memory_mb", integer, INTEGER_FIELD_MAX_BYTES)),
            field("min_assertion_exercise", integer, INTEGER_FIELD_MAX_BYTES),
            field("mode", string, MODE_FIELD_MAX_BYTES),
            field("output_dir", string, PATH_FIELD_MAX_BYTES),
            field("quantum", integer, INTEGER_FIELD_MAX_BYTES),
            field("random_faults", boolean, BOOLEAN_FIELD_MAX_BYTES),
            field("rounds", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("scenario", string, SHORT_STRING_FIELD_MAX_BYTES)),
            optional(field("scenario_phase_ticks", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("scenario_turns", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("seed", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("seeds", array, SEEDS_FIELD_MAX_BYTES)),
            field("ticks", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("timeout_secs", integer, INTEGER_FIELD_MAX_BYTES)),
            field("vms", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("workers_per_seed", integer, INTEGER_FIELD_MAX_BYTES)),
        ],
        deny_unknown_fields: true,
    }
}

/// Output contract for `chaoscontrol.campaign-summary.v1` in canonical field order.
pub fn campaign_output_contract() -> crate::operation::model::RecordContract {
    let string = crate::operation::model::ValueType::String;
    let integer = crate::operation::model::ValueType::Integer;
    let boolean = crate::operation::model::ValueType::Boolean;
    let array = crate::operation::model::ValueType::Array;
    crate::operation::model::RecordContract {
        fields: vec![
            field("assertion_floor_failures", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_failed", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_passed", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_total", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_unexercised", integer, INTEGER_FIELD_MAX_BYTES),
            field("bugs_found", integer, INTEGER_FIELD_MAX_BYTES),
            field("collision_safe_assertion_evidence", boolean, BOOLEAN_FIELD_MAX_BYTES),
            optional(field("disk_image_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            field("distinct_failing_assertions", integer, INTEGER_FIELD_MAX_BYTES),
            field("exit_code", integer, INTEGER_FIELD_MAX_BYTES),
            field("exploration_mode", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("frontier_policy", string, SHORT_STRING_FIELD_MAX_BYTES),
            optional(field("initrd_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            field("kernel_blake3", string, IDENTITY_FIELD_MAX_BYTES),
            field("liveness_gaps_count", integer, INTEGER_FIELD_MAX_BYTES),
            field("min_assertion_exercise", integer, INTEGER_FIELD_MAX_BYTES),
            field("non_claims", array, NON_CLAIMS_FIELD_MAX_BYTES),
            field("num_vms", integer, INTEGER_FIELD_MAX_BYTES),
            field("outcome", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("random_faults", boolean, BOOLEAN_FIELD_MAX_BYTES),
            optional(field("scenario", string, SHORT_STRING_FIELD_MAX_BYTES)),
            field("schema", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("seeds", array, SEEDS_FIELD_MAX_BYTES),
            field("seeds_completed", integer, INTEGER_FIELD_MAX_BYTES),
            field("total_branches", integer, INTEGER_FIELD_MAX_BYTES),
            field("total_edges", integer, INTEGER_FIELD_MAX_BYTES),
            field("total_rounds", integer, INTEGER_FIELD_MAX_BYTES),
        ],
        deny_unknown_fields: false,
    }
}

/// Output contract for `chaoscontrol.run-summary.v1` in canonical field order.
pub fn output_contract() -> crate::operation::model::RecordContract {
    let string = crate::operation::model::ValueType::String;
    let integer = crate::operation::model::ValueType::Integer;
    let boolean = crate::operation::model::ValueType::Boolean;
    let array = crate::operation::model::ValueType::Array;
    crate::operation::model::RecordContract {
        fields: vec![
            field("assertion_catalog_status", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("assertion_floor_failures", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_failed", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_passed", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_total", integer, INTEGER_FIELD_MAX_BYTES),
            field("assertions_unexercised", integer, INTEGER_FIELD_MAX_BYTES),
            field("bugs_found", integer, INTEGER_FIELD_MAX_BYTES),
            field("collision_safe_assertion_evidence", boolean, BOOLEAN_FIELD_MAX_BYTES),
            field("distinct_failing_assertions", integer, INTEGER_FIELD_MAX_BYTES),
            field("exit_code", integer, INTEGER_FIELD_MAX_BYTES),
            field("exploration_mode", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("frontier_policy", string, SHORT_STRING_FIELD_MAX_BYTES),
            optional(field("initrd_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            field("kernel_blake3", string, IDENTITY_FIELD_MAX_BYTES),
            field("liveness_gaps_count", integer, INTEGER_FIELD_MAX_BYTES),
            field("min_assertion_exercise", integer, INTEGER_FIELD_MAX_BYTES),
            field("non_claims", array, NON_CLAIMS_FIELD_MAX_BYTES),
            field("num_vms", integer, INTEGER_FIELD_MAX_BYTES),
            field("outcome", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("random_faults", boolean, BOOLEAN_FIELD_MAX_BYTES),
            field("rounds_completed", integer, INTEGER_FIELD_MAX_BYTES),
            field("schema", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("seed", integer, INTEGER_FIELD_MAX_BYTES),
            field("total_branches", integer, INTEGER_FIELD_MAX_BYTES),
            field("total_edges", integer, INTEGER_FIELD_MAX_BYTES),
        ],
        deny_unknown_fields: false,
    }
}

/// Closed argument contract for `chaoscontrol.explore:repeatability_gate` in canonical field order.
pub fn repeatability_arguments_contract() -> crate::operation::model::RecordContract {
    let string = crate::operation::model::ValueType::String;
    let integer = crate::operation::model::ValueType::Integer;
    let boolean = crate::operation::model::ValueType::Boolean;
    const { assert!(PATH_FIELD_MAX_BYTES > MAX_PATH_BYTES) };
    const { assert!(CMDLINE_FIELD_MAX_BYTES > MAX_EXTRA_CMDLINE_BYTES) };
    const { assert!(WORKLOAD_FIELD_MAX_BYTES > MAX_WORKLOAD_BYTES) };
    crate::operation::model::RecordContract {
        fields: vec![
            field("bootstrap_budget", integer, INTEGER_FIELD_MAX_BYTES),
            field("branches", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("disk_image", string, PATH_FIELD_MAX_BYTES)),
            optional(field("disk_image_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            optional(field("extra_cmdline", string, CMDLINE_FIELD_MAX_BYTES)),
            field("initrd", string, PATH_FIELD_MAX_BYTES),
            optional(field("initrd_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            field("kernel", string, PATH_FIELD_MAX_BYTES),
            optional(field("kernel_blake3", string, IDENTITY_FIELD_MAX_BYTES)),
            optional(field("max_frontier", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("memory_mb", integer, INTEGER_FIELD_MAX_BYTES)),
            field("mode", string, MODE_FIELD_MAX_BYTES),
            field("output_root", string, PATH_FIELD_MAX_BYTES),
            field("quantum", integer, INTEGER_FIELD_MAX_BYTES),
            field("random_faults", boolean, BOOLEAN_FIELD_MAX_BYTES),
            field("rounds", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("scenario", string, SHORT_STRING_FIELD_MAX_BYTES)),
            optional(field("scenario_phase_ticks", integer, INTEGER_FIELD_MAX_BYTES)),
            optional(field("scenario_turns", integer, INTEGER_FIELD_MAX_BYTES)),
            field("seed", integer, INTEGER_FIELD_MAX_BYTES),
            field("ticks", integer, INTEGER_FIELD_MAX_BYTES),
            optional(field("timeout_secs", integer, INTEGER_FIELD_MAX_BYTES)),
            field("vms", integer, INTEGER_FIELD_MAX_BYTES),
            field("workload", string, WORKLOAD_FIELD_MAX_BYTES),
        ],
        deny_unknown_fields: true,
    }
}

/// Output contract for `chaoscontrol.explorer-repeatability-gate.v1` in canonical field order.
pub fn repeatability_output_contract() -> crate::operation::model::RecordContract {
    let string = crate::operation::model::ValueType::String;
    let object = crate::operation::model::ValueType::Object;
    let array = crate::operation::model::ValueType::Array;
    crate::operation::model::RecordContract {
        fields: vec![
            field("config", object, REPEATABILITY_CONFIG_FIELD_MAX_BYTES),
            field("first", object, REPEATABILITY_RUN_FACTS_FIELD_MAX_BYTES),
            field("non_claims", array, NON_CLAIMS_FIELD_MAX_BYTES),
            field("schema", string, SHORT_STRING_FIELD_MAX_BYTES),
            field("second", object, REPEATABILITY_RUN_FACTS_FIELD_MAX_BYTES),
            field("verdict", object, REPEATABILITY_VERDICT_FIELD_MAX_BYTES),
        ],
        deny_unknown_fields: false,
    }
}

fn campaign_method() -> crate::operation::model::Method {
    crate::operation::model::Method {
        name: CAMPAIGN_METHOD.to_string(),
        description: "Run one bounded deterministic multi-seed ChaosControl exploration campaign".to_string(),
        arguments: campaign_arguments_contract(),
        output: campaign_output_contract(),
        preflight: PREFLIGHT.to_vec(),
        capabilities: vec![crate::operation::model::CapabilityClass::ProcessRead],
        side_effect: crate::operation::model::SideEffectClass::ReadOnly,
    }
}

fn repeatability_gate_method() -> crate::operation::model::Method {
    crate::operation::model::Method {
        name: REPEATABILITY_GATE_METHOD.to_string(),
        description: "Run two fresh-process ChaosControl explorations and verify matching branch digests".to_string(),
        arguments: repeatability_arguments_contract(),
        output: repeatability_output_contract(),
        preflight: PREFLIGHT.to_vec(),
        capabilities: vec![crate::operation::model::CapabilityClass::ProcessRead],
        side_effect: crate::operation::model::SideEffectClass::ReadOnly,
    }
}

fn method() -> crate::operation::model::Method {
    crate::operation::model::Method {
        name: METHOD.to_string(),
        description: "Run one bounded deterministic ChaosControl exploration campaign".to_string(),
        arguments: arguments_contract(),
        output: output_contract(),
        preflight: PREFLIGHT.to_vec(),
        capabilities: vec![crate::operation::model::CapabilityClass::ProcessRead],
        side_effect: crate::operation::model::SideEffectClass::ReadOnly,
    }
}

fn method_policy_is_supported(candidate: &crate::operation::model::Method) -> bool {
    candidate.preflight == PREFLIGHT
        && candidate.capabilities == [crate::operation::model::CapabilityClass::ProcessRead]
        && candidate.side_effect == crate::operation::model::SideEffectClass::ReadOnly
}

fn campaign_method_is_supported(candidate: &crate::operation::model::Method) -> bool {
    candidate.name == CAMPAIGN_METHOD
        && candidate.arguments == campaign_arguments_contract()
        && candidate.output == campaign_output_contract()
        && method_policy_is_supported(candidate)
}

fn repeatability_method_is_supported(candidate: &crate::operation::model::Method) -> bool {
    candidate.name == REPEATABILITY_GATE_METHOD
        && candidate.arguments == repeatability_arguments_contract()
        && candidate.output == repeatability_output_contract()
        && method_policy_is_supported(candidate)
}

fn run_method_is_supported(candidate: &crate::operation::model::Method) -> bool {
    candidate.name == METHOD
        && candidate.arguments == arguments_contract()
        && candidate.output == output_contract()
        && method_policy_is_supported(candidate)
}

/// True only for an operation type matching the exact `chaoscontrol.explore` profile.
pub fn type_is_supported(definition: &crate::operation::OperationType) -> bool {
    let is_methods_exact = match definition.methods.as_slice() {
        [first, second, third] => {
            campaign_method_is_supported(first)
                && repeatability_method_is_supported(second)
                && run_method_is_supported(third)
        }
        _ => false,
    };
    let is_contract_exact = is_methods_exact
        && definition.capabilities == [crate::operation::model::CapabilityClass::ProcessRead]
        && definition.credential_bindings.is_empty();
    let is_route_exact = definition.id == TYPE_ID
        && is_runtime(&definition.runtime)
        && definition.execution_requirements == requirements();
    is_contract_exact && is_route_exact && definition.bounds == BOUNDS
}

/// Catalog admission diagnostic for a `chaoscontrol-explore-v1` type that diverges
/// from the closed profile.
pub fn type_diagnostic(
    definition: &crate::operation::OperationType,
    path: &str,
) -> Option<crate::operation::Diagnostic> {
    (!type_is_supported(definition)).then(|| crate::operation::Diagnostic {
        code: crate::operation::DiagnosticCode::RuntimeUnavailable,
        path: format!("{path}.runtime"),
        message: "chaoscontrol exploration operation differs from the exact pinned profile".to_string(),
    })
}

/// True only for a target containing one safe absolute `repository_root`.
pub fn target_is_supported(target: &std::collections::BTreeMap<String, serde_json::Value>) -> bool {
    target.len() == 1
        && target
            .get(REPOSITORY_ROOT_TARGET)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| NormalizedAbsPath::parse(value).is_ok())
}

/// Author the single-type `chaoscontrol.explore` catalog for a pinned executable.
pub fn catalog(executable: &std::path::Path) -> Result<crate::operation::Catalog, super::Error> {
    // Methods MUST remain in canonical alphabetical order (`campaign` < `repeatability_gate` < `run`).
    let mut definition = crate::operation::OperationType {
        id: TYPE_ID.to_string(),
        schema_version: crate::operation::model::TYPE_SCHEMA_VERSION,
        revision: String::new(),
        description: "Deterministic simulation exploration through the pinned ChaosControl runner".to_string(),
        tags: vec!["chaoscontrol".to_string(), "deterministic-simulation".to_string()],
        methods: vec![campaign_method(), repeatability_gate_method(), method()],
        runtime: crate::operation::model::RuntimeRequirement {
            kind: RUNTIME_KIND.to_string(),
            key: RUNTIME_KEY.to_string(),
            executor_identity: crate::operation::identity::executor_file(executable)
                .map_err(|_| super::Error::ArtifactUnavailable)?,
        },
        execution_requirements: requirements(),
        capabilities: vec![crate::operation::model::CapabilityClass::ProcessRead],
        credential_bindings: vec![],
        bounds: BOUNDS,
        required_non_claims: crate::operation::model::REQUIRED_NON_CLAIMS
            .iter()
            .map(|claim| (*claim).to_string())
            .collect(),
    };
    definition.revision =
        crate::operation::identity::type_revision(&definition).map_err(|_| super::Error::CatalogAuthoring)?;
    debug_assert!(type_is_supported(&definition));
    Ok(crate::operation::Catalog {
        schema: crate::operation::model::CATALOG_SCHEMA.to_string(),
        types: vec![definition],
    })
}

/// Author a data-only instance targeting one absolute `repository_root`.
pub fn instance(
    catalog: &crate::operation::Catalog,
    repository_root: &std::path::Path,
) -> Result<crate::operation::InstanceFile, super::Error> {
    let definition = catalog.types.first().ok_or(super::Error::CatalogAuthoring)?;
    let root = repository_root
        .to_str()
        .and_then(|value| NormalizedAbsPath::parse(value).ok())
        .ok_or(super::Error::ArtifactUnavailable)?;
    Ok(crate::operation::InstanceFile {
        schema: crate::operation::model::INSTANCE_SCHEMA.to_string(),
        instances: vec![crate::operation::OperationInstance {
            id: "chaoscontrol-explore".to_string(),
            display_alias: "Deterministic ChaosControl exploration target".to_string(),
            type_id: TYPE_ID.to_string(),
            type_revision: definition.revision.clone(),
            target: std::collections::BTreeMap::from([(
                REPOSITORY_ROOT_TARGET.to_string(),
                serde_json::json!(root.as_str()),
            )]),
            tags: std::collections::BTreeMap::new(),
            method_defaults: std::collections::BTreeMap::new(),
            credentials: std::collections::BTreeMap::new(),
        }],
    })
}

/// Exhaustively decode and validate any admitted `chaoscontrol.explore` invocation plan.
pub fn decode_plan(plan: &crate::operation::InvocationPlan) -> Result<DecodedRequest, super::Error> {
    match ChaoscontrolMethod::parse(&plan.method) {
        Some(ChaoscontrolMethod::Campaign) => decode_campaign_arguments(plan).map(DecodedRequest::Campaign),
        Some(ChaoscontrolMethod::RepeatabilityGate) => {
            decode_repeatability_arguments(plan).map(DecodedRequest::RepeatabilityGate)
        }
        Some(ChaoscontrolMethod::Run) => decode_arguments(plan).map(DecodedRequest::Run),
        None => Err(super::Error::InvalidArguments),
    }
}

/// Decode and validate all typed arguments from an admitted `run` invocation plan.
pub fn decode_arguments(plan: &crate::operation::InvocationPlan) -> Result<ExploreRequest, super::Error> {
    let repository_root = decode_plan_header(plan, METHOD, ALLOWED_ARGUMENT_KEYS)?;
    let mode = required_mode(&plan.arguments)?;
    let seed = required_u64(&plan.arguments, "seed")?;
    let random_faults = required_bool(&plan.arguments, "random_faults")?;
    let (disk_image, disk_image_blake3) = decode_optional_pinned_disk_image(&plan.arguments)?;
    let scenario_args = decode_optional_scenario(&plan.arguments)?;
    Ok(ExploreRequest {
        repository_root,
        kernel: required_normalized_path(&plan.arguments, "kernel")?,
        kernel_blake3: optional_blake3_identity(&plan.arguments, "kernel_blake3")?,
        initrd: required_normalized_path(&plan.arguments, "initrd")?,
        initrd_blake3: optional_blake3_identity(&plan.arguments, "initrd_blake3")?,
        disk_image,
        disk_image_blake3,
        output_dir: required_normalized_path(&plan.arguments, "output_dir")?,
        seed,
        vms: required_vms(&plan.arguments)?,
        rounds: required_bounded_u64(&plan.arguments, "rounds", MIN_ROUNDS..=MAX_ROUNDS)?,
        branches: required_bounded_u64(&plan.arguments, "branches", MIN_BRANCHES..=MAX_BRANCHES)?,
        ticks: required_bounded_u64(&plan.arguments, "ticks", MIN_TICKS..=MAX_TICKS)?,
        quantum: required_bounded_u64(&plan.arguments, "quantum", MIN_QUANTUM..=MAX_QUANTUM)?,
        mode,
        scenario: scenario_args.scenario,
        scenario_phase_ticks: scenario_args.phase_ticks,
        scenario_turns: scenario_args.turns,
        min_assertion_exercise: required_bounded_u64(
            &plan.arguments,
            "min_assertion_exercise",
            MIN_ASSERTION_EXERCISE..=MAX_ASSERTION_EXERCISE,
        )?,
        random_faults,
        bootstrap_budget: optional_bounded_u64(
            &plan.arguments,
            "bootstrap_budget",
            MIN_BOOTSTRAP_BUDGET..=MAX_BOOTSTRAP_BUDGET,
        )?,
        max_frontier: optional_max_frontier(&plan.arguments)?,
        memory_mb: optional_memory_mb(&plan.arguments)?,
        extra_cmdline: optional_extra_cmdline(&plan.arguments)?,
        timeout_secs: optional_timeout_secs(&plan.arguments)?,
    })
}

/// Decode and validate all typed arguments from an admitted `campaign` invocation plan.
pub fn decode_campaign_arguments(plan: &crate::operation::InvocationPlan) -> Result<CampaignRequest, super::Error> {
    let repository_root = decode_plan_header(plan, CAMPAIGN_METHOD, ALLOWED_CAMPAIGN_ARGUMENT_KEYS)?;
    let mode = required_mode(&plan.arguments)?;
    let random_faults = required_bool(&plan.arguments, "random_faults")?;
    let auto_minimize = optional_bool(&plan.arguments, "auto_minimize")?.unwrap_or(false);
    let seed_spec = decode_campaign_seed_spec(&plan.arguments)?;
    let (disk_image, disk_image_blake3) = decode_optional_pinned_disk_image(&plan.arguments)?;
    let scenario_args = decode_optional_scenario(&plan.arguments)?;
    Ok(CampaignRequest {
        repository_root,
        kernel: required_normalized_path(&plan.arguments, "kernel")?,
        kernel_blake3: optional_blake3_identity(&plan.arguments, "kernel_blake3")?,
        initrd: required_normalized_path(&plan.arguments, "initrd")?,
        initrd_blake3: optional_blake3_identity(&plan.arguments, "initrd_blake3")?,
        disk_image,
        disk_image_blake3,
        output_dir: required_normalized_path(&plan.arguments, "output_dir")?,
        seed_spec,
        vms: required_vms(&plan.arguments)?,
        rounds: required_bounded_u64(&plan.arguments, "rounds", MIN_ROUNDS..=MAX_ROUNDS)?,
        branches: required_bounded_u64(&plan.arguments, "branches", MIN_BRANCHES..=MAX_BRANCHES)?,
        ticks: required_bounded_u64(&plan.arguments, "ticks", MIN_TICKS..=MAX_TICKS)?,
        quantum: required_bounded_u64(&plan.arguments, "quantum", MIN_QUANTUM..=MAX_QUANTUM)?,
        mode,
        scenario: scenario_args.scenario,
        scenario_phase_ticks: scenario_args.phase_ticks,
        scenario_turns: scenario_args.turns,
        min_assertion_exercise: required_bounded_u64(
            &plan.arguments,
            "min_assertion_exercise",
            MIN_ASSERTION_EXERCISE..=MAX_ASSERTION_EXERCISE,
        )?,
        random_faults,
        auto_minimize,
        bootstrap_budget: optional_bounded_u64(
            &plan.arguments,
            "bootstrap_budget",
            MIN_BOOTSTRAP_BUDGET..=MAX_BOOTSTRAP_BUDGET,
        )?,
        max_frontier: optional_max_frontier(&plan.arguments)?,
        memory_mb: optional_memory_mb(&plan.arguments)?,
        extra_cmdline: optional_extra_cmdline(&plan.arguments)?,
        timeout_secs: optional_timeout_secs(&plan.arguments)?,
        workers_per_seed: optional_workers_per_seed(&plan.arguments)?,
    })
}

/// Decode and validate all typed arguments from an admitted `repeatability_gate` invocation plan.
pub fn decode_repeatability_arguments(
    plan: &crate::operation::InvocationPlan,
) -> Result<RepeatabilityGateRequest, super::Error> {
    let repository_root = decode_plan_header(plan, REPEATABILITY_GATE_METHOD, ALLOWED_REPEATABILITY_ARGUMENT_KEYS)?;
    let mode = required_mode(&plan.arguments)?;
    let seed = required_u64(&plan.arguments, "seed")?;
    let random_faults = required_bool(&plan.arguments, "random_faults")?;
    let (disk_image, disk_image_blake3) = decode_optional_pinned_disk_image(&plan.arguments)?;
    let scenario_args = decode_optional_scenario(&plan.arguments)?;
    Ok(RepeatabilityGateRequest {
        repository_root,
        kernel: required_normalized_path(&plan.arguments, "kernel")?,
        kernel_blake3: optional_blake3_identity(&plan.arguments, "kernel_blake3")?,
        initrd: required_normalized_path(&plan.arguments, "initrd")?,
        initrd_blake3: optional_blake3_identity(&plan.arguments, "initrd_blake3")?,
        disk_image,
        disk_image_blake3,
        workload: required_workload(&plan.arguments)?,
        output_root: required_normalized_path(&plan.arguments, "output_root")?,
        seed,
        vms: required_vms(&plan.arguments)?,
        rounds: required_bounded_u64(&plan.arguments, "rounds", MIN_ROUNDS..=MAX_ROUNDS)?,
        branches: required_bounded_u64(&plan.arguments, "branches", MIN_BRANCHES..=MAX_BRANCHES)?,
        ticks: required_bounded_u64(&plan.arguments, "ticks", MIN_TICKS..=MAX_TICKS)?,
        quantum: required_bounded_u64(&plan.arguments, "quantum", MIN_QUANTUM..=MAX_QUANTUM)?,
        mode,
        scenario: scenario_args.scenario,
        scenario_phase_ticks: scenario_args.phase_ticks,
        scenario_turns: scenario_args.turns,
        bootstrap_budget: required_bounded_u64(
            &plan.arguments,
            "bootstrap_budget",
            MIN_BOOTSTRAP_BUDGET..=MAX_BOOTSTRAP_BUDGET,
        )?,
        random_faults,
        max_frontier: optional_max_frontier(&plan.arguments)?,
        memory_mb: optional_memory_mb(&plan.arguments)?,
        extra_cmdline: optional_extra_cmdline(&plan.arguments)?,
        timeout_secs: optional_timeout_secs(&plan.arguments)?,
    })
}

fn decode_plan_header(
    plan: &crate::operation::InvocationPlan,
    expected_method: &str,
    allowed_keys: &[&str],
) -> Result<NormalizedAbsPath, super::Error> {
    let is_plan_exact = plan.type_id == TYPE_ID && uses_runtime(plan) && plan.method == expected_method;
    if !is_plan_exact || !target_is_supported(&plan.target) {
        return Err(super::Error::InvalidArguments);
    }
    if plan.arguments.keys().any(|key| !allowed_keys.contains(&key.as_str())) {
        return Err(super::Error::InvalidArguments);
    }
    plan.target
        .get(REPOSITORY_ROOT_TARGET)
        .and_then(serde_json::Value::as_str)
        .ok_or(super::Error::InvalidArguments)
        .and_then(NormalizedAbsPath::parse)
}

fn required_mode(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<ExplorationMode, super::Error> {
    let mode_raw = arguments.get("mode").and_then(serde_json::Value::as_str).ok_or(super::Error::InvalidArguments)?;
    ExplorationMode::parse(mode_raw).ok_or(super::Error::InvalidArguments)
}

fn required_u64(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<u64, super::Error> {
    arguments.get(key).and_then(serde_json::Value::as_u64).ok_or(super::Error::InvalidArguments)
}

fn required_bool(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<bool, super::Error> {
    arguments.get(key).and_then(serde_json::Value::as_bool).ok_or(super::Error::InvalidArguments)
}

fn required_workload(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<WorkloadName, super::Error> {
    let raw = arguments
        .get("workload")
        .and_then(serde_json::Value::as_str)
        .ok_or(super::Error::InvalidArguments)?;
    WorkloadName::parse(raw)
}

fn required_normalized_path(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<NormalizedAbsPath, super::Error> {
    let raw = arguments.get(key).and_then(serde_json::Value::as_str).ok_or(super::Error::InvalidArguments)?;
    NormalizedAbsPath::parse(raw)
}

fn required_vms(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<BoundedVmCount, super::Error> {
    BoundedVmCount::new(required_u64(arguments, "vms")?)
}

fn optional_max_frontier(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<BoundedMaxFrontier>, super::Error> {
    let Some(raw) = arguments.get("max_frontier") else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    BoundedMaxFrontier::new(value).map(Some)
}

fn optional_memory_mb(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<BoundedMemoryMb>, super::Error> {
    let Some(raw) = arguments.get("memory_mb") else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    BoundedMemoryMb::new(value).map(Some)
}

fn optional_timeout_secs(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<BoundedTimeoutSecs>, super::Error> {
    let Some(raw) = arguments.get("timeout_secs") else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    BoundedTimeoutSecs::new(value).map(Some)
}

fn optional_workers_per_seed(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<BoundedWorkersPerSeed>, super::Error> {
    let Some(raw) = arguments.get("workers_per_seed") else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    BoundedWorkersPerSeed::new(value).map(Some)
}

fn required_bounded_u64(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
    bounds: std::ops::RangeInclusive<u64>,
) -> Result<u64, super::Error> {
    let value = arguments.get(key).and_then(serde_json::Value::as_u64).ok_or(super::Error::InvalidArguments)?;
    if !bounds.contains(&value) {
        return Err(super::Error::InvalidArguments);
    }
    Ok(value)
}

fn optional_bounded_u64(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
    bounds: std::ops::RangeInclusive<u64>,
) -> Result<Option<u64>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    if !bounds.contains(&value) {
        return Err(super::Error::InvalidArguments);
    }
    Ok(Some(value))
}

fn optional_blake3_identity(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<Option<PinnedBlake3Identity>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    let value = raw.as_str().ok_or(super::Error::InvalidArguments)?;
    PinnedBlake3Identity::parse(value).map(Some)
}

fn optional_extra_cmdline(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<ValidatedExtraCmdline>, super::Error> {
    let Some(raw) = arguments.get("extra_cmdline") else {
        return Ok(None);
    };
    let value = raw.as_str().ok_or(super::Error::InvalidArguments)?;
    ValidatedExtraCmdline::parse(value).map(Some)
}

fn optional_normalized_path(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<Option<NormalizedAbsPath>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    let value = raw.as_str().ok_or(super::Error::InvalidArguments)?;
    NormalizedAbsPath::parse(value).map(Some)
}

fn decode_optional_pinned_disk_image(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<(Option<NormalizedAbsPath>, Option<PinnedBlake3Identity>), super::Error> {
    let disk_image = optional_normalized_path(arguments, "disk_image")?;
    let disk_image_blake3 = optional_blake3_identity(arguments, "disk_image_blake3")?;
    match (disk_image, disk_image_blake3) {
        (Some(path), Some(digest)) => Ok((Some(path), Some(digest))),
        (None, None) => Ok((None, None)),
        (Some(_), None) | (None, Some(_)) => Err(super::Error::InvalidArguments),
    }
}

fn optional_scenario(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<ScenarioFamily>, super::Error> {
    let Some(raw) = arguments.get("scenario") else {
        return Ok(None);
    };
    let value = raw.as_str().ok_or(super::Error::InvalidArguments)?;
    ScenarioFamily::parse(value).ok_or(super::Error::InvalidArguments).map(Some)
}

fn optional_positive_u64(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<Option<u64>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    if value == 0 {
        return Err(super::Error::InvalidArguments);
    }
    Ok(Some(value))
}

fn optional_positive_usize(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<Option<usize>, super::Error> {
    let Some(value) = optional_positive_u64(arguments, key)? else {
        return Ok(None);
    };
    usize::try_from(value).map(Some).map_err(|_| super::Error::InvalidArguments)
}

struct DecodedScenarioArgs {
    scenario: Option<ScenarioFamily>,
    phase_ticks: Option<u64>,
    turns: Option<usize>,
}

fn decode_optional_scenario(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<DecodedScenarioArgs, super::Error> {
    let scenario = optional_scenario(arguments)?;
    let phase_ticks = optional_positive_u64(arguments, "scenario_phase_ticks")?;
    let turns = optional_positive_usize(arguments, "scenario_turns")?;
    if scenario.is_none() && (phase_ticks.is_some() || turns.is_some()) {
        return Err(super::Error::InvalidArguments);
    }
    Ok(DecodedScenarioArgs {
        scenario,
        phase_ticks,
        turns,
    })
}

fn optional_u64(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<Option<u64>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    raw.as_u64().ok_or(super::Error::InvalidArguments).map(Some)
}

fn optional_bool(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<Option<bool>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    raw.as_bool().ok_or(super::Error::InvalidArguments).map(Some)
}

fn optional_campaign_seeds(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<BoundedCampaignSeeds>, super::Error> {
    let Some(raw) = arguments.get("campaign_seeds") else {
        return Ok(None);
    };
    let value = raw.as_u64().ok_or(super::Error::InvalidArguments)?;
    BoundedCampaignSeeds::new(value).map(Some)
}

fn optional_seed_set(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<ValidatedSeedSet>, super::Error> {
    let Some(raw) = arguments.get("seeds") else {
        return Ok(None);
    };
    let values = raw.as_array().ok_or(super::Error::InvalidArguments)?;
    let max_len = usize::try_from(MAX_CAMPAIGN_SEEDS).map_err(|_| super::Error::InvalidArguments)?;
    if values.is_empty() || values.len() > max_len {
        return Err(super::Error::InvalidArguments);
    }
    let mut seeds = Vec::with_capacity(values.len());
    for entry in values {
        let seed = entry.as_u64().ok_or(super::Error::InvalidArguments)?;
        seeds.push(seed);
    }
    ValidatedSeedSet::new(seeds).map(Some)
}

fn decode_campaign_seed_spec(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<CampaignSeedSpec, super::Error> {
    let explicit_seeds = optional_seed_set(arguments)?;
    let seed = optional_u64(arguments, "seed")?;
    let campaign_seeds = optional_campaign_seeds(arguments)?;
    match (explicit_seeds, seed, campaign_seeds) {
        (Some(seeds), None, None) => Ok(CampaignSeedSpec::Explicit(seeds)),
        (None, Some(base_seed), Some(count)) => CampaignSeedSpec::range(base_seed, count),
        _ => Err(super::Error::InvalidArguments),
    }
}
