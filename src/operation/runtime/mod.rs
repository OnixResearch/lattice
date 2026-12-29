#![allow(
    unknown_lints,
    non_trait_imports,
    reason = "the operation runtime uses its local process observation and serialization vocabulary"
)]
#![allow(
    assertion_density,
    reason = "output classification uses typed observations and adversarial malformed, secret, and overclaim tests"
)]

use serde::Deserialize;
use serde::Serialize;

pub mod component;
pub mod mantle;
pub mod mneme;
pub mod pack;
mod request;

pub const CAIRN_RUNTIME_KIND: &str = "process";
pub const CAIRN_RUNTIME_KEY: &str = "cairn-read-only-v1";
pub const MANTLE_RUNTIME_KEY: &str = mantle::MANTLE_RUNTIME_KEY;
pub const MNEME_RUNTIME_KEY: &str = mneme::MNEME_RUNTIME_KEY;
pub const BOUNDED_PROCESS_RUNTIME_KIND: &str = pack::BOUNDED_PROCESS_RUNTIME_KIND;
pub const PACK_INVOCATION_SCHEMA: &str = pack::PACK_INVOCATION_SCHEMA;
pub const CAIRN_CHANGE_LIST_METHOD: &str = "change_list";
pub const CAIRN_VALIDATE_METHOD: &str = "validate";
pub const REPOSITORY_ROOT_TARGET: &str = "repository_root";
const SUCCESS_EXIT_CODE: i32 = 0;
pub(crate) const OUTPUT_IDENTITY_DOMAIN: &str = "lattice.operation-output.v1";
const PROHIBITED_CLAIM_FIELDS: &[&str] = &[
    "lifecycle_complete",
    "production_ready",
    "release_eligible",
    "release_ready",
    "source_correct",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationClass {
    Completed,
    DeterministicFailure,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub class: ObservationClass,
    pub output: Option<serde_json::Value>,
    pub output_identity: Option<String>,
    pub output_bytes: usize,
    pub stderr_bytes: usize,
    pub diagnostic: String,
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedProcessRequest {
    pub process: crate::agent_node::ProcessRequest,
    pub secret_values: Vec<String>,
    pub requires_mutation: bool,
    pub is_mantle: bool,
}

/// Returns true when `plan` carries a mutating side-effect class, targets a mutating
/// `mantle.workspace` method, or uses the `molten.render` runtime.
pub fn is_mutating_plan(plan: &super::model::InvocationPlan) -> bool {
    plan.side_effect == super::model::SideEffectClass::Mutation
        || mantle::is_mutating_plan(plan)
        || crate::render::operation::uses_runtime(plan)
}

pub fn prepare_process_request(
    plan: &super::model::InvocationPlan,
    credentials: &dyn crate::credentials::CredentialProvider,
    execution: Option<&crate::render::shell::HostExecution>,
) -> Result<AuthorizedProcessRequest, Observation> {
    prepare_process_request_with_pack_bindings(plan, credentials, execution, &std::collections::BTreeMap::new(), &[])
}

pub fn prepare_process_request_with_roots(
    plan: &super::model::InvocationPlan,
    credentials: &dyn crate::credentials::CredentialProvider,
    execution: Option<&crate::render::shell::HostExecution>,
    admitted_roots: &std::collections::BTreeMap<String, std::path::PathBuf>,
) -> Result<AuthorizedProcessRequest, Observation> {
    prepare_process_request_with_pack_bindings(plan, credentials, execution, admitted_roots, &[])
}

pub fn prepare_process_request_with_pack_bindings(
    plan: &super::model::InvocationPlan,
    credentials: &dyn crate::credentials::CredentialProvider,
    execution: Option<&crate::render::shell::HostExecution>,
    admitted_roots: &std::collections::BTreeMap<String, std::path::PathBuf>,
    pack_bindings: &[super::model::AdmittedPackBinding],
) -> Result<AuthorizedProcessRequest, Observation> {
    let mut process = process_request_plan_with_pack_bindings(plan, admitted_roots, pack_bindings)?;
    if mantle::is_logical_runtime_plan(plan) {
        mantle::validate_executable_file(std::path::Path::new(&process.program))
            .map_err(|_| unknown("operation host Mantle executable is unavailable"))?;
    } else {
        let observed_executor_identity =
            super::identity::executor_file(std::path::Path::new(&plan.runtime.executable_path))
                .map_err(|_| unknown("operation executor identity is unavailable"))?;
        if observed_executor_identity != plan.runtime.executor_identity {
            return Err(deterministic("operation executor identity changed after planning"));
        }
    }
    validate_repository_root_observation(process.cwd.as_deref())?;
    if crate::render::operation::uses_runtime(plan) {
        let execution =
            execution.ok_or_else(|| deterministic("render requires an actual engine-owned execution context"))?;
        crate::render::operation::bind_process_context(plan, execution, &mut process)
            .map_err(|_| unknown("render execution is crossed or its host context could not be retained"))?;
    }
    let secret_values = request::resolve_credentials(plan, credentials)?;
    let requires_mutation = is_mutating_plan(plan);
    let is_mantle = mantle::uses_runtime(plan);
    Ok(AuthorizedProcessRequest {
        process,
        secret_values,
        requires_mutation,
        is_mantle,
    })
}

pub fn process_request_plan(
    plan: &super::model::InvocationPlan,
) -> Result<crate::agent_node::ProcessRequest, Observation> {
    process_request_plan_with_pack_bindings(plan, &std::collections::BTreeMap::new(), &[])
}

pub fn process_request_plan_with_roots(
    plan: &super::model::InvocationPlan,
    admitted_roots: &std::collections::BTreeMap<String, std::path::PathBuf>,
) -> Result<crate::agent_node::ProcessRequest, Observation> {
    process_request_plan_with_pack_bindings(plan, admitted_roots, &[])
}

pub fn process_request_plan_with_pack_bindings(
    plan: &super::model::InvocationPlan,
    admitted_roots: &std::collections::BTreeMap<String, std::path::PathBuf>,
    pack_bindings: &[super::model::AdmittedPackBinding],
) -> Result<crate::agent_node::ProcessRequest, Observation> {
    super::planning::validate_plan_identity(plan).map_err(|_| deterministic("invocation plan identity is invalid"))?;
    if crate::render::operation::uses_runtime(plan) {
        return crate::render::operation::process_request(plan)
            .map_err(|_| deterministic("render request differs from immutable planned binding"));
    }
    if crate::inet::route::uses_runtime(plan) {
        return crate::inet::worker::process_request(plan).map_err(|_| deterministic("pure net artifacts changed"));
    }
    if crate::chaoscontrol::route::uses_runtime(plan) {
        return crate::chaoscontrol::worker::process_request(plan).map_err(|error| deterministic(&error.to_string()));
    }
    if mneme::uses_runtime(plan) {
        return mneme::process_request(plan);
    }
    if mantle::uses_runtime(plan) {
        return mantle::process_request_with_roots(plan, admitted_roots);
    }
    if plan.runtime.kind == CAIRN_RUNTIME_KIND && plan.runtime.key == CAIRN_RUNTIME_KEY {
        let repository_root = request::repository_root(plan)?;
        let args = cairn_arguments(&plan.method, &repository_root)?;
        return Ok(crate::agent_node::ProcessRequest {
            program: plan.runtime.executable_path.clone(),
            args,
            cwd: Some(repository_root),
            env: std::collections::BTreeMap::new(),
            stdin: Vec::new(),
            timeout_secs: plan.bounds.timeout_seconds,
            output_limit_bytes: plan.bounds.output_bytes,
        });
    }
    if pack::uses_runtime(plan)
        && let Some(binding) = pack_bindings.iter().find(|binding| pack::plan_matches_binding(plan, binding))
    {
        return pack::process_request(plan, binding);
    }
    Err(deterministic("operation runtime binding is unsupported"))
}

pub(crate) fn is_clean_absolute_path(raw: &str) -> bool {
    if raw.is_empty()
        || raw.bytes().any(|byte| byte == 0 || byte.is_ascii_control())
        || !raw.starts_with('/')
        || raw.ends_with('/')
    {
        return false;
    }
    let mut saw_segment = false;
    for segment in raw.split('/').skip(1) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        saw_segment = true;
    }
    if !saw_segment {
        return false;
    }
    let path = std::path::Path::new(raw);
    path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, std::path::Component::RootDir | std::path::Component::Normal(_)))
}

