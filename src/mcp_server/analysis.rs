//! Pure, zero-I/O workflow check, default static lint/plan/simulation hooks,
//! and authority audit analysis for `lattice mcp`.
//!
//! All collections use deterministic `BTreeMap`/`BTreeSet` ordering so results
//! are byte-stable across runs.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::VecDeque;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::control_flow::MergePolicy;
use crate::engine::effect::standalone;
use crate::engine::workflow::Node;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;
use crate::file_node::FileOperationKind;
use crate::orchestration;
use crate::workflow_validation;
use crate::workflow_validation::DiagnosticSeverity;

/// Default maximum branch scenarios explored in `AllBranches` simulation mode.
pub const DEFAULT_MAX_SIM_SCENARIOS: usize = 256;
/// Hard ceiling on branch scenarios explored in a single simulation call.
pub const MAX_SIM_SCENARIOS_CAP: usize = 1_024;
/// Milliseconds per second conversion factor.
const MILLIS_PER_SECOND: u64 = 1_000;
/// Fallback estimated execution bound (ms) for non-shell/http active nodes.
const DEFAULT_ACTIVE_NODE_ESTIMATE_MS: u64 = 60_000;

/// Simulation mode requested by `lattice_simulate_branches`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulationModeKind {
    AllBranches,
    FailAt,
}

/// Parameters passed to the pluggable simulation hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulationRequest {
    pub mode: SimulationModeKind,
    pub fail_node_id: Option<String>,
    pub max_scenarios: usize,
}

impl SimulationRequest {
    #[must_use]
    pub fn all_branches(max_scenarios: usize) -> Self {
        Self {
            mode: SimulationModeKind::AllBranches,
            fail_node_id: None,
            max_scenarios: max_scenarios.clamp(1, MAX_SIM_SCENARIOS_CAP),
        }
    }

    #[must_use]
    pub fn fail_at(node_id: impl Into<String>, max_scenarios: usize) -> Self {
        Self {
            mode: SimulationModeKind::FailAt,
            fail_node_id: Some(node_id.into()),
            max_scenarios: max_scenarios.clamp(1, MAX_SIM_SCENARIOS_CAP),
        }
    }
}

/// Pluggable static-analysis hooks invoked by `lattice mcp`.
///
/// Defaults provide complete standalone behavior using `workflow_validation`
/// and pure graph/control-flow analysis, while allowing callers (such as
/// `lattice mcp` in `main.rs`) to wire in `shift_left::{lint_workflow,
/// explain_workflow_plan, simulate_workflow}` in three lines.
#[derive(Debug, Clone, Copy)]
pub struct McpAnalysisHooks {
    pub lint_hook: fn(&Workflow, bool) -> Result<Value, String>,
    pub sim_hook: fn(&Workflow, &SimulationRequest) -> Result<Value, String>,
    pub plan_hook: fn(&Workflow) -> Result<Value, String>,
}

impl Default for McpAnalysisHooks {
    fn default() -> Self {
        Self {
            lint_hook: default_lint_hook,
            sim_hook: default_sim_hook,
            plan_hook: default_plan_hook,
        }
    }
}

/// Structured diagnostic entry returned by `lattice_check_workflow` and `lattice_lint_workflow`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct StructuredDiagnostic {
    pub severity: String,
    pub code: String,
    pub node_id: Option<u64>,
    pub port_id: Option<u64>,
    pub message: String,
}

/// Output payload for `lattice_check_workflow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowCheckReport {
    pub schema: &'static str,
    pub valid: bool,
    pub workflow_name: String,
    pub workflow_revision: Option<String>,
    pub node_count: usize,
    pub edge_count: usize,
    pub fatal_count: usize,
    pub warning_count: usize,
    pub diagnostics: Vec<StructuredDiagnostic>,
}

/// Output payload for default `lattice_lint_workflow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct DefaultLintReport {
    schema: &'static str,
    ok: bool,
    strict: bool,
    workflow_name: String,
    workflow_revision: Option<String>,
    fatal_count: usize,
    warning_count: usize,
    diagnostics: Vec<StructuredDiagnostic>,
}

/// Output payload for default `lattice_explain_plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct DefaultPlanReport {
    schema: &'static str,
    workflow_name: String,
    workflow_revision: Option<String>,
    node_count: usize,
    edge_count: usize,
    waves: Vec<Vec<String>>,
    critical_path_nodes: Vec<String>,
    estimated_max_timeout_ms: u64,
    required_authorities: BTreeMap<String, Vec<String>>,
}

/// One deterministic branch simulation scenario trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SimulationTrace {
    scenario_id: usize,
    branch_choices: BTreeMap<String, String>,
    status: &'static str,
    executed_nodes: Vec<String>,
    skipped_nodes: Vec<String>,
    failed_nodes: Vec<String>,
    deadlocked_nodes: Vec<String>,
}

/// Output payload for default `lattice_simulate_branches`.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct DefaultSimulationReport {
    schema: &'static str,
    workflow_name: String,
    workflow_revision: Option<String>,
    mode: SimulationModeKind,
    fail_node_id: Option<String>,
    scenarios_run: usize,
    completed_scenarios: usize,
    deadlocked_scenarios: usize,
    failed_scenarios: usize,
    branches_covered: usize,
    total_branches: usize,
    branch_coverage_pct: f64,
    traces: Vec<SimulationTrace>,
}

/// Per-node authority requirement entry for `lattice_authority_audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeAuthoritySummary {
    pub node_id: u64,
    pub label: String,
    pub kind: String,
    pub categories: Vec<String>,
    pub abilities: Vec<String>,
    pub credentials: Vec<String>,
    pub allowed_roots: Vec<String>,
}

/// Standalone Choregraph grant descriptor surfaced in `lattice_authority_audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StandaloneGrantSummary {
    pub node_id: u64,
    pub operation: String,
    pub resource: String,
    pub ability: String,
}

/// Output payload for `lattice_authority_audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthorityAuditReport {
    pub schema: &'static str,
    pub workflow_name: String,
    pub workflow_revision: Option<String>,
    pub machine_identity: Option<String>,
    pub policy_ref: Option<String>,
    pub required_authorities: Vec<String>,
    pub required_abilities: Vec<String>,
    pub granted_authorities: Option<Vec<String>>,
    pub missing_authorities: Vec<String>,
    pub excess_authorities: Vec<String>,
    pub authorized: bool,
    pub per_node: BTreeMap<String, NodeAuthoritySummary>,
    pub standalone_grants: Vec<StandaloneGrantSummary>,
}

