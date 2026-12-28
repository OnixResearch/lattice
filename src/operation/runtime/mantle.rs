#![forbid(unsafe_code)]
//! First-class, typed, authority-audited Mantle operation runtime (`mantle.workspace`).
//!
//! Translates admitted Lattice [`crate::operation::model::InvocationPlan`] records
//! targeting `mantle-workspace-v1` into bounded, verified `mantle` CLI invocations
//! (`eval`, `search`, `doctor`, `sbom`, `verify`, `build`) with strict FCIS
//! separation between pure argument/receipt logic and the imperative shell.

mod args;
mod observe;
mod profile;
mod receipt;
mod shell;
mod types;
mod values;

#[cfg(test)]
mod tests;

pub use args::MantleInvocation;
pub use observe::observe;
pub use profile::catalog;
pub use profile::default_bounds;
pub use profile::instance;
pub use profile::operation_type;
pub use profile::requirements;
pub use profile::target_is_supported;
pub use profile::type_is_supported;
pub use shell::MANTLE_BIN_ENV_VAR;
pub use shell::PortableMantleOperation;
pub use shell::admit_portable_spec;
pub use shell::resolve_executable;
pub use shell::resolve_executable_with_sources;
pub use shell::validate_executable_file;
pub use types::DEFAULT_SEARCH_LIMIT;
pub use types::DoctorProfile;
pub use types::MANTLE_RECEIPT_DOMAIN;
pub use types::MANTLE_RUNTIME_KEY;
pub use types::MANTLE_RUNTIME_KIND;
pub use types::MANTLE_TYPE_ID;
pub use types::MAX_SEARCH_LIMIT;
pub use types::MantleError;
pub use types::MantleMethod;
pub use types::STATE_DIR_TARGET;
pub use types::STORE_DIR_TARGET;
pub use types::SbomFormat;
pub use types::VerifyTargetKind;
pub use values::AdmittedRoot;
pub use values::BoundedLimit;
pub use values::MantleTarget;
pub use values::SafeBuildTarget;
pub use values::SafeFieldPath;
pub use values::SafeQuery;
pub use values::SafeRelPath;

/// Returns true when a catalog runtime requirement binds `mantle-workspace-v1`.
pub fn is_runtime(runtime: &crate::operation::model::RuntimeRequirement) -> bool {
    runtime.kind == MANTLE_RUNTIME_KIND && runtime.key == MANTLE_RUNTIME_KEY
}

/// Returns true when an invocation plan binds `mantle-workspace-v1`.
pub fn uses_runtime(plan: &crate::operation::model::InvocationPlan) -> bool {
    plan.runtime.kind == MANTLE_RUNTIME_KIND && plan.runtime.key == MANTLE_RUNTIME_KEY
}

/// Returns true when `plan` targets a local-mutation `mantle.workspace` method (`build`).
pub fn is_mutating_plan(plan: &crate::operation::model::InvocationPlan) -> bool {
    uses_runtime(plan) && MantleMethod::parse(&plan.method).is_ok_and(MantleMethod::is_mutating)
}

/// Pure argv builder for one validated `mantle.workspace` invocation.
pub fn build_mantle_arguments(
    method: MantleMethod,
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    target: &MantleTarget,
) -> Result<Vec<String>, MantleError> {
    let invocation = MantleInvocation::decode(method, arguments, target)?;
    Ok(invocation.build_argv(target))
}

const SANDBOX_SYSTEM_PATH: &str = "/run/wrappers/bin:/run/current-system/sw/bin:/usr/bin:/bin";

/// Translate one admitted `InvocationPlan` into a bounded local `ProcessRequest`.
pub fn process_request(
    plan: &crate::operation::model::InvocationPlan,
) -> Result<crate::agent_node::ProcessRequest, super::Observation> {
    if plan.type_id != MANTLE_TYPE_ID || !uses_runtime(plan) {
        return Err(super::deterministic("operation Mantle runtime binding is unsupported"));
    }
    let method = MantleMethod::parse(&plan.method).map_err(|error| super::deterministic(&error.to_string()))?;
    let target = MantleTarget::parse(&plan.target).map_err(|error| super::deterministic(&error.to_string()))?;
    let args = build_mantle_arguments(method, &plan.arguments, &target)
        .map_err(|error| super::deterministic(&error.to_string()))?;
    let mut env = std::collections::BTreeMap::new();
    env.insert("PATH".to_string(), SANDBOX_SYSTEM_PATH.to_string());
    debug_assert!(!args.is_empty());
    debug_assert!(std::path::Path::new(target.repository_root.as_str()).is_absolute());
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args,
        cwd: Some(target.repository_root.as_str().to_string()),
        env,
        stdin: Vec::new(),
        timeout_secs: plan.bounds.timeout_seconds,
        output_limit_bytes: plan.bounds.output_bytes,
    })
}
