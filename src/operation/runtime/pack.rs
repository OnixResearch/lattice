//! Generic admitted `bounded_process` operation-pack runtime ABI.
//!
//! Invokes third-party admitted operation-pack executables (whose `launch_label`
//! is not one of the built-in runtimes) under a cleared environment with
//! `[launch_label, method]` arguments, a validated non-symlink working
//! directory, and a canonical bounded `lattice.operation-pack-invocation.v1`
//! JSON envelope on stdin.

use std::collections::BTreeMap;
use std::path::Path;

pub const BOUNDED_PROCESS_RUNTIME_KIND: &str = "bounded_process";
pub const PACK_INVOCATION_SCHEMA: &str = "lattice.operation-pack-invocation.v1";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackInvocationEnvelope {
    pub schema: String,
    pub type_id: String,
    pub type_revision: String,
    pub instance_id: String,
    pub method: String,
    pub launch_label: String,
    pub arguments: BTreeMap<String, serde_json::Value>,
    pub target: BTreeMap<String, serde_json::Value>,
    pub invocation_identity: String,
}

#[derive(serde::Serialize)]
struct PackInvocationEnvelopeRef<'a> {
    schema: &'a str,
    type_id: &'a str,
    type_revision: &'a str,
    instance_id: &'a str,
    method: &'a str,
    launch_label: &'a str,
    arguments: &'a BTreeMap<String, serde_json::Value>,
    target: &'a BTreeMap<String, serde_json::Value>,
    invocation_identity: &'a str,
}

pub fn is_builtin_runtime_key(key: &str) -> bool {
    matches!(
        key,
        super::CAIRN_RUNTIME_KEY
            | super::MANTLE_RUNTIME_KEY
            | super::MNEME_RUNTIME_KEY
            | super::component::RUNTIME_KEY
            | crate::render::operation::RUNTIME_KEY
            | crate::inet::route::RUNTIME_KEY
            | crate::chaoscontrol::route::RUNTIME_KEY
    )
}

pub fn valid_pack_identifier(value: &str) -> bool {
    crate::operation::identity::valid_identifier(value)
        && value.as_bytes().first().is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

pub fn is_generic_pack_runtime_kind(kind: &str) -> bool {
    kind == BOUNDED_PROCESS_RUNTIME_KIND || kind == super::CAIRN_RUNTIME_KIND
}

pub fn is_generic_pack_runtime(runtime: &crate::operation::model::RuntimeRequirement) -> bool {
    is_generic_pack_runtime_kind(&runtime.kind)
        && !is_builtin_runtime_key(&runtime.key)
        && valid_pack_identifier(&runtime.key)
}

pub fn uses_runtime(plan: &crate::operation::model::InvocationPlan) -> bool {
    is_generic_pack_runtime_kind(&plan.runtime.kind)
        && !is_builtin_runtime_key(&plan.runtime.key)
        && valid_pack_identifier(&plan.runtime.key)
}

pub fn plan_matches_binding(
    plan: &crate::operation::model::InvocationPlan,
    binding: &crate::operation::model::AdmittedPackBinding,
) -> bool {
    uses_runtime(plan)
        && valid_pack_identifier(&plan.method)
        && super::is_clean_absolute_path(&binding.pack_root)
        && binding.type_id == plan.type_id
        && binding.type_revision == plan.type_revision
        && binding.launch_label == plan.runtime.key
        && binding.executable_path == plan.runtime.executable_path
        && binding.executor_identity == plan.runtime.executor_identity
        && binding.methods.iter().any(|method| method == &plan.method)
        && binding.method_side_effect(&plan.method) == Some(plan.side_effect)
        && plan.capabilities.iter().all(|capability| binding.capabilities.contains(capability))
        && plan.bounds.timeout_seconds <= binding.timeout_secs
        && plan.bounds.input_bytes <= binding.input_bytes
        && plan.bounds.output_bytes <= binding.output_bytes
}

pub(super) fn process_request(
    plan: &crate::operation::model::InvocationPlan,
    binding: &crate::operation::model::AdmittedPackBinding,
) -> Result<crate::agent_node::ProcessRequest, super::Observation> {
    if !uses_runtime(plan) {
        return Err(super::deterministic("operation runtime binding is unsupported"));
    }
    if !valid_pack_identifier(&plan.method) {
        return Err(super::deterministic("operation pack method identifier is invalid"));
    }
    if !crate::operation::identity::validate(&plan.runtime.executor_identity) {
        return Err(super::deterministic("operation pack executor identity is invalid"));
    }
    if !Path::new(&plan.runtime.executable_path).is_absolute() {
        return Err(super::deterministic("operation pack executable path must be absolute"));
    }
    validate_bounds(plan)?;
    let cwd = resolve_working_directory(plan, binding)?;
    let envelope = PackInvocationEnvelopeRef {
        schema: PACK_INVOCATION_SCHEMA,
        type_id: &plan.type_id,
        type_revision: &plan.type_revision,
        instance_id: &plan.instance_id,
        method: &plan.method,
        launch_label: &plan.runtime.key,
        arguments: &plan.arguments,
        target: &plan.target,
        invocation_identity: &plan.identity,
    };
    let stdin = serde_json::to_vec(&envelope)
        .map_err(|_| super::deterministic("operation pack invocation envelope could not be encoded"))?;
    if stdin.len() > plan.bounds.input_bytes {
        return Err(super::deterministic("operation pack invocation input exceeds declared input_bytes bound"));
    }
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args: vec![plan.runtime.key.clone(), plan.method.clone()],
        cwd: Some(cwd),
        env: BTreeMap::new(),
        stdin,
        timeout_secs: plan.bounds.timeout_seconds,
        output_limit_bytes: plan.bounds.output_bytes,
    })
}