/// Compute canonical `blake3:<hex>` workflow revision when representable.
#[must_use]
pub fn compute_workflow_revision(workflow: &Workflow) -> Option<String> {
    orchestration::workflow_revision(workflow)
        .ok()
        .map(|revision| format!("blake3:{}", revision.content_hash))
}

/// Validate a parsed `Workflow` via `workflow_validation::validate_workflow`.
#[must_use]
pub fn check_workflow(workflow: &Workflow) -> WorkflowCheckReport {
    let raw_diagnostics = workflow_validation::validate_workflow(workflow);
    let valid = !workflow_validation::has_fatal_diagnostics(&raw_diagnostics);
    let diagnostics = convert_validation_diagnostics(&raw_diagnostics, false);
    let (fatal_count, warning_count) = count_severities(&diagnostics);

    WorkflowCheckReport {
        schema: "lattice.check.v1",
        valid,
        workflow_name: workflow.meta.name.clone(),
        workflow_revision: compute_workflow_revision(workflow),
        node_count: workflow.graph.node_count(),
        edge_count: workflow.graph.edge_count(),
        fatal_count,
        warning_count,
        diagnostics,
    }
}

/// Default `lint_hook` implementation combining `workflow_validation` with
/// deterministic static checks for deadlocks, shell injection hazards,
/// unbounded timeouts, and dead branches/orphan nodes.
pub fn default_lint_hook(workflow: &Workflow, strict: bool) -> Result<Value, String> {
    let raw_diagnostics = workflow_validation::validate_workflow(workflow);
    let mut diagnostics = convert_validation_diagnostics(&raw_diagnostics, strict);

    check_condition_merge_all_deadlocks(workflow, &mut diagnostics);
    check_shell_and_timeout_hazards(workflow, strict, &mut diagnostics);
    check_dead_branches_and_orphans(workflow, strict, &mut diagnostics);

    diagnostics.sort();
    diagnostics.dedup();
    let (fatal_count, warning_count) = count_severities(&diagnostics);

    let report = DefaultLintReport {
        schema: "lattice.lint.v1",
        ok: fatal_count == 0,
        strict,
        workflow_name: workflow.meta.name.clone(),
        workflow_revision: compute_workflow_revision(workflow),
        fatal_count,
        warning_count,
        diagnostics,
    };
    serde_json::to_value(report).map_err(|error| format!("failed to serialize lint report: {error}"))
}

/// Default `plan_hook` implementation computing deterministic topological
/// execution waves, critical path, worst-case timeout bound, and per-node
/// required authorities.
pub fn default_plan_hook(workflow: &Workflow) -> Result<Value, String> {
    let waves_ids = topological_waves(workflow)?;
    let waves = waves_ids
        .iter()
        .map(|wave| wave.iter().map(|node_id| node_display_key(workflow, *node_id)).collect::<Vec<_>>())
        .collect::<Vec<_>>();

    let (critical_path_ids, estimated_max_timeout_ms) = compute_critical_path(workflow, &waves_ids);
    let critical_path_nodes =
        critical_path_ids.iter().map(|node_id| node_display_key(workflow, *node_id)).collect::<Vec<_>>();

    let mut required_authorities = BTreeMap::new();
    for node in workflow.graph.nodes() {
        let summary = summarize_node_authorities(workflow, node);
        let mut authorities = BTreeSet::new();
        for category in &summary.categories {
            if category != "credentials" {
                authorities.insert(category.clone());
            }
        }
        for credential in &summary.credentials {
            authorities.insert(format!("credential:{credential}"));
        }
        required_authorities.insert(node_display_key(workflow, node.id), authorities.into_iter().collect());
    }

    let existing_pairs: BTreeSet<(NodeId, NodeId)> = workflow
        .graph
        .edges()
        .iter()
        .filter_map(|edge| Some((workflow.graph.port_owner(edge.source)?, workflow.graph.port_owner(edge.target)?)))
        .chain(workflow.control_dependencies.iter().map(|&(src, dst)| (NodeId(src), NodeId(dst))))
        .collect();
    let implicit_only_count = operation_pack_binding_edges(workflow)
        .into_iter()
        .map(|(src, _, dst)| (src, dst))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|pair| !existing_pairs.contains(pair))
        .count();

    let report = DefaultPlanReport {
        schema: "lattice.plan.v1",
        workflow_name: workflow.meta.name.clone(),
        workflow_revision: compute_workflow_revision(workflow),
        node_count: workflow.graph.node_count(),
        edge_count: workflow
            .graph
            .edge_count()
            .saturating_add(workflow.control_dependencies.len())
            .saturating_add(implicit_only_count),
        waves,
        critical_path_nodes,
        estimated_max_timeout_ms,
        required_authorities,
    };
    serde_json::to_value(report).map_err(|error| format!("failed to serialize plan report: {error}"))
}

/// Default `sim_hook` implementation performing pure zero-I/O deterministic
/// branch enumeration and deadlock/failure propagation.
pub fn default_sim_hook(workflow: &Workflow, request: &SimulationRequest) -> Result<Value, String> {
    let waves = topological_waves(workflow)?;
    let topo_order: Vec<NodeId> = waves.into_iter().flatten().collect();

    let fail_target = match request.mode {
        SimulationModeKind::AllBranches => None,
        SimulationModeKind::FailAt => {
            let requested = request
                .fail_node_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "`fail_node_id` is required when `mode` is \"fail_at\"".to_owned())?;
            let resolved = resolve_node_identifier(workflow, requested)
                .ok_or_else(|| format!("unknown `fail_node_id`: {requested}"))?;
            Some(resolved)
        }
    };

    let condition_arms = collect_condition_arms(workflow, &topo_order);
    let total_branches: usize = condition_arms.iter().map(|(_, arms)| arms.len()).sum();
    let max_scenarios = request.max_scenarios.clamp(1, MAX_SIM_SCENARIOS_CAP);
    let combinations = enumerate_branch_combinations(&condition_arms, max_scenarios);

    let mut traces = Vec::with_capacity(combinations.len());
    let mut completed_scenarios: usize = 0;
    let mut deadlocked_scenarios: usize = 0;
    let mut failed_scenarios: usize = 0;
    let mut covered_branches: BTreeSet<(u64, String)> = BTreeSet::new();

    for (scenario_id, choice_vec) in combinations.iter().enumerate() {
        let trace = simulate_one_scenario(
            workflow,
            &topo_order,
            &condition_arms,
            choice_vec,
            fail_target,
            scenario_id,
            &mut covered_branches,
        );
        match trace.status {
            "completed" => completed_scenarios = completed_scenarios.saturating_add(1),
            "deadlocked" => deadlocked_scenarios = deadlocked_scenarios.saturating_add(1),
            _ => failed_scenarios = failed_scenarios.saturating_add(1),
        }
        traces.push(trace);
    }

    let branches_covered = covered_branches.len();
    let branch_coverage_pct = if total_branches == 0 {
        100.0
    } else {
        let ratio = (branches_covered as f64) / (total_branches as f64);
        (ratio * 10000.0).round() / 100.0
    };

    let report = DefaultSimulationReport {
        schema: "lattice.sim.v1",
        workflow_name: workflow.meta.name.clone(),
        workflow_revision: compute_workflow_revision(workflow),
        mode: request.mode,
        fail_node_id: request.fail_node_id.clone(),
        scenarios_run: traces.len(),
        completed_scenarios,
        deadlocked_scenarios,
        failed_scenarios,
        branches_covered,
        total_branches,
        branch_coverage_pct,
        traces,
    };
    serde_json::to_value(report).map_err(|error| format!("failed to serialize simulation report: {error}"))
}

