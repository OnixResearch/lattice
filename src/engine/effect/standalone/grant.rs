//! Deterministic construction and rendering of standalone effect authority profiles.
//!
//! Pure helpers here accept explicit observed time and root bindings without ambient I/O or clocks.

use std::collections::BTreeMap;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use super::core;
use crate::config::AppConfig;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::Workflow;

pub const DEFAULT_TTL: &str = "24h";

const MILLIS_PER_SECOND: u64 = 1_000;
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const SECONDS_PER_WEEK: u64 = 604_800;

/// Parse a positive grant lifetime (`<N>`, `<N>ms`, `<N>s`, `<N>m`, `<N>h`, `<N>d`, `<N>w`)
/// into milliseconds, rejecting zero, negative, non-numeric, unknown-unit, or overflowing values.
pub fn parse_ttl_millis(raw: &str) -> Result<u64, String> {
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err(format!("invalid --ttl `{raw}`: expected positive duration (e.g. 30m, 24h, 30d, or seconds)"));
    }
    let (digits, unit_multiplier_ms) = if let Some(prefix) = raw.strip_suffix("ms") {
        (prefix, 1_u64)
    } else if let Some(prefix) = raw.strip_suffix('s') {
        (prefix, MILLIS_PER_SECOND)
    } else if let Some(prefix) = raw.strip_suffix('m') {
        (prefix, SECONDS_PER_MINUTE * MILLIS_PER_SECOND)
    } else if let Some(prefix) = raw.strip_suffix('h') {
        (prefix, SECONDS_PER_HOUR * MILLIS_PER_SECOND)
    } else if let Some(prefix) = raw.strip_suffix('d') {
        (prefix, SECONDS_PER_DAY * MILLIS_PER_SECOND)
    } else if let Some(prefix) = raw.strip_suffix('w') {
        (prefix, SECONDS_PER_WEEK * MILLIS_PER_SECOND)
    } else {
        (raw, MILLIS_PER_SECOND)
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("invalid --ttl `{raw}`: expected positive duration (e.g. 30m, 24h, 30d, or seconds)"));
    }
    let count: u64 = digits.parse().map_err(|_| format!("invalid --ttl `{raw}`: duration exceeds supported range"))?;
    let ttl_ms = count
        .checked_mul(unit_multiplier_ms)
        .ok_or_else(|| format!("invalid --ttl `{raw}`: duration exceeds supported range"))?;
    if ttl_ms == 0 {
        return Err(format!("invalid --ttl `{raw}`: duration must be greater than zero"));
    }
    Ok(ttl_ms)
}

/// Parse one `--root NAME=ABS_PATH` binding without touching the filesystem.
pub fn parse_root_binding_entry(entry: &str) -> Result<(String, PathBuf), String> {
    let Some((name, raw_path)) = entry.split_once('=') else {
        return Err(format!("invalid --root `{entry}`: expected NAME=ABS_PATH"));
    };
    if name.is_empty()
        || name.len() > core::MAX_ROOT_ID_BYTES
        || name.contains('\0')
        || name.contains('/')
        || name.contains('\\')
    {
        return Err(format!(
            "invalid --root name `{name}`: must be a non-empty root identifier without path separators (max {} bytes)",
            core::MAX_ROOT_ID_BYTES
        ));
    }
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err(format!("invalid --root path for `{name}`: path must be non-empty"));
    }
    let path = PathBuf::from(raw_path);
    if !path.is_absolute() || path.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(format!("invalid --root path `{raw_path}` for `{name}`: must be an absolute path without `..`"));
    }
    Ok((name.to_owned(), path))
}

/// Collect every named root referenced by `file` nodes in `workflow` alongside node labels.
pub fn required_file_roots(workflow: &Workflow) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut required: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in workflow.graph.nodes() {
        if let Some(NodeConfig::File { allowed_roots, .. }) = workflow.node_config(node.id) {
            if allowed_roots.is_empty() {
                return Err(format!(
                    "file node '{}' (id={}) declares no allowed_roots; standalone authority requires an explicit named root",
                    node.label, node.id.0
                ));
            }
            let descriptor = format!("'{}' (id={})", node.label, node.id.0);
            for root_id in allowed_roots {
                required.entry(root_id.clone()).or_default().push(descriptor.clone());
            }
        }
    }
    Ok(required)
}