fn validate_bounds(plan: &crate::operation::model::InvocationPlan) -> Result<(), super::Observation> {
    let bounds = plan.bounds;
    let maximum = plan.runtime.maximum_bounds;
    let timeout_in_range = bounds.timeout_seconds >= crate::operation::model::MINIMUM_POSITIVE_BOUND
        && bounds.timeout_seconds <= crate::operation::model::MAXIMUM_TIMEOUT_SECONDS
        && bounds.timeout_seconds <= maximum.timeout_seconds;
    let input_in_range = bounds.input_bytes > 0
        && bounds.input_bytes <= crate::operation::model::MAXIMUM_OPERATION_BYTES
        && bounds.input_bytes <= maximum.input_bytes;
    let output_in_range = bounds.output_bytes > 0
        && bounds.output_bytes <= crate::operation::model::MAXIMUM_OPERATION_BYTES
        && bounds.output_bytes <= maximum.output_bytes;
    let artifact_in_range = bounds.artifact_bytes > 0
        && bounds.artifact_bytes <= crate::operation::model::MAXIMUM_OPERATION_BYTES
        && bounds.artifact_bytes <= maximum.artifact_bytes;
    if !timeout_in_range || !input_in_range || !output_in_range || !artifact_in_range {
        return Err(super::deterministic("operation pack bounds are invalid or exceed runtime ceilings"));
    }
    Ok(())
}

fn resolve_working_directory(
    plan: &crate::operation::model::InvocationPlan,
    binding: &crate::operation::model::AdmittedPackBinding,
) -> Result<String, super::Observation> {
    let executable = Path::new(&plan.runtime.executable_path);
    if let Some(raw) = plan.target.get(super::REPOSITORY_ROOT_TARGET) {
        let Some(root) = raw.as_str() else {
            return Err(super::deterministic("operation repository root target must be a string"));
        };
        super::validate_observed_directory_no_symlinks(root).map_err(super::deterministic)?;
        if plan.side_effect == crate::operation::model::SideEffectClass::Mutation {
            ensure_mutation_root_outside_pack(Path::new(root), executable, &binding.pack_root)?;
        }
        return Ok(root.to_string());
    }
    if plan.side_effect == crate::operation::model::SideEffectClass::Mutation {
        return Err(super::deterministic(
            "mutating operation pack requires an explicit non-pack repository_root target",
        ));
    }
    let Some(parent) = executable.parent() else {
        return Err(super::deterministic("operation pack working directory is unavailable"));
    };
    let Some(parent_text) = parent.to_str() else {
        return Err(super::deterministic("operation pack working directory is not valid UTF-8"));
    };
    super::validate_observed_directory_no_symlinks(parent_text).map_err(super::deterministic)?;
    Ok(parent_text.to_string())
}

