//! Imperative shell adapters and pure workflow admission for `mantle.workspace`.
//!
//! Workflow admission (`admit_portable_spec`) is 100% pure / zero-I/O and binds a
//! deterministic logical runtime identity; concrete `mantle` executable resolution
//! (`MANTLE_BIN` / host `PATH`) occurs strictly at execution time from the trusted host.

pub const MANTLE_BIN_ENV_VAR: &str = "MANTLE_BIN";
const MANTLE_PROGRAM_NAME: &str = "mantle";
const BUILD_SUBCOMMAND: &str = "build";
const STORE_FLAG: &str = "--store";
const STATE_DIR_FLAG: &str = "--state-dir";
#[cfg(unix)]
const EXECUTABLE_PERMISSION_MASK: u32 = 0o111;

/// Declarative Nickel workflow specification admitted into a full BLAKE3-bound `InvocationPlan`.
///
/// Untrusted workflows can never choose an arbitrary executable binary; executable resolution
/// is strictly host-owned at runtime.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableMantleOperation {
    pub method: String,
    pub repository_root: String,
    #[serde(default)]
    pub arguments: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_dir: Option<String>,
    #[serde(default)]
    pub allow_mutation: bool,
}

/// Resolve and validate the trusted host `mantle` executable at execution time:
/// 1. `MANTLE_BIN` host environment override (fails closed if set but invalid),
/// 2. Explicit host-configured executable path (fails closed if invalid),
/// 3. `mantle` discovered on host `PATH`.
pub fn resolve_executable(
    configured: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, super::types::MantleError> {
    let env_override = std::env::var_os(MANTLE_BIN_ENV_VAR);
    resolve_executable_with_sources(env_override.as_deref(), configured, || which::which(MANTLE_PROGRAM_NAME).ok())
}

/// Deterministic, dependency-injected executable resolver for unit testing without mutating env.
pub fn resolve_executable_with_sources(
    env_override: Option<&std::ffi::OsStr>,
    configured: Option<&std::path::Path>,
    path_lookup: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, super::types::MantleError> {
    if let Some(raw_env) = env_override {
        if raw_env.is_empty() {
            return Err(super::types::MantleError::ExecutableNotValid);
        }
        return validate_executable_file(std::path::Path::new(raw_env));
    }
    if let Some(path) = configured {
        return validate_executable_file(path);
    }
    let discovered = path_lookup().ok_or(super::types::MantleError::ExecutableNotFound)?;
    validate_executable_file(&discovered)
}

/// Canonicalize and verify that `path` points to a regular executable file.
pub fn validate_executable_file(path: &std::path::Path) -> Result<std::path::PathBuf, super::types::MantleError> {
    if path.as_os_str().is_empty() {
        return Err(super::types::MantleError::ExecutableNotValid);
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| super::types::MantleError::ExecutableNotValid)?;
    let metadata = std::fs::symlink_metadata(&canonical).map_err(|_| super::types::MantleError::ExecutableNotValid)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(super::types::MantleError::ExecutableNotValid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & EXECUTABLE_PERMISSION_MASK == 0 {
            return Err(super::types::MantleError::ExecutableNotValid);
        }
    }
    debug_assert!(canonical.is_absolute());
    debug_assert!(metadata.is_file());
    Ok(canonical)
}

/// Pure, zero-I/O admission of a declarative `PortableMantleOperation` into a BLAKE3-bound
/// `InvocationPlan` pinned to the deterministic logical Mantle runtime identity.
///
/// Does NOT stat `repository_root`, read `MANTLE_BIN`, scan `PATH`, or hash any host binary.
pub fn admit_portable_spec(
    spec: &PortableMantleOperation,
) -> Result<crate::operation::model::InvocationPlan, crate::operation::Error> {
    let method = super::types::MantleMethod::parse(&spec.method)
        .map_err(|error| crate::operation::Error::Invalid(error.to_string()))?;
    if method.is_mutating() && !spec.allow_mutation {
        return Err(crate::operation::Error::Invalid(super::types::MantleError::MutationAuthorityRequired.to_string()));
    }
    let target = build_target(spec)?;
    let _ = super::args::MantleInvocation::decode(method, &spec.arguments, &target)
        .map_err(|error| crate::operation::Error::Invalid(error.to_string()))?;
    let executor_identity = super::profile::logical_executor_identity();
    let raw_catalog = super::profile::catalog_for_identity(&executor_identity)?;
    let raw_instances = super::profile::instance(&raw_catalog, &target)?;
    let instance_id = raw_instances
        .instances
        .first()
        .map(|entry| entry.id.clone())
        .ok_or(crate::operation::Error::Encoding)?;
    let validated_catalog = crate::operation::catalog::validate(raw_catalog)?;
    let mut validated_instances = crate::operation::instance::validate(raw_instances, &validated_catalog)?;
    let validated_instance = validated_instances.remove(&instance_id).ok_or(crate::operation::Error::Encoding)?;
    let runtime = build_logical_runtime_fact(executor_identity);
    let expected_catalog_identity = validated_catalog.identity.clone();
    let expected_instance_identity = validated_instance.identity.clone();
    let plan = crate::operation::planning::plan(crate::operation::model::PlanRequest {
        catalog: &validated_catalog,
        instance: &validated_instance,
        method: method.as_str(),
        arguments: spec.arguments.clone(),
        expected_catalog_identity: &expected_catalog_identity,
        expected_instance_identity: &expected_instance_identity,
        runtime,
        policy: crate::operation::model::CapabilityPolicy {
            allowed: vec![crate::operation::model::CapabilityClass::ProcessRead],
            allow_mutation: spec.allow_mutation,
        },
        preflight: crate::operation::model::PreflightFacts {
            executable_available: true,
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })?;
    crate::operation::planning::validate_plan_admission(&plan, &validated_catalog, &validated_instance)?;
    debug_assert!(super::uses_runtime(&plan));
    debug_assert!(super::profile::is_logical_runtime_plan(&plan));
    debug_assert!(crate::operation::identity::validate(&plan.identity));
    Ok(plan)
}

fn build_logical_runtime_fact(executor_identity: String) -> crate::operation::model::RuntimeFact {
    let runtime_limits = crate::process::core::RuntimeConfig::default().limits;
    crate::operation::model::RuntimeFact {
        kind: super::types::MANTLE_RUNTIME_KIND.to_string(),
        key: super::types::MANTLE_RUNTIME_KEY.to_string(),
        executor_identity,
        executable_path: super::types::MANTLE_LOGICAL_EXECUTABLE_PATH.to_string(),
        available: true,
        maximum_bounds: crate::operation::model::Bounds {
            timeout_seconds: runtime_limits.command_agent_timeout_secs,
            input_bytes: runtime_limits.stdin_max_bytes.min(crate::operation::model::MAXIMUM_OPERATION_BYTES),
            output_bytes: runtime_limits
                .stdout_max_bytes
                .min(runtime_limits.stderr_max_bytes)
                .min(crate::operation::model::MAXIMUM_OPERATION_BYTES),
            artifact_bytes: crate::operation::model::MAXIMUM_OPERATION_BYTES,
        },
    }
}

fn build_target(spec: &PortableMantleOperation) -> Result<super::values::MantleTarget, crate::operation::Error> {
    let repository_root = super::values::AdmittedRoot::parse(&spec.repository_root)
        .map_err(|error| crate::operation::Error::Invalid(error.to_string()))?;
    let store_dir = spec
        .store_dir
        .as_deref()
        .map(super::values::AdmittedRoot::parse)
        .transpose()
        .map_err(|error| crate::operation::Error::Invalid(error.to_string()))?;
    let state_dir = spec
        .state_dir
        .as_deref()
        .map(super::values::AdmittedRoot::parse)
        .transpose()
        .map_err(|error| crate::operation::Error::Invalid(error.to_string()))?;
    Ok(super::values::MantleTarget {
        repository_root,
        store_dir,
        state_dir,
    })
}

/// Materialize the authorized `--store` and `--state-dir` directories strictly AFTER mutation
/// authorization succeeds, re-verifying canonical non-symlink confinement before creation.
pub fn ensure_authorized_build_dirs(
    process: &crate::agent_node::ProcessRequest,
) -> Result<(), super::types::MantleError> {
    if process.args.first().map(String::as_str) != Some(BUILD_SUBCOMMAND) {
        return Ok(());
    }
    for flag in [STORE_FLAG, STATE_DIR_FLAG] {
        let raw_dir =
            extract_flag_value(&process.args, flag).ok_or(super::types::MantleError::StorePathOutsideAdmittedRoots)?;
        let parsed = super::values::AdmittedRoot::parse(raw_dir)?;
        let dir_path = std::path::Path::new(parsed.as_str());
        let resolved = super::confinement::resolve_creatable_dir(dir_path)?;
        if resolved != dir_path {
            return Err(super::types::MantleError::SymlinkEscape);
        }
        std::fs::create_dir_all(dir_path).map_err(|_| super::types::MantleError::StorePathOutsideAdmittedRoots)?;
        let canonical = super::confinement::canonicalize_existing_dir(dir_path)?;
        if canonical != dir_path {
            return Err(super::types::MantleError::SymlinkEscape);
        }
        debug_assert!(canonical.is_dir());
    }
    Ok(())
}

fn extract_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().map(String::as_str);
        }
    }
    None
}