/// Build and locally verify an admissible standalone authority profile for `workflow`.
pub fn build_profile(
    workflow: &Workflow,
    roots: BTreeMap<String, PathBuf>,
    now_ms: u64,
    ttl_ms: u64,
) -> Result<core::Profile, String> {
    if ttl_ms == 0 {
        return Err("invalid --ttl: duration must be greater than zero".to_owned());
    }
    let expires_at_unix_ms = now_ms
        .checked_add(ttl_ms)
        .ok_or_else(|| "authority profile expiry overflowed u64 unix milliseconds".to_owned())?;
    if roots.len() > core::MAX_PROFILE_ROOTS {
        return Err(format!(
            "too many --root bindings ({}); standalone authority supports at most {}",
            roots.len(),
            core::MAX_PROFILE_ROOTS
        ));
    }
    for (name, path) in &roots {
        if name.is_empty() || name.len() > core::MAX_ROOT_ID_BYTES {
            return Err(format!("invalid --root name `{name}`"));
        }
        if !path.is_absolute() || path.to_str().is_none() {
            return Err(format!("invalid --root path for `{name}`: must be an absolute UTF-8 path"));
        }
    }
    validate_required_file_roots(workflow, &roots)?;
    let inspection = super::inspect_workflow(workflow).map_err(|error| format!("{error:?}"))?;
    if inspection.grants.is_empty() {
        return Err(format!(
            "workflow '{}' has no effect nodes requiring standalone authority grants",
            workflow.meta.name
        ));
    }
    let profile = core::Profile {
        schema: inspection.schema,
        workflow_revision: inspection.workflow_revision,
        machine_identity: inspection.machine_identity,
        policy_ref: inspection.policy_ref,
        expires_at_unix_ms,
        grants: inspection.grants,
        roots,
    };
    core::admit(profile.clone(), now_ms).map_err(|error| format!("constructed profile is not admissible: {error}"))?;
    Ok(profile)
}

