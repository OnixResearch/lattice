//! Pillar #6: Closed-Loop Failed-Run Incident Exporter (`mneme` + `sim`).
//!
//! Deterministically transforms a failed Lattice workflow run into:
//! 1. `mneme_incident`: exact JSON payload wire-compatible with
//!    `kiln-fleet mneme-record-incident --from-chaoscontrol` (`seed`, `invariant`,
//!    `match_pattern`, `scope_glob`, `replacement_hint`, `rationale`) with a
//!    deterministic `incident_blake3` digest.
//! 2. `sim_regression`: deterministic `FailAtNode { node_id, workflow_id,
//!    expected_terminal_status }` fixture so `lattice sim` can permanently replay
//!    the exact failure path.

use serde::Deserialize;
use serde::Serialize;

use super::hash_length_prefixed;
use crate::engine::RunId;
use crate::engine::workflow::NodeConfig;
use crate::store::RunNodeDetailStatus;
use crate::store::Store;

/// Schema identifier for Lattice failed-run incident exports.
pub const RUN_INCIDENT_SCHEMA: &str = "lattice.run-incident.v1";

const SEED_HASH_DOMAIN: &str = "lattice.run-incident.seed.v1";
const INCIDENT_HASH_DOMAIN: &str = "lattice.run-incident.digest.v1";
const FALLBACK_WORKFLOW_REV_DOMAIN: &str = "lattice.workflow-name-fallback.v1";

/// Pure facts describing a failed Lattice workflow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedRunFacts {
    pub run_id: String,
    pub workflow_id: String,
    pub workflow_revision: String,
    pub failed_node_id: String,
    pub failed_node_kind: String,
    pub error_message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_or_pattern: Option<String>,
}

/// Wire-compatible JSON payload accepted directly by
/// `kiln-fleet mneme-record-incident --from-chaoscontrol <FILE>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MnemeIncidentPayload {
    pub seed: u64,
    pub invariant: String,
    pub match_pattern: String,
    pub scope_glob: String,
    pub replacement_hint: String,
    pub rationale: String,
    pub incident_blake3: String,
}

/// Deterministic `lattice sim` fault-injection regression fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "fault")]
pub enum SimRegressionFixture {
    FailAtNode {
        node_id: String,
        workflow_id: String,
        expected_terminal_status: String,
    },
}

/// Combined closed-loop incident export bundle (`lattice.run-incident.v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatticeRunIncidentExport {
    pub schema: String,
    pub run_id: String,
    pub workflow_id: String,
    pub workflow_revision: String,
    pub failed_node_id: String,
    pub failed_node_kind: String,
    pub incident_blake3: String,
    pub mneme_incident: MnemeIncidentPayload,
    pub sim_regression: SimRegressionFixture,
}

/// Pure deterministic builder converting [`FailedRunFacts`] into a
/// [`LatticeRunIncidentExport`] containing both a `mneme` playbook incident and
/// a `sim` `FailAtNode` regression fixture.
pub fn build_run_incident_export(
    input: &FailedRunFacts,
) -> Result<LatticeRunIncidentExport, String> {
    let run_id = require_non_empty("run_id", &input.run_id)?;
    let workflow_id = require_non_empty("workflow_id", &input.workflow_id)?;
    let workflow_revision = require_non_empty("workflow_revision", &input.workflow_revision)?;
    let failed_node_id = require_non_empty("failed_node_id", &input.failed_node_id)?;
    let failed_node_kind = require_non_empty("failed_node_kind", &input.failed_node_kind)?;
    let error_message = require_non_empty("error_message", &input.error_message)?;

    let seed = derive_deterministic_seed(
        run_id,
        workflow_id,
        workflow_revision,
        failed_node_id,
        error_message,
    );
    let workflow_slug = sanitize_slug(workflow_id);
    let node_slug = sanitize_slug(failed_node_id);
    let kind_slug = sanitize_slug(failed_node_kind);

    let invariant = format!(
        "lattice.workflow.{workflow_slug}.node.{node_slug}.{kind_slug}_succeeds"
    );
    let match_pattern = derive_match_pattern(
        input.command_or_pattern.as_deref(),
        error_message,
        failed_node_id,
    );
    let scope_glob = derive_scope_glob(failed_node_kind);
    let replacement_hint = format!(
        "harden node `{failed_node_id}` ({failed_node_kind}) in workflow `{workflow_id}` and gate with `lattice sim` FailAtNode regression"
    );
    let rationale = format!(
        "Lattice run `{run_id}` (workflow `{workflow_id}` rev `{workflow_revision}`) failed at node `{failed_node_id}` ({failed_node_kind}): {error_message}"
    );

    let incident_blake3 = compute_incident_blake3(&IncidentDigestFields {
        seed,
        invariant: &invariant,
        match_pattern: &match_pattern,
        scope_glob: &scope_glob,
        replacement_hint: &replacement_hint,
        rationale: &rationale,
        workflow_id,
        workflow_revision,
        failed_node_id,
    });

    let mneme_incident = MnemeIncidentPayload {
        seed,
        invariant,
        match_pattern,
        scope_glob,
        replacement_hint,
        rationale,
        incident_blake3: incident_blake3.clone(),
    };

    let sim_regression = SimRegressionFixture::FailAtNode {
        node_id: failed_node_id.to_owned(),
        workflow_id: workflow_id.to_owned(),
        expected_terminal_status: "failed".to_owned(),
    };

    Ok(LatticeRunIncidentExport {
        schema: RUN_INCIDENT_SCHEMA.to_owned(),
        run_id: run_id.to_owned(),
        workflow_id: workflow_id.to_owned(),
        workflow_revision: workflow_revision.to_owned(),
        failed_node_id: failed_node_id.to_owned(),
        failed_node_kind: failed_node_kind.to_owned(),
        incident_blake3,
        mneme_incident,
        sim_regression,
    })
}

