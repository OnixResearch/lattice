//! Closed operation contract, argument decoding, and catalog authoring for the
//! `chaoscontrol.explore` deterministic exploration profile on the existing
//! `process` route.

/// The sole operation type id of this profile.
pub const TYPE_ID: &str = "chaoscontrol.explore";
/// The existing process runtime class.
pub const RUNTIME_KIND: &str = "process";
/// The closed launch key for the `chaoscontrol-explore` executable.
pub const RUNTIME_KEY: &str = "chaoscontrol-explore-v1";
/// Admitted exploration campaign method.
pub const METHOD: &str = "run";
/// Admitted fresh-process seed-repeatability gate method.
pub const REPEATABILITY_GATE_METHOD: &str = "repeatability_gate";
/// The expected JSON summary schema emitted by `chaoscontrol-explore run --json`.
pub const SUMMARY_SCHEMA: &str = "chaoscontrol.run-summary.v1";
/// The expected JSON receipt schema emitted by `chaoscontrol-explore repeatability-gate --json`.
pub const REPEATABILITY_GATE_SCHEMA: &str = "chaoscontrol.explorer-repeatability-gate.v1";
/// The instance target key naming the absolute working directory.
pub const REPOSITORY_ROOT_TARGET: &str = crate::operation::runtime::REPOSITORY_ROOT_TARGET;

/// Process bounds for one deterministic exploration invocation.
pub const BOUNDS: crate::operation::Bounds = crate::operation::Bounds {
    timeout_seconds: 600,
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
const REPEATABILITY_CONFIG_FIELD_MAX_BYTES: usize = 8_192;
const REPEATABILITY_RUN_FACTS_FIELD_MAX_BYTES: usize = 4_096;
const REPEATABILITY_VERDICT_FIELD_MAX_BYTES: usize = 512;

pub const MAX_PATH_BYTES: usize = 1_024;
pub const MAX_EXTRA_CMDLINE_BYTES: usize = 512;
pub const MAX_WORKLOAD_BYTES: usize = 128;
pub const MIN_BOOTSTRAP_BUDGET: u64 = 100;
pub const MAX_BOOTSTRAP_BUDGET: u64 = 1_000_000;
pub const MIN_BRANCHES: u64 = 1;
pub const MAX_BRANCHES: u64 = 64;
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
pub const MIN_VMS: u64 = 1;
pub const MAX_VMS: u64 = 8;

const ALLOWED_ARGUMENT_KEYS: &[&str] = &[
    "bootstrap_budget",
    "branches",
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
    "seed",
    "ticks",
    "vms",
];

const ALLOWED_REPEATABILITY_ARGUMENT_KEYS: &[&str] = &[
    "bootstrap_budget",
    "branches",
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
    "seed",
    "ticks",
    "vms",
    "workload",
];

/// Closed set of admitted methods on `chaoscontrol.explore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChaoscontrolMethod {
    Run,
    RepeatabilityGate,
}

impl ChaoscontrolMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            METHOD => Some(Self::Run),
            REPEATABILITY_GATE_METHOD => Some(Self::RepeatabilityGate),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => METHOD,
            Self::RepeatabilityGate => REPEATABILITY_GATE_METHOD,
        }
    }
}

/// Closed exploration strategy accepted by `chaoscontrol-explore run --mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorationMode {
    FaultSchedule,
    InputTree,
    Hybrid,
}

impl ExplorationMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "fault-schedule" => Some(Self::FaultSchedule),
            "input-tree" => Some(Self::InputTree),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FaultSchedule => "fault-schedule",
            Self::InputTree => "input-tree",
            Self::Hybrid => "hybrid",
        }
    }
}

/// Validated invocation request decoded from an admitted `InvocationPlan` for `run`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExploreRequest {
    pub repository_root: String,
    pub kernel: String,
    pub kernel_blake3: Option<String>,
    pub initrd: String,
    pub initrd_blake3: Option<String>,
    pub output_dir: String,
    pub seed: u64,
    pub vms: u64,
    pub rounds: u64,
    pub branches: u64,
    pub ticks: u64,
    pub quantum: u64,
    pub mode: ExplorationMode,
    pub min_assertion_exercise: u64,
    pub random_faults: bool,
    pub bootstrap_budget: Option<u64>,
    pub max_frontier: Option<u64>,
    pub memory_mb: Option<u64>,
    pub extra_cmdline: Option<String>,
}