fn validate_required_file_roots(workflow: &Workflow, roots: &BTreeMap<String, PathBuf>) -> Result<(), String> {
    let required = required_file_roots(workflow)?;
    let missing: Vec<String> = required
        .into_iter()
        .filter(|(root_id, _)| !roots.contains_key(root_id))
        .map(|(root_id, nodes)| {
            format!("'{root_id}' (referenced by {}; pass --root {root_id}=/ABS/PATH)", nodes.join(", "))
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing required --root binding(s) for workflow file node(s): {}", missing.join("; ")));
    }
    Ok(())
}

/// Render a standalone authority profile as pretty JSON.
pub fn render_profile_json(profile: &core::Profile) -> Result<String, String> {
    serde_json::to_string_pretty(profile)
        .map_err(|error| format!("failed to serialize authority profile as JSON: {error}"))
}

/// Render a standalone authority profile as a self-contained Nickel record.
pub fn render_profile_nickel(profile: &core::Profile) -> Result<String, String> {
    crate::nickel::render_value(profile)
        .map_err(|error| format!("failed to render authority profile as Nickel: {error}"))
}

/// Render a ready-to-use Lattice `config.ncl` pointing `data_dir` at `abs_data_dir`
/// and `effect_authority` at `abs_authority_path`.
pub fn render_config_nickel(
    app_config: &AppConfig,
    abs_data_dir: &Path,
    abs_authority_path: &Path,
) -> Result<String, String> {
    if !abs_data_dir.is_absolute() {
        return Err("data_dir must be an absolute path when writing config".to_owned());
    }
    if !abs_authority_path.is_absolute() {
        return Err("effect_authority must be an absolute path when writing config".to_owned());
    }
    let data_dir = abs_data_dir.to_str().ok_or_else(|| "data_dir is not valid UTF-8".to_owned())?;
    let authority = abs_authority_path.to_str().ok_or_else(|| "effect_authority path is not valid UTF-8".to_owned())?;

    let mut object = serde_json::Map::new();
    object.insert("data_dir".to_owned(), serde_json::Value::String(data_dir.to_owned()));
    object.insert("effect_authority".to_owned(), serde_json::Value::String(authority.to_owned()));
    object.insert("default_timeout_secs".to_owned(), serde_json::Value::from(app_config.default_timeout_secs));
    object.insert("shell".to_owned(), serde_json::Value::String(app_config.shell.clone()));
    object.insert("max_parallelism".to_owned(), serde_json::Value::from(app_config.max_parallelism));
    if !app_config.resource_lanes.is_empty() {
        let lanes = serde_json::to_value(&app_config.resource_lanes)
            .map_err(|error| format!("failed to serialize resource_lanes: {error}"))?;
        object.insert("resource_lanes".to_owned(), lanes);
    }
    if !app_config.credential_providers.is_empty() {
        let providers = serde_json::to_value(&app_config.credential_providers)
            .map_err(|error| format!("failed to serialize credential_providers: {error}"))?;
        object.insert("credential_providers".to_owned(), providers);
    }
    if !app_config.credential_hosts.is_empty() {
        let hosts = serde_json::to_value(&app_config.credential_hosts)
            .map_err(|error| format!("failed to serialize credential_hosts: {error}"))?;
        object.insert("credential_hosts".to_owned(), hosts);
    }
    crate::nickel::render_value(&serde_json::Value::Object(object))
        .map_err(|error| format!("failed to render Lattice config as Nickel: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::workflow::WorkflowTimestamp;
    use crate::file_node::FileOperationKind;

    const SAMPLE_NOW_MS: u64 = 1_750_000_000_000;

    #[test]
    fn parse_ttl_millis_supports_units_and_rejects_invalid_values() {
        assert_eq!(parse_ttl_millis("1"), Ok(1_000));
        assert_eq!(parse_ttl_millis("3600"), Ok(3_600_000));
        assert_eq!(parse_ttl_millis("250ms"), Ok(250));
        assert_eq!(parse_ttl_millis("45s"), Ok(45_000));
        assert_eq!(parse_ttl_millis("30m"), Ok(1_800_000));
        assert_eq!(parse_ttl_millis("24h"), Ok(86_400_000));
        assert_eq!(parse_ttl_millis("30d"), Ok(2_592_000_000));
        assert_eq!(parse_ttl_millis("1w"), Ok(604_800_000));

        for bad in [
            "",
            " ",
            "0",
            "0s",
            "0m",
            "0h",
            "0d",
            "0ms",
            "-1",
            "-5m",
            "1.5h",
            "10y",
            "h",
            "999999999999999999d",
        ] {
            assert!(parse_ttl_millis(bad).is_err(), "expected `{bad}` to be rejected");
        }
    }

    #[test]
    fn parse_root_binding_entry_validates_name_and_path() {
        let (name, path) = parse_root_binding_entry("workspace=/tmp/example").expect("valid binding");
        assert_eq!(name, "workspace");
        assert_eq!(path, PathBuf::from("/tmp/example"));

        for bad in [
            "missing-equals",
            "=/tmp/example",
            "bad/name=/tmp/example",
            "bad\\name=/tmp/example",
            "workspace=",
            "workspace=relative/path",
            "workspace=/tmp/../etc",
        ] {
            assert!(parse_root_binding_entry(bad).is_err(), "expected `{bad}` to be rejected");
        }
        let oversized_name = format!("{}=/tmp", "a".repeat(core::MAX_ROOT_ID_BYTES + 1));
        assert!(parse_root_binding_entry(&oversized_name).is_err());
    }

    #[test]
    fn build_profile_binds_exact_identities_and_roundtrips_through_nickel() {
        let mut workflow = Workflow::new("grant-unit-test", WorkflowTimestamp::epoch());
        workflow.add_shell_node("echo", "echo ok");
        let file_node = workflow.add_file_node("read-report", FileOperationKind::Read, "report.txt");
        workflow.set_node_config(file_node, NodeConfig::File {
            operation: FileOperationKind::Read,
            path: "report.txt".to_owned(),
            content: None,
            overwrite: false,
            allowed_roots: vec!["workspace".to_owned()],
        });

        let missing = build_profile(&workflow, BTreeMap::new(), SAMPLE_NOW_MS, 60_000)
            .expect_err("missing allowed_roots alias must fail closed");
        assert!(missing.contains("workspace"), "error must name missing root: {missing}");

        let roots = BTreeMap::from([("workspace".to_owned(), PathBuf::from("/tmp/workspace"))]);
        let profile = build_profile(&workflow, roots, SAMPLE_NOW_MS, 3_600_000).expect("valid profile builds");
        assert_eq!(profile.expires_at_unix_ms, SAMPLE_NOW_MS + 3_600_000);
        assert_eq!(profile.grants.len(), 2);

        let nickel = render_profile_nickel(&profile).expect("profile renders as Nickel");
        let evaluated = crate::nickel::evaluate_source(&nickel).expect("rendered Nickel evaluates");
        let decoded: core::Profile = serde_json::from_value(evaluated).expect("evaluated Nickel decodes to Profile");
        assert_eq!(decoded, profile);
        assert!(core::admit(decoded, SAMPLE_NOW_MS).is_ok());
    }

    #[test]
    fn build_profile_rejects_expiry_overflow() {
        let mut workflow = Workflow::new("overflow-test", WorkflowTimestamp::epoch());
        workflow.add_shell_node("echo", "echo ok");
        assert!(build_profile(&workflow, BTreeMap::new(), u64::MAX - 10, 100).is_err());
    }
}