fn ensure_mutation_root_outside_pack(
    root_path: &Path,
    executable: &Path,
    pack_root: &str,
) -> Result<(), super::Observation> {
    if !super::is_clean_absolute_path(pack_root) {
        return Err(super::deterministic("operation pack root must be a clean absolute path"));
    }
    let canonical_pack_root = std::fs::canonicalize(pack_root)
        .map_err(|_| super::deterministic("operation pack root could not be canonicalized"))?;
    let Some(exec_dir) = executable.parent() else {
        return Err(super::deterministic("operation pack executable parent directory is unavailable"));
    };
    let canonical_exec_dir = std::fs::canonicalize(exec_dir)
        .map_err(|_| super::deterministic("operation pack directory could not be canonicalized"))?;
    let overlaps_pack_root = root_path.starts_with(&canonical_pack_root) || canonical_pack_root.starts_with(root_path);
    let overlaps_exec_dir = root_path.starts_with(&canonical_exec_dir) || canonical_exec_dir.starts_with(root_path);
    if overlaps_pack_root || overlaps_exec_dir {
        return Err(super::deterministic(
            "mutating operation pack working directory must not be inside or enclose the pack directory",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_runtime_keys_are_never_classified_as_generic_pack_runtimes() {
        for key in [
            super::super::CAIRN_RUNTIME_KEY,
            super::super::MANTLE_RUNTIME_KEY,
            super::super::MNEME_RUNTIME_KEY,
            super::super::component::RUNTIME_KEY,
            crate::render::operation::RUNTIME_KEY,
            crate::inet::route::RUNTIME_KEY,
            crate::chaoscontrol::route::RUNTIME_KEY,
        ] {
            assert!(is_builtin_runtime_key(key), "expected builtin key {key}");
            for kind in [BOUNDED_PROCESS_RUNTIME_KIND, super::super::CAIRN_RUNTIME_KIND] {
                let req = crate::operation::model::RuntimeRequirement {
                    kind: kind.to_string(),
                    key: key.to_string(),
                    executor_identity: crate::operation::identity::hash_bytes("test", b"exec"),
                };
                assert!(!is_generic_pack_runtime(&req));
            }
        }
        let third_party = crate::operation::model::RuntimeRequirement {
            kind: BOUNDED_PROCESS_RUNTIME_KIND.to_string(),
            key: "workday-extract-v1".to_string(),
            executor_identity: crate::operation::identity::hash_bytes("test", b"exec"),
        };
        assert!(is_generic_pack_runtime(&third_party));
    }

    #[test]
    fn flag_like_and_dot_leading_pack_identifiers_are_rejected() {
        for bad in ["", "-c", "--help", ".hidden", "_underscore", "Upper", "has space"] {
            assert!(!valid_pack_identifier(bad), "expected invalid pack identifier: {bad:?}");
            let req = crate::operation::model::RuntimeRequirement {
                kind: BOUNDED_PROCESS_RUNTIME_KIND.to_string(),
                key: bad.to_string(),
                executor_identity: crate::operation::identity::hash_bytes("test", b"exec"),
            };
            assert!(!is_generic_pack_runtime(&req), "expected non-generic runtime for {bad:?}");
        }
        for good in ["workday-extract-v1", "0op", "acme_inspect.v1"] {
            assert!(valid_pack_identifier(good), "expected valid pack identifier: {good:?}");
        }
    }
}