/// Inspect all required workflow authorities (shell, http, file, agent,
/// credentials) and compare against optional granted authorities.
#[must_use]
pub fn audit_workflow_authorities(workflow: &Workflow, granted_authorities: Option<&[String]>) -> AuthorityAuditReport {
    let mut per_node = BTreeMap::new();
    let mut required_authorities = BTreeSet::new();
    let mut required_abilities = BTreeSet::new();

    for node in workflow.graph.nodes() {
        let summary = summarize_node_authorities(workflow, node);
        for category in &summary.categories {
            if category != "credentials" {
                required_authorities.insert(category.clone());
            }
        }
        for ability in &summary.abilities {
            required_abilities.insert(ability.clone());
        }
        for credential in &summary.credentials {
            required_authorities.insert(format!("credential:{credential}"));
        }
        per_node.insert(node_display_key(workflow, node.id), summary);
    }

    let inspection = standalone::inspect_workflow(workflow).ok();
    let workflow_revision = inspection
        .as_ref()
        .map(|item| item.workflow_revision.clone())
        .or_else(|| compute_workflow_revision(workflow));
    let machine_identity = inspection.as_ref().map(|item| item.machine_identity.clone());
    let policy_ref = inspection.as_ref().map(|item| item.policy_ref.clone());
    let standalone_grants = inspection
        .map(|item| {
            let mut grants = item
                .grants
                .into_iter()
                .map(|grant| StandaloneGrantSummary {
                    node_id: grant.node_id,
                    operation: grant.operation,
                    resource: grant.resource,
                    ability: grant.ability,
                })
                .collect::<Vec<_>>();
            grants.sort_by(|left, right| {
                left.node_id
                    .cmp(&right.node_id)
                    .then_with(|| left.operation.cmp(&right.operation))
                    .then_with(|| left.ability.cmp(&right.ability))
            });
            grants
        })
        .unwrap_or_default();

    let normalized_granted: Option<BTreeSet<String>> = granted_authorities
        .map(|list| list.iter().map(|entry| entry.trim().to_owned()).filter(|entry| !entry.is_empty()).collect());

    let (missing_authorities, excess_authorities) =
        compare_authorities(&required_authorities, &required_abilities, normalized_granted.as_ref());
    let authorized = missing_authorities.is_empty();

    AuthorityAuditReport {
        schema: "lattice.authority-audit.v1",
        workflow_name: workflow.meta.name.clone(),
        workflow_revision,
        machine_identity,
        policy_ref,
        required_authorities: required_authorities.into_iter().collect(),
        required_abilities: required_abilities.into_iter().collect(),
        granted_authorities: normalized_granted.map(|set| set.into_iter().collect()),
        missing_authorities,
        excess_authorities,
        authorized,
        per_node,
        standalone_grants,
    }
}

fn compare_authorities(
    required_authorities: &BTreeSet<String>,
    required_abilities: &BTreeSet<String>,
    granted: Option<&BTreeSet<String>>,
) -> (Vec<String>, Vec<String>) {
    let Some(granted_set) = granted else {
        return (required_authorities.iter().cloned().collect(), Vec::new());
    };

    let mut missing = Vec::new();
    for required in required_authorities {
        if !is_required_covered(required, granted_set) {
            missing.push(required.clone());
        }
    }

    let mut excess = Vec::new();
    for grant in granted_set {
        if !is_grant_used(grant, required_authorities, required_abilities) {
            excess.push(grant.clone());
        }
    }

    (missing, excess)
}

fn is_required_covered(required: &str, granted: &BTreeSet<String>) -> bool {
    if granted.contains(required) {
        return true;
    }
    if required.starts_with("credential:") {
        return granted.contains("credentials");
    }
    match required {
        "shell" => granted.contains("process/execute") || granted.contains("lattice/shell"),
        "local_mutation" => granted.contains("process/mutate") || granted.contains("local_mutation"),
        "filesystem_write" => granted.contains("file/write") || granted.contains("filesystem_write"),
        "http" => granted.contains("network/request") || granted.contains("lattice/http"),
        "file" => {
            granted.contains("file/read")
                || granted.contains("file/write")
                || granted.contains("file/append")
                || granted.contains("lattice/file")
        }
        "agent" => granted.contains("agent/execute") || granted.contains("lattice/agent"),
        _ => false,
    }
}

fn is_grant_used(grant: &str, required_authorities: &BTreeSet<String>, required_abilities: &BTreeSet<String>) -> bool {
    if required_authorities.contains(grant) || required_abilities.contains(grant) {
        return true;
    }
    if grant == "credentials" {
        return required_authorities.iter().any(|item| item.starts_with("credential:"));
    }
    let mapped_category = match grant {
        "process/execute" | "process_read" | "lattice/shell" | "lattice/operation" => Some("shell"),
        "process/mutate" => Some("local_mutation"),
        "network/request" | "lattice/http" => Some("http"),
        "file/read" | "file/write" | "file/append" | "lattice/file" => Some("file"),
        "agent/execute" | "lattice/agent" => Some("agent"),
        _ => None,
    };
    mapped_category.is_some_and(|category| required_authorities.contains(category))
}