/// Validated invocation request decoded from an admitted `InvocationPlan` for `repeatability_gate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatabilityGateRequest {
    pub repository_root: String,
    pub kernel: String,
    pub kernel_blake3: Option<String>,
    pub initrd: String,
    pub initrd_blake3: Option<String>,
    pub workload: String,
    pub output_root: String,
    pub seed: u64,
    pub vms: u64,
    pub rounds: u64,
    pub branches: u64,
    pub ticks: u64,
    pub quantum: u64,
    pub mode: ExplorationMode,
    pub bootstrap_budget: u64,
    pub random_faults: bool,
    pub max_frontier: Option<u64>,
    pub memory_mb: Option<u64>,
    pub extra_cmdline: Option<String>,
}

/// Exhaustive decoded request for an admitted `chaoscontrol.explore` invocation plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedRequest {
    Run(ExploreRequest),
    RepeatabilityGate(RepeatabilityGateRequest),
}

pub fn is_runtime(runtime: &crate::operation::model::RuntimeRequirement) -> bool {
    runtime.kind == RUNTIME_KIND && runtime.key == RUNTIME_KEY
}

pub fn uses_runtime(plan: &crate::operation::InvocationPlan) -> bool {
    plan.runtime.kind == RUNTIME_KIND && plan.runtime.key == RUNTIME_KEY
}

/// Return the validated, normalized isolated output directory key (`output_dir`
/// for `run`, `output_root` for `repeatability_gate`) so ready-frontier
/// scheduling can safely run disjoint invocations in parallel and serialize
/// colliding targets fail-closed.
pub fn isolated_output_dir(plan: &crate::operation::InvocationPlan) -> Option<String> {
    if !uses_runtime(plan) {
        return None;
    }
    let key = match ChaoscontrolMethod::parse(&plan.method)? {
        ChaoscontrolMethod::Run => "output_dir",
        ChaoscontrolMethod::RepeatabilityGate => "output_root",
    };
    let raw = plan.arguments.get(key).and_then(serde_json::Value::as_str)?;
    normalize_safe_absolute_entry_path(raw)
}

fn normalize_safe_absolute_entry_path(raw: &str) -> Option<String> {
    if !is_safe_absolute_entry_path(raw) {
        return None;
    }
    let mut has_root = false;
    let mut normalized = String::new();
    for component in std::path::Path::new(raw).components() {
        match component {
            std::path::Component::RootDir => has_root = true,
            std::path::Component::Normal(segment) => {
                let text = segment.to_str()?;
                normalized.push('/');
                normalized.push_str(text);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir | std::path::Component::Prefix(_) => return None,
        }
    }
    (has_root && !normalized.is_empty()).then_some(normalized)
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
            field("seed", integer, INTEGER_FIELD_MAX_BYTES),
            field("ticks", integer, INTEGER_FIELD_MAX_BYTES),
            field("vms", integer, INTEGER_FIELD_MAX_BYTES),
        ],
        deny_unknown_fields: true,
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
            field("seed", integer, INTEGER_FIELD_MAX_BYTES),
            field("ticks", integer, INTEGER_FIELD_MAX_BYTES),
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
        [first, second] => repeatability_method_is_supported(first) && run_method_is_supported(second),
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
            .is_some_and(is_safe_absolute_root)
}

