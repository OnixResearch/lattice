//! Closed, read-only Mneme epistemic operation runtime (`mneme-read-only-v1`).
//!
//! Translates validated Lattice [`crate::operation::model::InvocationPlan`]
//! records targeting `mneme-read-only-v1` into bounded, zero-write `mneme` CLI
//! invocations (`check`, `playbooks`, `frontier`, `context`). Every argument
//! is validated against strict path-traversal and identifier rules so workflows
//! can query epistemic state and check `docs/architecture.mneme` without
//! invoking an arbitrary shell.

use std::collections::BTreeMap;
use std::path::Path;

pub const MNEME_RUNTIME_KIND: &str = "process";
pub const MNEME_RUNTIME_KEY: &str = "mneme-read-only-v1";

pub const MNEME_CHECK_METHOD: &str = "check";
pub const MNEME_PLAYBOOKS_METHOD: &str = "playbooks";
pub const MNEME_FRONTIER_METHOD: &str = "frontier";
pub const MNEME_CONTEXT_METHOD: &str = "context";

const DEFAULT_ARCH_CONTRACT: &str = "docs/architecture.mneme";
const DEFAULT_VAULT_REL_PATH: &str = ".runtime/dogfood-vault";
const DEFAULT_OPS_SCOPE: &str = "project:mneme-ops";
const DEFAULT_SELF_SCOPE: &str = "project:mneme-self";
const MAX_SCOPE_BYTES: usize = 128;
const MAX_REL_PATH_BYTES: usize = 256;

pub fn uses_runtime(plan: &crate::operation::model::InvocationPlan) -> bool {
    plan.runtime.kind == MNEME_RUNTIME_KIND && plan.runtime.key == MNEME_RUNTIME_KEY
}

fn is_safe_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= MAX_SCOPE_BYTES
        && scope
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.' | b'/'))
}

fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_REL_PATH_BYTES || path.starts_with('/') || path.contains('\\') {
        return false;
    }
    Path::new(path).components().all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn resolve_scope(
    arguments: &BTreeMap<String, serde_json::Value>,
    default_scope: &str,
) -> Result<String, super::Observation> {
    let scope = match arguments.get("scope").and_then(serde_json::Value::as_str) {
        Some(raw) => raw,
        None => default_scope,
    };
    if !is_safe_scope(scope) {
        return Err(super::deterministic("operation Mneme scope is invalid"));
    }
    Ok(scope.to_string())
}

fn resolve_vault_path(
    arguments: &BTreeMap<String, serde_json::Value>,
    target: &BTreeMap<String, serde_json::Value>,
    repository_root: &str,
) -> Result<String, super::Observation> {
    if let Some(vault_root) = target.get("vault_root").and_then(serde_json::Value::as_str) {
        if !Path::new(vault_root).is_absolute() {
            return Err(super::deterministic("operation Mneme vault_root target must be absolute"));
        }
        return Ok(vault_root.to_string());
    }
    let rel = arguments
        .get("vault_rel_path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(DEFAULT_VAULT_REL_PATH);
    if !is_safe_relative_path(rel) {
        return Err(super::deterministic("operation Mneme vault_rel_path is invalid"));
    }
    Ok(Path::new(repository_root).join(rel).to_string_lossy().into_owned())
}

fn resolve_contract_file(
    arguments: &BTreeMap<String, serde_json::Value>,
    repository_root: &str,
) -> Result<String, super::Observation> {
    let rel = arguments.get("file").and_then(serde_json::Value::as_str).unwrap_or(DEFAULT_ARCH_CONTRACT);
    if !is_safe_relative_path(rel) || !rel.ends_with(".mneme") {
        return Err(super::deterministic("operation Mneme contract file path is invalid"));
    }
    Ok(Path::new(repository_root).join(rel).to_string_lossy().into_owned())
}

#[allow(
    unknown_lints,
    ambiguous_params,
    reason = "closed Mneme adapter validates one method identifier, typed arguments, target map, and absolute repo root"
)]
pub fn build_mneme_arguments(
    method: &str,
    arguments: &BTreeMap<String, serde_json::Value>,
    target: &BTreeMap<String, serde_json::Value>,
    repository_root: &str,
) -> Result<Vec<String>, super::Observation> {
    match method {
        MNEME_CHECK_METHOD => {
            let contract_path = resolve_contract_file(arguments, repository_root)?;
            Ok(vec![
                "check".to_string(),
                contract_path,
                "--strict".to_string(),
                "--json".to_string(),
            ])
        }
        MNEME_PLAYBOOKS_METHOD => {
            let vault = resolve_vault_path(arguments, target, repository_root)?;
            let scope = resolve_scope(arguments, DEFAULT_OPS_SCOPE)?;
            Ok(vec![
                "playbook".to_string(),
                "list".to_string(),
                "--workspace".to_string(),
                vault,
                "--scope".to_string(),
                scope,
                "--json".to_string(),
            ])
        }
        MNEME_FRONTIER_METHOD => {
            let vault = resolve_vault_path(arguments, target, repository_root)?;
            let scope = resolve_scope(arguments, DEFAULT_SELF_SCOPE)?;
            Ok(vec![
                "lab".to_string(),
                "frontier".to_string(),
                "--workspace".to_string(),
                vault,
                "--scope".to_string(),
                scope,
                "--json".to_string(),
            ])
        }
        MNEME_CONTEXT_METHOD => {
            let vault = resolve_vault_path(arguments, target, repository_root)?;
            let scope = resolve_scope(arguments, DEFAULT_SELF_SCOPE)?;
            Ok(vec![
                "direction".to_string(),
                "context".to_string(),
                "--workspace".to_string(),
                vault,
                "--scope".to_string(),
                scope,
                "--json".to_string(),
            ])
        }
        _ => Err(super::deterministic("operation Mneme method is unsupported")),
    }
}