fn summarize_node_authorities(workflow: &Workflow, node: &Node) -> NodeAuthoritySummary {
    let mut categories = BTreeSet::new();
    let mut abilities = BTreeSet::new();
    let mut allowed_roots = BTreeSet::new();

    let kind = match workflow.node_config(node.id) {
        Some(config) => {
            match config {
                NodeConfig::Shell { .. } => {
                    categories.insert("shell".to_owned());
                    abilities.insert("process/execute".to_owned());
                }
                NodeConfig::Http { .. } => {
                    categories.insert("http".to_owned());
                    abilities.insert("network/request".to_owned());
                }
                NodeConfig::File {
                    operation,
                    allowed_roots: roots,
                    ..
                } => {
                    categories.insert("file".to_owned());
                    let ability = match operation {
                        FileOperationKind::Read => "file/read",
                        FileOperationKind::Write => "file/write",
                        FileOperationKind::Append => "file/append",
                    };
                    abilities.insert(ability.to_owned());
                    for root in roots {
                        allowed_roots.insert(root.clone());
                    }
                }
                NodeConfig::ImageInput {
                    allowed_roots: roots, ..
                } => {
                    categories.insert("file".to_owned());
                    abilities.insert("file/read".to_owned());
                    for root in roots {
                        allowed_roots.insert(root.clone());
                    }
                }
                NodeConfig::Agent(_) => {
                    categories.insert("agent".to_owned());
                    abilities.insert("agent/execute".to_owned());
                }
                NodeConfig::Operation(plan) => {
                    let is_mutating = crate::operation::runtime::is_mutating_plan(plan);
                    for cap in &plan.capabilities {
                        match cap {
                            crate::operation::CapabilityClass::ProcessRead => {
                                categories.insert("shell".to_owned());
                                if !is_mutating {
                                    abilities.insert("process/execute".to_owned());
                                }
                            }
                            crate::operation::CapabilityClass::FileRead => {
                                categories.insert("file".to_owned());
                                abilities.insert("file/read".to_owned());
                            }
                            crate::operation::CapabilityClass::CredentialRead => {
                                categories.insert("credentials".to_owned());
                            }
                        }
                    }
                    if plan.capabilities.is_empty() {
                        categories.insert("shell".to_owned());
                        if !is_mutating {
                            abilities.insert("process/execute".to_owned());
                        }
                    }
                    if is_mutating {
                        categories.insert("local_mutation".to_owned());
                        categories.insert("filesystem_write".to_owned());
                        abilities.insert("process/mutate".to_owned());
                        abilities.insert("local_mutation".to_owned());
                        abilities.insert("filesystem_write".to_owned());
                    } else if crate::operation::runtime::mantle::uses_runtime(plan) {
                        abilities.insert("process_read".to_owned());
                    }
                    for root_key in [
                        crate::operation::runtime::REPOSITORY_ROOT_TARGET,
                        crate::operation::runtime::mantle::STORE_DIR_TARGET,
                        crate::operation::runtime::mantle::STATE_DIR_TARGET,
                    ] {
                        if let Some(root) = plan
                            .target
                            .get(root_key)
                            .and_then(serde_json::Value::as_str)
                            .filter(|value| !value.is_empty())
                        {
                            allowed_roots.insert(root.to_owned());
                        }
                    }
                    if is_mutating
                        && let Ok(target) = crate::operation::runtime::mantle::MantleTarget::parse(&plan.target)
                    {
                        allowed_roots.insert(target.effective_build_store_dir());
                        allowed_roots.insert(target.effective_build_state_dir());
                    }
                }
                NodeConfig::OperationPack(pack_config) => {
                    categories.insert("operation_pack".to_owned());
                    if pack_config.side_effect == crate::operation::model::SideEffectClass::Mutation {
                        categories.insert("local_mutation".to_owned());
                        categories.insert("filesystem_write".to_owned());
                        abilities.insert("process/mutate".to_owned());
                        abilities.insert("local_mutation".to_owned());
                        abilities.insert("filesystem_write".to_owned());
                    } else {
                        categories.insert("shell".to_owned());
                        abilities.insert("process/execute".to_owned());
                    }
                    if !pack_config.pack_path.trim().is_empty() {
                        allowed_roots.insert(pack_config.pack_path.clone());
                    }
                    if let Some(ca_store_path) = pack_config.ca_store_path.as_deref()
                        && !ca_store_path.trim().is_empty()
                    {
                        allowed_roots.insert(ca_store_path.to_owned());
                    }
                }
                NodeConfig::Condition(_)
                | NodeConfig::Merge(_)
                | NodeConfig::Subworkflow(_)
                | NodeConfig::Approval(_) => {}
            }
            config.kind_label().to_owned()
        }
        None => "Unknown".to_owned(),
    };

    let mut credentials = BTreeSet::new();
    if let Some(cred_refs) = workflow.credentials.get(&node.id.0) {
        for secret_ref in cred_refs.env.values() {
            credentials.insert(secret_ref.identity());
        }
    }
    if !credentials.is_empty() {
        categories.insert("credentials".to_owned());
    }

    NodeAuthoritySummary {
        node_id: node.id.0,
        label: node.label.clone(),
        kind,
        categories: categories.into_iter().collect(),
        abilities: abilities.into_iter().collect(),
        credentials: credentials.into_iter().collect(),
        allowed_roots: allowed_roots.into_iter().collect(),
    }
}