pub(crate) fn validate_observed_directory_no_symlinks(raw: &str) -> Result<(), &'static str> {
    if !is_clean_absolute_path(raw) {
        return Err("operation repository root must be a clean absolute path without traversal");
    }
    let path = std::path::Path::new(raw);
    let mut prefix = std::path::PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        let metadata =
            std::fs::symlink_metadata(&prefix).map_err(|_| "operation repository root is unavailable")?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("operation repository root is unsafe");
        }
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| "operation repository root is unavailable")?;
    if canonical != path {
        return Err("operation repository root is not canonical");
    }
    Ok(())
}

fn validate_repository_root_observation(root: Option<&str>) -> Result<(), Observation> {
    let root = root.ok_or_else(|| deterministic("operation repository root target is missing"))?;
    validate_observed_directory_no_symlinks(root).map_err(deterministic)
}

#[allow(
    unknown_lints,
    ambiguous_params,
    reason = "the closed Cairn adapter receives one method identifier and one absolute repository root"
)]
fn cairn_arguments(method: &str, root: &str) -> Result<Vec<String>, Observation> {
    match method {
        CAIRN_CHANGE_LIST_METHOD => Ok(vec![
            "change".to_string(),
            "list".to_string(),
            "--root".to_string(),
            root.to_string(),
        ]),
        CAIRN_VALIDATE_METHOD => Ok(vec!["validate".to_string(), "--root".to_string(), root.to_string()]),
        _ => Err(deterministic("operation Cairn method is unsupported")),
    }
}