/// Reads a persisted failed run from Lattice's redb [`Store`] and exports a deterministic
/// [`LatticeRunIncidentExport`].
///
/// Fails closed if `run_id` is malformed, not found in the store, or did not fail.
pub fn export_incident_from_store_run(
    store: &Store,
    run_id: &str,
) -> Result<LatticeRunIncidentExport, String> {
    let trimmed = run_id.trim();
    if trimmed.is_empty() {
        return Err("run_id must not be empty".to_owned());
    }
    let numeric = trimmed
        .strip_prefix("run:")
        .or_else(|| trimmed.strip_prefix("run-"))
        .unwrap_or(trimmed);
    let parsed_id: u64 = numeric
        .parse()
        .map_err(|_| format!("invalid Lattice run_id `{trimmed}`: expected unsigned integer"))?;

    let record = store
        .load_run(RunId(parsed_id))
        .map_err(|error| format!("failed loading run `{parsed_id}` from store: {error}"))?
        .ok_or_else(|| format!("run `{parsed_id}` not found in store"))?;

    let details = store
        .load_run_details(RunId(parsed_id))
        .map_err(|error| format!("failed loading run details for `{parsed_id}`: {error}"))?;

    let failed_node = details.as_ref().and_then(|detail_record| {
        detail_record
            .nodes
            .iter()
            .filter(|node| node.status == RunNodeDetailStatus::Failed)
            .min_by_key(|node| node.node_id.0)
    });

    if record.failures == 0 && failed_node.is_none() {
        return Err(format!(
            "run `{parsed_id}` (workflow `{}`) did not fail; refusing to export incident",
            record.workflow_name
        ));
    }

    let workflow = store
        .load_workflow(&record.workflow_name)
        .map_err(|error| {
            format!(
                "failed loading workflow `{}` from store: {error}",
                record.workflow_name
            )
        })?;

    let workflow_revision = match &workflow {
        Some(wf) => crate::orchestration::workflow_revision(wf)
            .map(|rev| rev.content_hash.as_str().to_owned())
            .unwrap_or_else(|_| fallback_workflow_revision(&record.workflow_name)),
        None => fallback_workflow_revision(&record.workflow_name),
    };

    let (failed_node_id, failed_node_kind, error_message, command_or_pattern) = match failed_node {
        Some(node) => {
            let node_id_label = if node.node_label.trim().is_empty() || node.node_label.trim() == "?" {
                format!("node_{}", node.node_id.0)
            } else {
                node.node_label.trim().to_owned()
            };
            let node_config = workflow
                .as_ref()
                .and_then(|wf| wf.configs.get(&node.node_id.0));
            let kind = node_config
                .map(|cfg| cfg.kind_label().to_owned())
                .unwrap_or_else(|| "Unknown".to_owned());
            let command_or_pattern = node_config.and_then(extract_pattern_from_node_config);
            let err_msg = node
                .error
                .as_deref()
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .unwrap_or("node failed without error message")
                .to_owned();
            (node_id_label, kind, err_msg, command_or_pattern)
        }
        None => (
            "unknown_node".to_owned(),
            "Unknown".to_owned(),
            format!(
                "run `{parsed_id}` recorded {} failure(s) without per-node detail records",
                record.failures
            ),
            None,
        ),
    };

    let facts = FailedRunFacts {
        run_id: parsed_id.to_string(),
        workflow_id: record.workflow_name,
        workflow_revision,
        failed_node_id,
        failed_node_kind,
        error_message,
        command_or_pattern,
    };
    build_run_incident_export(&facts)
}