fn convert_validation_diagnostics(
    diagnostics: &[workflow_validation::WorkflowDiagnostic],
    strict: bool,
) -> Vec<StructuredDiagnostic> {
    let mut out = Vec::with_capacity(diagnostics.len());
    for diag in diagnostics {
        let severity = match diag.severity {
            DiagnosticSeverity::Fatal => "fatal",
            DiagnosticSeverity::Warning if strict => "fatal",
            DiagnosticSeverity::Warning => "warning",
        };
        let code = serde_json::to_value(diag.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{:?}", diag.code));
        out.push(StructuredDiagnostic {
            severity: severity.to_owned(),
            code,
            node_id: diag.node_id.map(|id| id.0),
            port_id: diag.port_id.map(|id| id.0),
            message: diag.message.clone(),
        });
    }
    out
}

fn count_severities(diagnostics: &[StructuredDiagnostic]) -> (usize, usize) {
    let mut fatal: usize = 0;
    let mut warning: usize = 0;
    for diag in diagnostics {
        if diag.severity == "fatal" {
            fatal = fatal.saturating_add(1);
        } else {
            warning = warning.saturating_add(1);
        }
    }
    (fatal, warning)
}

fn check_condition_merge_all_deadlocks(workflow: &Workflow, diagnostics: &mut Vec<StructuredDiagnostic>) {
    let adj = build_node_adjacency(workflow);
    for cond_node in workflow.graph.nodes() {
        if !matches!(workflow.node_config(cond_node.id), Some(NodeConfig::Condition(_))) {
            continue;
        }
        let mut arm_reach: Vec<(PortId, BTreeSet<NodeId>)> = Vec::new();
        for out_port in &cond_node.output_ports {
            let reachable = reachable_from_port(workflow, &adj, out_port.id);
            arm_reach.push((out_port.id, reachable));
        }
        for merge_node in workflow.graph.nodes() {
            let Some(NodeConfig::Merge(merge_cfg)) = workflow.node_config(merge_node.id) else {
                continue;
            };
            if merge_cfg.policy != MergePolicy::All {
                continue;
            }
            let exclusive_arms = count_mutually_exclusive_incoming_arms(workflow, merge_node.id, &arm_reach);
            if exclusive_arms >= 2 {
                diagnostics.push(StructuredDiagnostic {
                    severity: "fatal".to_owned(),
                    code: "condition_merge_all_deadlock".to_owned(),
                    node_id: Some(merge_node.id.0),
                    port_id: None,
                    message: format!(
                        "Merge(All) node '{}' (node:{}) waits on {} mutually exclusive branches from Condition node '{}' (node:{})",
                        merge_node.label,
                        merge_node.id.0,
                        exclusive_arms,
                        cond_node.label,
                        cond_node.id.0,
                    ),
                });
            }
        }
    }
}

fn count_mutually_exclusive_incoming_arms(
    workflow: &Workflow,
    merge_id: NodeId,
    arm_reach: &[(PortId, BTreeSet<NodeId>)],
) -> usize {
    let mut distinct_exclusive_arms = BTreeSet::new();
    for edge in workflow.graph.edges() {
        let Some(dst_node) = workflow.graph.port_owner(edge.target) else {
            continue;
        };
        if dst_node != merge_id {
            continue;
        }
        let Some(src_node) = workflow.graph.port_owner(edge.source) else {
            continue;
        };
        let matching_arms: Vec<PortId> = arm_reach
            .iter()
            .filter_map(|(arm_port, reached)| {
                let direct_from_arm = edge.source == *arm_port;
                let via_arm_subgraph = reached.contains(&src_node);
                (direct_from_arm || via_arm_subgraph).then_some(*arm_port)
            })
            .collect();
        if matching_arms.len() == 1
            && let Some(exclusive_arm) = matching_arms.first()
        {
            distinct_exclusive_arms.insert(*exclusive_arm);
        }
    }
    distinct_exclusive_arms.len()
}

fn operation_pack_binding_edges(workflow: &Workflow) -> Vec<(NodeId, Option<PortId>, NodeId)> {
    let mut edges = BTreeSet::new();
    for node in workflow.graph.nodes() {
        let Some(NodeConfig::OperationPack(pack_config)) = workflow.node_config(node.id) else {
            continue;
        };
        let (bindings, _) = crate::operation_pack::node::collect_binding_refs_lossy(pack_config);
        for (_, binding) in bindings {
            let src = NodeId(binding.source_node_id);
            let Some(src_node) = workflow.graph.node(src) else {
                continue;
            };
            let src_port =
                src_node.output_ports.iter().find(|port| port.label == binding.source_port).map(|port| port.id);
            edges.insert((src, src_port, node.id));
        }
    }
    edges.into_iter().collect()
}

fn reachable_from_port(
    workflow: &Workflow,
    adj: &BTreeMap<NodeId, BTreeSet<NodeId>>,
    source_port: PortId,
) -> BTreeSet<NodeId> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    for edge in workflow.graph.edges() {
        if edge.source == source_port
            && let Some(dst_node) = workflow.graph.port_owner(edge.target)
            && visited.insert(dst_node)
        {
            queue.push_back(dst_node);
        }
    }
    for (_, binding_src_port, dst_node) in operation_pack_binding_edges(workflow) {
        if binding_src_port == Some(source_port) && visited.insert(dst_node) {
            queue.push_back(dst_node);
        }
    }
    let max_steps = workflow.graph.node_count().saturating_add(1);
    let mut steps: usize = 0;
    while let Some(current) = queue.pop_front() {
        if steps >= max_steps {
            break;
        }
        steps = steps.saturating_add(1);
        if let Some(neighbors) = adj.get(&current) {
            for &next in neighbors {
                if visited.insert(next) {
                    queue.push_back(next);
                }
            }
        }
    }
    visited
}

fn check_shell_and_timeout_hazards(workflow: &Workflow, strict: bool, diagnostics: &mut Vec<StructuredDiagnostic>) {
    let warning_severity = if strict { "fatal" } else { "warning" };
    for node in workflow.graph.nodes() {
        let Some(config) = workflow.node_config(node.id) else {
            continue;
        };
        match config {
            NodeConfig::Shell {
                command, timeout_secs, ..
            } => {
                if contains_template_interpolation(command) {
                    diagnostics.push(StructuredDiagnostic {
                        severity: warning_severity.to_owned(),
                        code: "shell_injection_hazard".to_owned(),
                        node_id: Some(node.id.0),
                        port_id: None,
                        message: format!(
                            "shell node '{}' interpolates template expression directly in command; pass via `env` binding instead",
                            node.label,
                        ),
                    });
                }
                if *timeout_secs == 0 {
                    diagnostics.push(StructuredDiagnostic {
                        severity: warning_severity.to_owned(),
                        code: "unbounded_execution".to_owned(),
                        node_id: Some(node.id.0),
                        port_id: None,
                        message: format!("shell node '{}' has timeout_secs = 0 (unbounded execution)", node.label,),
                    });
                }
            }
            NodeConfig::Http { timeout_secs, .. } => {
                if *timeout_secs == 0 {
                    diagnostics.push(StructuredDiagnostic {
                        severity: warning_severity.to_owned(),
                        code: "unbounded_execution".to_owned(),
                        node_id: Some(node.id.0),
                        port_id: None,
                        message: format!("http node '{}' has timeout_secs = 0 (unbounded execution)", node.label,),
                    });
                }
            }
            NodeConfig::File { .. }
            | NodeConfig::ImageInput { .. }
            | NodeConfig::Agent(_)
            | NodeConfig::Operation(_)
            | NodeConfig::OperationPack(_)
            | NodeConfig::Condition(_)
            | NodeConfig::Merge(_)
            | NodeConfig::Subworkflow(_)
            | NodeConfig::Approval(_) => {}
        }
    }
}