pub fn classify_process_output(
    plan: &super::model::InvocationPlan,
    output: crate::agent_node::ProcessOutput,
    secret_values: &[String],
    execution: Option<&crate::render::shell::HostExecution>,
) -> Result<Observation, Observation> {
    let output_bytes = output.stdout.len();
    let stderr_bytes = output.stderr.len();
    if contains_secret(&output.stdout, secret_values) || contains_secret(&output.stderr, secret_values) {
        return Err(deterministic_with_sizes(
            "operation output contained credential material",
            output_bytes,
            stderr_bytes,
        ));
    }
    if crate::inet::route::uses_runtime(plan) {
        return Ok(crate::inet::worker::observe(plan, &output));
    }
    if crate::chaoscontrol::route::uses_runtime(plan) {
        return Ok(crate::chaoscontrol::worker::observe(plan, &output));
    }
    if mantle::uses_runtime(plan) {
        return Ok(mantle::observe(plan, &output));
    }
    if output.status_code != Some(SUCCESS_EXIT_CODE) {
        return Ok(deterministic_with_sizes("operation process returned a nonzero status", output_bytes, stderr_bytes));
    }
    let value = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        .map_err(|_| deterministic_with_sizes("operation output is malformed JSON", output_bytes, stderr_bytes))?;
    if output_contains_prohibited_field(&value) {
        return Err(deterministic_with_sizes(
            "operation output contains prohibited secret or overclaim fields",
            output_bytes,
            stderr_bytes,
        ));
    }
    if crate::render::operation::uses_runtime(plan) {
        let class = crate::render::operation::classify(plan, &value, execution)
            .map_err(|_| unknown("render acceptance or owning attempt could not be verified"))?;
        if class != ObservationClass::Completed {
            return Ok(Observation {
                class,
                output: None,
                output_identity: None,
                output_bytes,
                stderr_bytes,
                diagnostic: "render remains non-completed; local client termination is not remote stop".to_string(),
                redacted: true,
            });
        }
    }
    let diagnostics = super::schema::validate_value(
        &plan.output_contract,
        &value,
        "output",
        super::model::DiagnosticCode::OutputRejected,
    );
    if !diagnostics.is_empty() {
        return Err(deterministic_with_sizes(
            "operation output violates its declared contract",
            output_bytes,
            stderr_bytes,
        ));
    }
    let identity = super::identity::hash_value(OUTPUT_IDENTITY_DOMAIN, &value)
        .map_err(|_| deterministic_with_sizes("operation output identity failed", output_bytes, stderr_bytes))?;
    Ok(Observation {
        class: ObservationClass::Completed,
        output: Some(value),
        output_identity: Some(identity),
        output_bytes,
        stderr_bytes,
        diagnostic: "operation output passed its declared contract".to_string(),
        redacted: true,
    })
}