pub fn process_request(
    plan: &crate::operation::model::InvocationPlan,
) -> Result<crate::agent_node::ProcessRequest, super::Observation> {
    let repository_root = super::request::repository_root(plan)?;
    let args = build_mneme_arguments(&plan.method, &plan.arguments, &plan.target, &repository_root)?;
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args,
        cwd: Some(repository_root),
        env: BTreeMap::new(),
        stdin: Vec::new(),
        timeout_secs: plan.bounds.timeout_seconds,
        output_limit_bytes: plan.bounds.output_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_read_only_check_and_epistemic_query_commands() {
        let empty = BTreeMap::new();
        let root = "/tmp/mneme-repo";

        let check_args = build_mneme_arguments(MNEME_CHECK_METHOD, &empty, &empty, root).expect("check args");
        assert_eq!(check_args, vec!["check", "/tmp/mneme-repo/docs/architecture.mneme", "--strict", "--json"]);

        let mut args = BTreeMap::new();
        args.insert("scope".to_string(), serde_json::Value::String("project:mneme-ops".to_string()));
        let pb_args = build_mneme_arguments(MNEME_PLAYBOOKS_METHOD, &args, &empty, root).expect("playbooks args");
        assert_eq!(
            pb_args,
            vec![
                "playbook",
                "list",
                "--workspace",
                "/tmp/mneme-repo/.runtime/dogfood-vault",
                "--scope",
                "project:mneme-ops",
                "--json"
            ]
        );

        let frontier_args = build_mneme_arguments(MNEME_FRONTIER_METHOD, &empty, &empty, root).expect("frontier args");
        assert_eq!(frontier_args[0], "lab");
        assert_eq!(frontier_args[1], "frontier");

        let ctx_args = build_mneme_arguments(MNEME_CONTEXT_METHOD, &empty, &empty, root).expect("context args");
        assert_eq!(ctx_args[0], "direction");
        assert_eq!(ctx_args[1], "context");
    }

    #[test]
    fn rejects_path_traversal_bad_scopes_and_unknown_methods() {
        let empty = BTreeMap::new();
        let root = "/tmp/mneme-repo";

        let mut traversal = BTreeMap::new();
        traversal.insert("file".to_string(), serde_json::Value::String("../secret.mneme".to_string()));
        let err = build_mneme_arguments(MNEME_CHECK_METHOD, &traversal, &empty, root).expect_err("traversal rejected");
        assert_eq!(err.class, super::super::ObservationClass::DeterministicFailure);

        let mut bad_scope = BTreeMap::new();
        bad_scope.insert("scope".to_string(), serde_json::Value::String("project:bad;rm -rf".to_string()));
        let err =
            build_mneme_arguments(MNEME_FRONTIER_METHOD, &bad_scope, &empty, root).expect_err("bad scope rejected");
        assert_eq!(err.class, super::super::ObservationClass::DeterministicFailure);

        let err = build_mneme_arguments("mutate", &empty, &empty, root).expect_err("unknown method rejected");
        assert_eq!(err.class, super::super::ObservationClass::DeterministicFailure);
    }
}