fn contains_template_interpolation(command: &str) -> bool {
    let Some(start) = command.find("{{") else {
        return false;
    };
    let rest = &command[start.saturating_add(2)..];
    rest.contains("}}")
}

fn check_dead_branches_and_orphans(workflow: &Workflow, strict: bool, diagnostics: &mut Vec<StructuredDiagnostic>) {
    let warning_severity = if strict { "fatal" } else { "warning" };
    let mut connected_ports = BTreeSet::new();
    let mut connected_nodes = BTreeSet::new();
    for edge in workflow.graph.edges() {
        connected_ports.insert(edge.source);
        connected_ports.insert(edge.target);
        if let Some(src) = workflow.graph.port_owner(edge.source) {
            connected_nodes.insert(src);
        }
        if let Some(dst) = workflow.graph.port_owner(edge.target) {
            connected_nodes.insert(dst);
        }
    }
    for &(src_id, dst_id) in &workflow.control_dependencies {
        connected_nodes.insert(NodeId(src_id));
        connected_nodes.insert(NodeId(dst_id));
    }
    for (src_id, src_port, dst_id) in operation_pack_binding_edges(workflow) {
        connected_nodes.insert(src_id);
        connected_nodes.insert(dst_id);
        if let Some(port_id) = src_port {
            connected_ports.insert(port_id);
        }
    }

    for node in workflow.graph.nodes() {
        if matches!(workflow.node_config(node.id), Some(NodeConfig::Condition(_))) {
            for port in &node.output_ports {
                if !connected_ports.contains(&port.id) {
                    diagnostics.push(StructuredDiagnostic {
                        severity: warning_severity.to_owned(),
                        code: "dead_branch".to_owned(),
                        node_id: Some(node.id.0),
                        port_id: Some(port.id.0),
                        message: format!(
                            "condition node '{}' branch '{}' has no outgoing edge",
                            node.label, port.label,
                        ),
                    });
                }
            }
        }
        if workflow.graph.node_count() > 1 && !connected_nodes.contains(&node.id) {
            diagnostics.push(StructuredDiagnostic {
                severity: warning_severity.to_owned(),
                code: "orphan_node".to_owned(),
                node_id: Some(node.id.0),
                port_id: None,
                message: format!("node '{}' is disconnected from the workflow graph", node.label),
            });
        }
    }
}

fn build_node_adjacency(workflow: &Workflow) -> BTreeMap<NodeId, BTreeSet<NodeId>> {
    let mut adj: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    for node in workflow.graph.nodes() {
        adj.entry(node.id).or_default();
    }
    for edge in workflow.graph.edges() {
        if let (Some(src), Some(dst)) = (workflow.graph.port_owner(edge.source), workflow.graph.port_owner(edge.target))
            && src != dst
        {
            adj.entry(src).or_default().insert(dst);
        }
    }
    for &(src_raw, dst_raw) in &workflow.control_dependencies {
        let src = NodeId(src_raw);
        let dst = NodeId(dst_raw);
        if src != dst && workflow.graph.node(src).is_some() && workflow.graph.node(dst).is_some() {
            adj.entry(src).or_default().insert(dst);
        }
    }
    for (src, _, dst) in operation_pack_binding_edges(workflow) {
        if workflow.graph.node(src).is_some() && workflow.graph.node(dst).is_some() {
            adj.entry(src).or_default().insert(dst);
        }
    }
    adj
}

fn topological_waves(workflow: &Workflow) -> Result<Vec<Vec<NodeId>>, String> {
    let adj = build_node_adjacency(workflow);
    let mut in_degree: BTreeMap<NodeId, usize> = BTreeMap::new();
    for node in workflow.graph.nodes() {
        in_degree.insert(node.id, 0);
    }
    for targets in adj.values() {
        for &target in targets {
            if let Some(count) = in_degree.get_mut(&target) {
                *count = count.saturating_add(1);
            }
        }
    }

    let mut ready: BTreeSet<NodeId> =
        in_degree.iter().filter_map(|(&node_id, &deg)| (deg == 0).then_some(node_id)).collect();
    let mut waves = Vec::new();
    let mut visited_count: usize = 0;
    let total_nodes = workflow.graph.node_count();

    for _ in 0..total_nodes.saturating_add(1) {
        if ready.is_empty() {
            break;
        }
        let current_wave: Vec<NodeId> = ready.iter().copied().collect();
        ready.clear();
        let mut next_ready = BTreeSet::new();
        for &node_id in &current_wave {
            visited_count = visited_count.saturating_add(1);
            if let Some(targets) = adj.get(&node_id) {
                for &target in targets {
                    if let Some(deg) = in_degree.get_mut(&target) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            next_ready.insert(target);
                        }
                    }
                }
            }
        }
        waves.push(current_wave);
        ready = next_ready;
    }

    if visited_count != total_nodes {
        return Err("workflow graph contains a cycle and cannot be topologically ordered".to_owned());
    }
    Ok(waves)
}

fn compute_critical_path(workflow: &Workflow, waves: &[Vec<NodeId>]) -> (Vec<NodeId>, u64) {
    let adj = build_node_adjacency(workflow);
    let mut predecessors: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for (&src, targets) in &adj {
        for &dst in targets {
            predecessors.entry(dst).or_default().push(src);
        }
    }

    // Score tuple: (accumulated_ms, hop_count) so zero-timeout graphs still yield longest hop chain.
    let mut best_score: BTreeMap<NodeId, (u64, usize)> = BTreeMap::new();
    let mut best_prev: BTreeMap<NodeId, Option<NodeId>> = BTreeMap::new();

    for wave in waves {
        for &node_id in wave {
            let node_ms = estimated_node_timeout_ms(workflow, node_id);
            let mut chosen_prev: Option<NodeId> = None;
            let mut chosen_base: (u64, usize) = (0, 0);
            if let Some(preds) = predecessors.get(&node_id) {
                for &pred in preds {
                    if let Some(&pred_score) = best_score.get(&pred)
                        && (chosen_prev.is_none() || pred_score > chosen_base)
                    {
                        chosen_base = pred_score;
                        chosen_prev = Some(pred);
                    }
                }
            }
            let total = (chosen_base.0.saturating_add(node_ms), chosen_base.1.saturating_add(1));
            best_score.insert(node_id, total);
            best_prev.insert(node_id, chosen_prev);
        }
    }

    let Some((&terminal_node, &(max_ms, _))) = best_score
        .iter()
        .max_by(|(id_a, score_a), (id_b, score_b)| score_a.cmp(score_b).then_with(|| id_b.cmp(id_a)))
    else {
        return (Vec::new(), 0);
    };

    let mut path = Vec::new();
    let mut cursor = Some(terminal_node);
    let max_hops = workflow.graph.node_count().saturating_add(1);
    for _ in 0..max_hops {
        let Some(current) = cursor else {
            break;
        };
        path.push(current);
        cursor = best_prev.get(&current).copied().flatten();
    }
    path.reverse();
    (path, max_ms)
}