/// Author the single-type `chaoscontrol.explore` catalog for a pinned executable.
pub fn catalog(executable: &std::path::Path) -> Result<crate::operation::Catalog, super::Error> {
    // Methods MUST remain in canonical alphabetical order (`repeatability_gate` < `run`).
    let mut definition = crate::operation::OperationType {
        id: TYPE_ID.to_string(),
        schema_version: crate::operation::model::TYPE_SCHEMA_VERSION,
        revision: String::new(),
        description: "Deterministic simulation exploration through the pinned ChaosControl runner".to_string(),
        tags: vec!["chaoscontrol".to_string(), "deterministic-simulation".to_string()],
        methods: vec![repeatability_gate_method(), method()],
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
        .filter(|value| is_safe_absolute_root(value))
        .ok_or(super::Error::ArtifactUnavailable)?;
    Ok(crate::operation::InstanceFile {
        schema: crate::operation::model::INSTANCE_SCHEMA.to_string(),
        instances: vec![crate::operation::OperationInstance {
            id: "chaoscontrol-explore".to_string(),
            display_alias: "Deterministic ChaosControl exploration target".to_string(),
            type_id: TYPE_ID.to_string(),
            type_revision: definition.revision.clone(),
            target: std::collections::BTreeMap::from([(REPOSITORY_ROOT_TARGET.to_string(), serde_json::json!(root))]),
            tags: std::collections::BTreeMap::new(),
            method_defaults: std::collections::BTreeMap::new(),
            credentials: std::collections::BTreeMap::new(),
        }],
    })
}

/// Exhaustively decode and validate any admitted `chaoscontrol.explore` invocation plan.
pub fn decode_plan(plan: &crate::operation::InvocationPlan) -> Result<DecodedRequest, super::Error> {
    match ChaoscontrolMethod::parse(&plan.method) {
        Some(ChaoscontrolMethod::Run) => decode_arguments(plan).map(DecodedRequest::Run),
        Some(ChaoscontrolMethod::RepeatabilityGate) => {
            decode_repeatability_arguments(plan).map(DecodedRequest::RepeatabilityGate)
        }
        None => Err(super::Error::InvalidArguments),
    }
}

/// Decode and validate all typed arguments from an admitted `run` invocation plan.
pub fn decode_arguments(plan: &crate::operation::InvocationPlan) -> Result<ExploreRequest, super::Error> {
    let repository_root = decode_plan_header(plan, METHOD, ALLOWED_ARGUMENT_KEYS)?;
    let mode = required_mode(&plan.arguments)?;
    let seed = required_u64(&plan.arguments, "seed")?;
    let random_faults = required_bool(&plan.arguments, "random_faults")?;
    Ok(ExploreRequest {
        repository_root,
        kernel: required_safe_path(&plan.arguments, "kernel")?,
        kernel_blake3: optional_blake3_identity(&plan.arguments, "kernel_blake3")?,
        initrd: required_safe_path(&plan.arguments, "initrd")?,
        initrd_blake3: optional_blake3_identity(&plan.arguments, "initrd_blake3")?,
        output_dir: required_safe_path(&plan.arguments, "output_dir")?,
        seed,
        vms: required_bounded_u64(&plan.arguments, "vms", MIN_VMS..=MAX_VMS)?,
        rounds: required_bounded_u64(&plan.arguments, "rounds", MIN_ROUNDS..=MAX_ROUNDS)?,
        branches: required_bounded_u64(&plan.arguments, "branches", MIN_BRANCHES..=MAX_BRANCHES)?,
        ticks: required_bounded_u64(&plan.arguments, "ticks", MIN_TICKS..=MAX_TICKS)?,
        quantum: required_bounded_u64(&plan.arguments, "quantum", MIN_QUANTUM..=MAX_QUANTUM)?,
        mode,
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
        max_frontier: optional_bounded_u64(
            &plan.arguments,
            "max_frontier",
            MIN_MAX_FRONTIER..=MAX_MAX_FRONTIER,
        )?,
        memory_mb: optional_bounded_u64(&plan.arguments, "memory_mb", MIN_MEMORY_MB..=MAX_MEMORY_MB)?,
        extra_cmdline: optional_extra_cmdline(&plan.arguments)?,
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
    Ok(RepeatabilityGateRequest {
        repository_root,
        kernel: required_safe_path(&plan.arguments, "kernel")?,
        kernel_blake3: optional_blake3_identity(&plan.arguments, "kernel_blake3")?,
        initrd: required_safe_path(&plan.arguments, "initrd")?,
        initrd_blake3: optional_blake3_identity(&plan.arguments, "initrd_blake3")?,
        workload: required_workload(&plan.arguments)?,
        output_root: required_safe_path(&plan.arguments, "output_root")?,
        seed,
        vms: required_bounded_u64(&plan.arguments, "vms", MIN_VMS..=MAX_VMS)?,
        rounds: required_bounded_u64(&plan.arguments, "rounds", MIN_ROUNDS..=MAX_ROUNDS)?,
        branches: required_bounded_u64(&plan.arguments, "branches", MIN_BRANCHES..=MAX_BRANCHES)?,
        ticks: required_bounded_u64(&plan.arguments, "ticks", MIN_TICKS..=MAX_TICKS)?,
        quantum: required_bounded_u64(&plan.arguments, "quantum", MIN_QUANTUM..=MAX_QUANTUM)?,
        mode,
        bootstrap_budget: required_bounded_u64(
            &plan.arguments,
            "bootstrap_budget",
            MIN_BOOTSTRAP_BUDGET..=MAX_BOOTSTRAP_BUDGET,
        )?,
        random_faults,
        max_frontier: optional_bounded_u64(
            &plan.arguments,
            "max_frontier",
            MIN_MAX_FRONTIER..=MAX_MAX_FRONTIER,
        )?,
        memory_mb: optional_bounded_u64(&plan.arguments, "memory_mb", MIN_MEMORY_MB..=MAX_MEMORY_MB)?,
        extra_cmdline: optional_extra_cmdline(&plan.arguments)?,
    })
}

fn decode_plan_header(
    plan: &crate::operation::InvocationPlan,
    expected_method: &str,
    allowed_keys: &[&str],
) -> Result<String, super::Error> {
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
        .filter(|value| is_safe_absolute_root(value))
        .map(str::to_string)
        .ok_or(super::Error::InvalidArguments)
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
) -> Result<String, super::Error> {
    let value = arguments.get("workload").and_then(serde_json::Value::as_str).ok_or(super::Error::InvalidArguments)?;
    let is_safe = !value.is_empty()
        && value.len() <= MAX_WORKLOAD_BYTES
        && value != "."
        && value != ".."
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !is_safe {
        return Err(super::Error::InvalidArguments);
    }
    Ok(value.to_string())
}

fn is_safe_absolute_root(value: &str) -> bool {
    let is_bounded = !value.is_empty() && value.len() <= MAX_PATH_BYTES && !value.chars().any(char::is_control);
    let path = std::path::Path::new(value);
    let is_clean =
        path.is_absolute() && !path.components().any(|component| matches!(component, std::path::Component::ParentDir));
    is_bounded && is_clean
}

fn is_safe_absolute_entry_path(value: &str) -> bool {
    is_safe_absolute_root(value) && std::path::Path::new(value).parent().is_some()
}

fn required_safe_path(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Result<String, super::Error> {
    let raw = arguments.get(key).and_then(serde_json::Value::as_str).ok_or(super::Error::InvalidArguments)?;
    if !is_safe_absolute_entry_path(raw) {
        return Err(super::Error::InvalidArguments);
    }
    Ok(raw.to_string())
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
) -> Result<Option<String>, super::Error> {
    let Some(raw) = arguments.get(key) else {
        return Ok(None);
    };
    let value = raw.as_str().ok_or(super::Error::InvalidArguments)?;
    if !crate::operation::identity::validate(value) {
        return Err(super::Error::InvalidArguments);
    }
    Ok(Some(value.to_string()))
}

fn optional_extra_cmdline(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<String>, super::Error> {
    let Some(raw) = arguments.get("extra_cmdline") else {
        return Ok(None);
    };
    let value = raw.as_str().ok_or(super::Error::InvalidArguments)?;
    if value.len() > MAX_EXTRA_CMDLINE_BYTES || value.chars().any(char::is_control) {
        return Err(super::Error::InvalidArguments);
    }
    Ok(Some(value.to_string()))
}