pub(crate) fn output_contains_prohibited_field(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(values) => values.iter().any(output_contains_prohibited_field),
        serde_json::Value::Object(values) => values.iter().any(|(key, value)| {
            super::schema::key_is_secret_bearing(key)
                || PROHIBITED_CLAIM_FIELDS.contains(&key.as_str())
                || output_contains_prohibited_field(value)
        }),
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => false,
    }
}

fn contains_secret(bytes: &[u8], secret_values: &[String]) -> bool {
    secret_values.iter().any(|secret| {
        let secret_bytes = secret.as_bytes();
        !secret_bytes.is_empty() && bytes.windows(secret_bytes.len()).any(|candidate| candidate == secret_bytes)
    })
}

pub fn process_failure(error: crate::agent_node::ProcessError) -> Observation {
    let (class, diagnostic) = match error {
        crate::agent_node::ProcessError::Timeout => (ObservationClass::Unknown, "operation process timed out"),
        crate::agent_node::ProcessError::Cancelled => (ObservationClass::Unknown, "operation process was cancelled"),
        crate::agent_node::ProcessError::OutputLimitExceeded { .. } => {
            (ObservationClass::Unknown, "operation process output was truncated")
        }
        crate::agent_node::ProcessError::InvalidRequest(_) => {
            (ObservationClass::DeterministicFailure, "operation process request was rejected")
        }
        crate::agent_node::ProcessError::Spawn(_) => {
            (ObservationClass::Unknown, "operation process outcome is unavailable")
        }
        crate::agent_node::ProcessError::Execution { .. } => {
            (ObservationClass::Unknown, "operation process result is unavailable after possible start")
        }
    };
    Observation {
        class,
        output: None,
        output_identity: None,
        output_bytes: 0,
        stderr_bytes: 0,
        diagnostic: diagnostic.to_string(),
        redacted: true,
    }
}

pub fn backend_denied(message: &str) -> Observation {
    deterministic(message)
}

pub fn unknown(message: &str) -> Observation {
    Observation {
        class: ObservationClass::Unknown,
        output: None,
        output_identity: None,
        output_bytes: 0,
        stderr_bytes: 0,
        diagnostic: message.to_string(),
        redacted: true,
    }
}

fn deterministic(message: &str) -> Observation {
    deterministic_with_sizes(message, 0, 0)
}

#[allow(
    unknown_lints,
    ambiguous_params,
    reason = "the metadata-only observation records distinctly named stdout and stderr byte counts"
)]
fn deterministic_with_sizes(message: &str, output_bytes: usize, stderr_bytes: usize) -> Observation {
    Observation {
        class: ObservationClass::DeterministicFailure,
        output: None,
        output_identity: None,
        output_bytes,
        stderr_bytes,
        diagnostic: message.to_string(),
        redacted: true,
    }
}