fn estimated_node_timeout_ms(workflow: &Workflow, node_id: NodeId) -> u64 {
    let Some(config) = workflow.node_config(node_id) else {
        return 0;
    };
    match config {
        NodeConfig::Shell { timeout_secs, .. } | NodeConfig::Http { timeout_secs, .. } => {
            timeout_secs.saturating_mul(MILLIS_PER_SECOND)
        }
        NodeConfig::OperationPack(pack_config) => pack_config
            .timeout_secs
            .map_or(DEFAULT_ACTIVE_NODE_ESTIMATE_MS, |secs| secs.saturating_mul(MILLIS_PER_SECOND)),
        NodeConfig::Agent(_) | NodeConfig::Operation(_) | NodeConfig::Subworkflow(_) => DEFAULT_ACTIVE_NODE_ESTIMATE_MS,
        NodeConfig::File { .. }
        | NodeConfig::ImageInput { .. }
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Approval(_) => 0,
    }
}

fn collect_condition_arms(workflow: &Workflow, topo_order: &[NodeId]) -> Vec<(NodeId, Vec<(PortId, String)>)> {
    let mut result = Vec::new();
    for &node_id in topo_order {
        if !matches!(workflow.node_config(node_id), Some(NodeConfig::Condition(_))) {
            continue;
        }
        if let Some(node) = workflow.graph.node(node_id) {
            let arms: Vec<(PortId, String)> =
                node.output_ports.iter().map(|port| (port.id, port.label.clone())).collect();
            if !arms.is_empty() {
                result.push((node_id, arms));
            }
        }
    }
    result
}