fn require_non_empty<'a>(field: &str, value: &'a str) -> Result<&'a str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("field `{field}` must not be empty"));
    }
    Ok(trimmed)
}

fn sanitize_slug(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !slug.is_empty() {
            slug.push('_');
            prev_underscore = true;
        }
    }
    while slug.ends_with('_') {
        slug.pop();
    }
    if slug.is_empty() {
        "unnamed".to_owned()
    } else {
        slug
    }
}

fn derive_deterministic_seed(
    run_id: &str,
    workflow_id: &str,
    workflow_revision: &str,
    failed_node_id: &str,
    error_message: &str,
) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hash_length_prefixed(&mut hasher, SEED_HASH_DOMAIN.as_bytes());
    hash_length_prefixed(&mut hasher, run_id.as_bytes());
    hash_length_prefixed(&mut hasher, workflow_id.as_bytes());
    hash_length_prefixed(&mut hasher, workflow_revision.as_bytes());
    hash_length_prefixed(&mut hasher, failed_node_id.as_bytes());
    hash_length_prefixed(&mut hasher, error_message.as_bytes());
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

fn derive_match_pattern(
    command_or_pattern: Option<&str>,
    error_message: &str,
    failed_node_id: &str,
) -> String {
    if let Some(raw) = command_or_pattern {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.lines().next().unwrap_or(trimmed).trim().to_owned();
        }
    }
    let first_line = error_message.lines().next().unwrap_or(error_message).trim();
    if !first_line.is_empty() {
        first_line.chars().take(120).collect()
    } else {
        failed_node_id.to_owned()
    }
}

fn derive_scope_glob(failed_node_kind: &str) -> String {
    match failed_node_kind.to_ascii_lowercase().as_str() {
        "shell" | "operation" | "subworkflow" | "condition" | "merge" | "approval" => {
            "workflows/**/*.ncl".to_owned()
        }
        "http" | "file" | "image input" | "agent" => "workflows/*.ncl".to_owned(),
        _ => "**/*.ncl".to_owned(),
    }
}

struct IncidentDigestFields<'a> {
    seed: u64,
    invariant: &'a str,
    match_pattern: &'a str,
    scope_glob: &'a str,
    replacement_hint: &'a str,
    rationale: &'a str,
    workflow_id: &'a str,
    workflow_revision: &'a str,
    failed_node_id: &'a str,
}

fn compute_incident_blake3(fields: &IncidentDigestFields<'_>) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_length_prefixed(&mut hasher, INCIDENT_HASH_DOMAIN.as_bytes());
    hasher.update(&fields.seed.to_le_bytes());
    hash_length_prefixed(&mut hasher, fields.invariant.as_bytes());
    hash_length_prefixed(&mut hasher, fields.match_pattern.as_bytes());
    hash_length_prefixed(&mut hasher, fields.scope_glob.as_bytes());
    hash_length_prefixed(&mut hasher, fields.replacement_hint.as_bytes());
    hash_length_prefixed(&mut hasher, fields.rationale.as_bytes());
    hash_length_prefixed(&mut hasher, fields.workflow_id.as_bytes());
    hash_length_prefixed(&mut hasher, fields.workflow_revision.as_bytes());
    hash_length_prefixed(&mut hasher, fields.failed_node_id.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn fallback_workflow_revision(workflow_name: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_length_prefixed(&mut hasher, FALLBACK_WORKFLOW_REV_DOMAIN.as_bytes());
    hash_length_prefixed(&mut hasher, workflow_name.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn extract_pattern_from_node_config(config: &NodeConfig) -> Option<String> {
    match config {
        NodeConfig::Shell { command, .. } => {
            let trimmed = command.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        NodeConfig::Http { method, url, .. } => Some(format!("{} {}", method.trim(), url.trim())),
        NodeConfig::File { path, .. } | NodeConfig::ImageInput { path, .. } => {
            let trimmed = path.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        NodeConfig::Operation(plan) => Some(format!("{}.{}", plan.type_id, plan.method)),
        NodeConfig::OperationPack(pack_config) => Some(format!("{}.{}", pack_config.instance_id, pack_config.method)),
        NodeConfig::Agent(_)
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_)
        | NodeConfig::Approval(_) => None,
    }
}