fn enumerate_branch_combinations(
    condition_arms: &[(NodeId, Vec<(PortId, String)>)],
    max_scenarios: usize,
) -> Vec<Vec<usize>> {
    if condition_arms.is_empty() {
        return vec![Vec::new()];
    }
    let mut combinations: Vec<Vec<usize>> = vec![Vec::new()];
    for (_, arms) in condition_arms {
        let mut next = Vec::new();
        for existing in &combinations {
            for arm_idx in 0..arms.len() {
                if next.len() >= max_scenarios {
                    break;
                }
                let mut extended = existing.clone();
                extended.push(arm_idx);
                next.push(extended);
            }
            if next.len() >= max_scenarios {
                break;
            }
        }
        combinations = next;
    }
    combinations
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeSignal {
    Active,
    Skipped,
    Failed,
}

fn simulate_one_scenario(
    workflow: &Workflow,
    topo_order: &[NodeId],
    condition_arms: &[(NodeId, Vec<(PortId, String)>)],
    choice_vec: &[usize],
    fail_target: Option<NodeId>,
    scenario_id: usize,
    covered_branches: &mut BTreeSet<(u64, String)>,
) -> SimulationTrace {
    let mut chosen_arm_by_cond: BTreeMap<NodeId, (PortId, String)> = BTreeMap::new();
    let mut branch_choices: BTreeMap<String, String> = BTreeMap::new();
    for ((cond_id, arms), &arm_idx) in condition_arms.iter().zip(choice_vec.iter()) {
        if let Some((port_id, label)) = arms.get(arm_idx) {
            chosen_arm_by_cond.insert(*cond_id, (*port_id, label.clone()));
            branch_choices.insert(node_display_key(workflow, *cond_id), label.clone());
        }
    }

    let mut edge_signals: BTreeMap<(PortId, PortId), EdgeSignal> = BTreeMap::new();
    let mut control_signals: BTreeMap<(u64, u64), EdgeSignal> = BTreeMap::new();
    let mut binding_signals: BTreeMap<(NodeId, Option<PortId>, NodeId), EdgeSignal> = BTreeMap::new();
    let binding_edges = operation_pack_binding_edges(workflow);
    let mut executed_nodes = Vec::new();
    let mut skipped_nodes = Vec::new();
    let mut failed_nodes = Vec::new();
    let mut deadlocked_nodes = Vec::new();

    for &node_id in topo_order {
        let incoming = collect_incoming_signals(
            workflow,
            node_id,
            &edge_signals,
            &control_signals,
            &binding_edges,
            &binding_signals,
        );
        let outcome = evaluate_node_admission(workflow, node_id, &incoming, fail_target);
        let key = node_display_key(workflow, node_id);
        match outcome {
            NodeSimOutcome::Executed => {
                executed_nodes.push(key);
                if let Some((chosen_port, chosen_label)) = chosen_arm_by_cond.get(&node_id) {
                    covered_branches.insert((node_id.0, chosen_label.clone()));
                    propagate_condition_outputs(
                        workflow,
                        node_id,
                        *chosen_port,
                        &mut edge_signals,
                        &mut control_signals,
                        &binding_edges,
                        &mut binding_signals,
                    );
                } else {
                    propagate_uniform_outputs(
                        workflow,
                        node_id,
                        EdgeSignal::Active,
                        &mut edge_signals,
                        &mut control_signals,
                        &binding_edges,
                        &mut binding_signals,
                    );
                }
            }
            NodeSimOutcome::Skipped => {
                skipped_nodes.push(key);
                propagate_uniform_outputs(
                    workflow,
                    node_id,
                    EdgeSignal::Skipped,
                    &mut edge_signals,
                    &mut control_signals,
                    &binding_edges,
                    &mut binding_signals,
                );
            }
            NodeSimOutcome::Failed => {
                failed_nodes.push(key);
                propagate_uniform_outputs(
                    workflow,
                    node_id,
                    EdgeSignal::Failed,
                    &mut edge_signals,
                    &mut control_signals,
                    &binding_edges,
                    &mut binding_signals,
                );
            }
            NodeSimOutcome::Deadlocked => {
                deadlocked_nodes.push(key);
                propagate_uniform_outputs(
                    workflow,
                    node_id,
                    EdgeSignal::Skipped,
                    &mut edge_signals,
                    &mut control_signals,
                    &binding_edges,
                    &mut binding_signals,
                );
            }
        }
    }

    let status = if !deadlocked_nodes.is_empty() {
        "deadlocked"
    } else if !failed_nodes.is_empty() {
        "failed"
    } else {
        "completed"
    };

    SimulationTrace {
        scenario_id,
        branch_choices,
        status,
        executed_nodes,
        skipped_nodes,
        failed_nodes,
        deadlocked_nodes,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeSimOutcome {
    Executed,
    Skipped,
    Failed,
    Deadlocked,
}

fn collect_incoming_signals(
    workflow: &Workflow,
    node_id: NodeId,
    edge_signals: &BTreeMap<(PortId, PortId), EdgeSignal>,
    control_signals: &BTreeMap<(u64, u64), EdgeSignal>,
    binding_edges: &[(NodeId, Option<PortId>, NodeId)],
    binding_signals: &BTreeMap<(NodeId, Option<PortId>, NodeId), EdgeSignal>,
) -> Vec<EdgeSignal> {
    let mut signals = Vec::new();
    for edge in workflow.graph.edges() {
        if workflow.graph.port_owner(edge.target) == Some(node_id) {
            let signal = edge_signals.get(&(edge.source, edge.target)).copied().unwrap_or(EdgeSignal::Skipped);
            signals.push(signal);
        }
    }
    for &(src, dst) in &workflow.control_dependencies {
        if dst == node_id.0 {
            let signal = control_signals.get(&(src, dst)).copied().unwrap_or(EdgeSignal::Skipped);
            signals.push(signal);
        }
    }
    for &(src, src_port, dst) in binding_edges {
        if dst == node_id {
            let signal = binding_signals.get(&(src, src_port, dst)).copied().unwrap_or(EdgeSignal::Skipped);
            signals.push(signal);
        }
    }
    signals
}

fn evaluate_node_admission(
    workflow: &Workflow,
    node_id: NodeId,
    incoming: &[EdgeSignal],
    fail_target: Option<NodeId>,
) -> NodeSimOutcome {
    let has_failed = incoming.contains(&EdgeSignal::Failed);
    let has_active = incoming.contains(&EdgeSignal::Active);
    let has_skipped = incoming.contains(&EdgeSignal::Skipped);

    let ready = if incoming.is_empty() {
        true
    } else if let Some(NodeConfig::Merge(merge_cfg)) = workflow.node_config(node_id) {
        match merge_cfg.policy {
            MergePolicy::All => {
                if has_failed {
                    return NodeSimOutcome::Skipped;
                }
                if has_skipped && has_active {
                    return NodeSimOutcome::Deadlocked;
                }
                !has_skipped
            }
            MergePolicy::First | MergePolicy::Last | MergePolicy::Collect => !has_failed && has_active,
            MergePolicy::Settled => true,
        }
    } else {
        !has_failed && !has_skipped
    };

    if !ready {
        return NodeSimOutcome::Skipped;
    }
    if fail_target == Some(node_id) {
        return NodeSimOutcome::Failed;
    }
    NodeSimOutcome::Executed
}

fn propagate_condition_outputs(
    workflow: &Workflow,
    node_id: NodeId,
    chosen_port: PortId,
    edge_signals: &mut BTreeMap<(PortId, PortId), EdgeSignal>,
    control_signals: &mut BTreeMap<(u64, u64), EdgeSignal>,
    binding_edges: &[(NodeId, Option<PortId>, NodeId)],
    binding_signals: &mut BTreeMap<(NodeId, Option<PortId>, NodeId), EdgeSignal>,
) {
    for edge in workflow.graph.edges() {
        if workflow.graph.port_owner(edge.source) == Some(node_id) {
            let signal = if edge.source == chosen_port {
                EdgeSignal::Active
            } else {
                EdgeSignal::Skipped
            };
            edge_signals.insert((edge.source, edge.target), signal);
        }
    }
    for &(src, dst) in &workflow.control_dependencies {
        if src == node_id.0 {
            control_signals.insert((src, dst), EdgeSignal::Active);
        }
    }
    for &(src, src_port, dst) in binding_edges {
        if src == node_id {
            let signal = if src_port == Some(chosen_port) {
                EdgeSignal::Active
            } else {
                EdgeSignal::Skipped
            };
            binding_signals.insert((src, src_port, dst), signal);
        }
    }
}

fn propagate_uniform_outputs(
    workflow: &Workflow,
    node_id: NodeId,
    signal: EdgeSignal,
    edge_signals: &mut BTreeMap<(PortId, PortId), EdgeSignal>,
    control_signals: &mut BTreeMap<(u64, u64), EdgeSignal>,
    binding_edges: &[(NodeId, Option<PortId>, NodeId)],
    binding_signals: &mut BTreeMap<(NodeId, Option<PortId>, NodeId), EdgeSignal>,
) {
    for edge in workflow.graph.edges() {
        if workflow.graph.port_owner(edge.source) == Some(node_id) {
            edge_signals.insert((edge.source, edge.target), signal);
        }
    }
    for &(src, dst) in &workflow.control_dependencies {
        if src == node_id.0 {
            control_signals.insert((src, dst), signal);
        }
    }
    for &(src, src_port, dst) in binding_edges {
        if src == node_id {
            binding_signals.insert((src, src_port, dst), signal);
        }
    }
}

fn resolve_node_identifier(workflow: &Workflow, identifier: &str) -> Option<NodeId> {
    let stripped = identifier.strip_prefix("node:").unwrap_or(identifier);
    if let Ok(raw_id) = stripped.parse::<u64>() {
        let candidate = NodeId(raw_id);
        if workflow.graph.node(candidate).is_some() {
            return Some(candidate);
        }
    }
    workflow.graph.nodes().find(|node| node.label == identifier).map(|node| node.id)
}

fn node_display_key(workflow: &Workflow, node_id: NodeId) -> String {
    match workflow.graph.node(node_id) {
        Some(node) if !node.label.is_empty() => format!("node:{} ({})", node.id.0, node.label),
        _ => format!("node:{}", node_id.0),
    }
}
