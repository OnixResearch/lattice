//! Pillar #1: Static workflow verifier, deadlock prover, and Nickel lint entrypoints.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::WorkflowTopology;
use super::edge_contracts::check_edge_contracts_with_topology;
use crate::control_flow::ConditionPredicate;
use crate::control_flow::MergePolicy;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;
use crate::workflow_validation::DiagnosticSeverity;
use crate::workflow_validation::WorkflowDiagnostic;
use crate::workflow_validation::WorkflowDiagnosticCode;

pub const LINT_REPORT_SCHEMA: &str = "lattice.lint.v1";

const MAX_RECOMMENDED_TIMEOUT_SECS: u64 = 86_400;
const MAX_RECOMMENDED_RETRIES: u64 = 10;

/// Severity level for shift-left static workflow diagnostics (reusing Lattice's canonical
/// severity).
pub type ShiftLeftSeverity = DiagnosticSeverity;

const fn severity_rank(severity: ShiftLeftSeverity) -> u8 {
    match severity {
        DiagnosticSeverity::Fatal => 0,
        DiagnosticSeverity::Warning => 1,
    }
}

/// Stable machine-readable diagnostic codes emitted by `lint_workflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShiftLeftDiagnosticCode {
    WorkflowValidation,
    ConditionMergeAllDeadlock,
    BrokenTemplateRef,
    ShellInjectionHazard,
    UnboundedExecution,
    DeadBranchOrOrphanNode,
    EdgeContractMismatch,
    EdgeUnitMismatch,
}

/// One deterministic static verification finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShiftLeftDiagnostic {
    pub severity: ShiftLeftSeverity,
    pub code: ShiftLeftDiagnosticCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_source: Option<NodeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_target: Option<NodeId>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Configuration flags controlling static lint strictness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintOptions {
    /// When true, `ShellInjectionHazard` is promoted from Warning to Fatal.
    pub strict: bool,
}

/// Complete deterministic report emitted by `lint_workflow` (`schema: "lattice.lint.v1"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowLintReport {
    pub schema: String,
    pub workflow_name: String,
    pub strict: bool,
    pub passed: bool,
    pub fatal_count: usize,
    pub warning_count: usize,
    pub validation_diagnostics: Vec<WorkflowDiagnostic>,
    pub diagnostics: Vec<ShiftLeftDiagnostic>,
}

/// Run the full static workflow verifier with default (non-strict) options.
#[must_use]
pub fn lint_workflow(workflow: &Workflow) -> WorkflowLintReport {
    lint_workflow_with_options(workflow, LintOptions::default())
}

/// Run the full static workflow verifier with explicit options.
#[must_use]
pub fn lint_workflow_with_options(workflow: &Workflow, options: LintOptions) -> WorkflowLintReport {
    let topology = WorkflowTopology::from_workflow(workflow);
    let validation_diagnostics = crate::workflow_validation::validate_workflow(workflow);

    let mut diagnostics = Vec::new();
    let covered_expression_fields = check_broken_template_refs(workflow, &topology, &mut diagnostics);

    for diagnostic in &validation_diagnostics {
        if is_expression_validation_code(diagnostic.code)
            && expression_validation_covered_by_lint(diagnostic, &covered_expression_fields)
        {
            continue;
        }
        diagnostics.push(ShiftLeftDiagnostic {
            severity: diagnostic.severity,
            code: ShiftLeftDiagnosticCode::WorkflowValidation,
            node_id: diagnostic.node_id,
            node_label: diagnostic.node_id.map(|id| topology.display_name(id)),
            edge_source: None,
            edge_target: None,
            message: diagnostic.message.clone(),
            remediation: None,
        });
    }

    let deadlocked_merges = check_condition_merge_all_deadlocks(workflow, &topology, &mut diagnostics);
    check_shell_injection_hazards(workflow, &topology, options.strict, &mut diagnostics);
    check_unbounded_execution(workflow, &topology, &mut diagnostics);
    check_dead_branches_and_orphans(workflow, &topology, &deadlocked_merges, &mut diagnostics);
    diagnostics.extend(check_edge_contracts_with_topology(workflow, &topology));

    diagnostics.sort_by(|left, right| {
        (
            severity_rank(left.severity),
            left.code,
            left.node_id,
            left.edge_source,
            left.edge_target,
            &left.message,
        )
            .cmp(&(
                severity_rank(right.severity),
                right.code,
                right.node_id,
                right.edge_source,
                right.edge_target,
                &right.message,
            ))
    });

    let fatal_count = diagnostics.iter().filter(|diagnostic| diagnostic.severity == ShiftLeftSeverity::Fatal).count();
    let warning_count =
        diagnostics.iter().filter(|diagnostic| diagnostic.severity == ShiftLeftSeverity::Warning).count();
    debug_assert!(
        !crate::workflow_validation::has_fatal_diagnostics(&validation_diagnostics) || fatal_count > 0,
        "lint_workflow must never pass when validate_workflow reports fatal diagnostics"
    );

    WorkflowLintReport {
        schema: LINT_REPORT_SCHEMA.to_string(),
        workflow_name: workflow.meta.name.clone(),
        strict: options.strict,
        passed: fatal_count == 0,
        fatal_count,
        warning_count,
        validation_diagnostics,
        diagnostics,
    }
}

/// Evaluate a Nickel workflow source string using Lattice's real Nickel evaluator and decode into
/// `Workflow`.
pub fn load_workflow_from_nickel_source(source: &str) -> Result<Workflow, String> {
    let json = crate::nickel::evaluate_source(source).map_err(|error| error.to_string())?;
    let portable: crate::workflow_format::PortableWorkflow =
        serde_json::from_value(json).map_err(|error| format!("workflow JSON decode failed: {error}"))?;
    crate::workflow_format::portable_to_workflow(portable).map_err(|error| error.to_string())
}

/// Evaluate a Nickel workflow file from disk (supporting relative `import`s and relative Markdown
/// agent prompt files) and decode into `Workflow`.
pub fn load_workflow_from_nickel_file(path: &Path) -> Result<Workflow, String> {
    let json = crate::config::load_nickel_as_json(path)?;
    let portable: crate::workflow_format::PortableWorkflow =
        serde_json::from_value(json).map_err(|error| format!("workflow JSON decode failed: {error}"))?;
    crate::workflow_format::portable_to_workflow_from_file(path, portable).map_err(|error| error.to_string())
}

/// Evaluate a Nickel workflow from `path`, resolving imported Nickel/Markdown assets relative to
/// that path while resolving relative operation-pack paths against `operation_pack_root`.
pub fn load_workflow_from_nickel_file_with_operation_pack_root(
    path: &Path,
    operation_pack_root: &Path,
) -> Result<Workflow, String> {
    let json = crate::config::load_nickel_as_json(path)?;
    let portable: crate::workflow_format::PortableWorkflow =
        serde_json::from_value(json).map_err(|error| format!("workflow JSON decode failed: {error}"))?;
    crate::workflow_format::portable_to_runtime_from_file_with_operation_pack_root(path, operation_pack_root, portable)
        .map_err(|error| error.to_string())
}

/// Parse Nickel workflow source via Lattice's Nickel loader and lint it.
pub fn lint_nickel_source(source: &str) -> Result<WorkflowLintReport, String> {
    lint_nickel_source_with_options(source, LintOptions::default())
}

/// Parse Nickel workflow source via Lattice's Nickel loader and lint it with explicit options.
pub fn lint_nickel_source_with_options(source: &str, options: LintOptions) -> Result<WorkflowLintReport, String> {
    let workflow = load_workflow_from_nickel_source(source)?;
    Ok(lint_workflow_with_options(&workflow, options))
}

/// Parse a Nickel workflow file from disk and lint it with explicit options.
pub fn lint_nickel_file(path: &Path, options: LintOptions) -> Result<WorkflowLintReport, String> {
    let workflow = load_workflow_from_nickel_file(path)?;
    Ok(lint_workflow_with_options(&workflow, options))
}

/// Determine whether two condition predicates can never both match the same input value.
#[must_use]
pub(crate) fn predicates_mutually_exclusive(left: &ConditionPredicate, right: &ConditionPredicate) -> bool {
    match (left, right) {
        (ConditionPredicate::BoolEquals(a), ConditionPredicate::BoolEquals(b)) => a != b,
        (ConditionPredicate::StringEquals(a), ConditionPredicate::StringEquals(b)) => a != b,
        (ConditionPredicate::StringEquals(a), ConditionPredicate::StringNotEquals(b))
        | (ConditionPredicate::StringNotEquals(b), ConditionPredicate::StringEquals(a)) => a == b,
        (ConditionPredicate::StringEquals(a), ConditionPredicate::StringIn(items))
        | (ConditionPredicate::StringIn(items), ConditionPredicate::StringEquals(a)) => {
            !items.iter().any(|item| item == a)
        }
        (ConditionPredicate::StringIn(a), ConditionPredicate::StringIn(b)) => {
            a.iter().all(|item| !b.iter().any(|other| other == item))
        }
        (ConditionPredicate::StringEquals(a), ConditionPredicate::StringContains(needle))
        | (ConditionPredicate::StringContains(needle), ConditionPredicate::StringEquals(a)) => {
            !a.contains(needle.as_str())
        }
        (ConditionPredicate::StringIn(items), ConditionPredicate::StringContains(needle))
        | (ConditionPredicate::StringContains(needle), ConditionPredicate::StringIn(items)) => {
            items.iter().all(|item| !item.contains(needle.as_str()))
        }
        (ConditionPredicate::StringIn(items), ConditionPredicate::StringNotEquals(b))
        | (ConditionPredicate::StringNotEquals(b), ConditionPredicate::StringIn(items)) => {
            items.len() == 1 && items[0] == *b
        }
        (
            ConditionPredicate::JsonEquals {
                pointer: left_pointer,
                expected: left_expected,
            },
            ConditionPredicate::JsonEquals {
                pointer: right_pointer,
                expected: right_expected,
            },
        ) => left_pointer == right_pointer && left_expected != right_expected,
        (ConditionPredicate::BoolEquals(flag), ConditionPredicate::StringEquals(value))
        | (ConditionPredicate::StringEquals(value), ConditionPredicate::BoolEquals(flag)) => {
            let expected = if *flag { "true" } else { "false" };
            value != expected
        }
        (ConditionPredicate::Else, ConditionPredicate::Else) => false,
        (ConditionPredicate::Else, _) | (_, ConditionPredicate::Else) => true,
        (ConditionPredicate::Always, _)
        | (_, ConditionPredicate::Always)
        | (ConditionPredicate::Exists, _)
        | (_, ConditionPredicate::Exists)
        | (ConditionPredicate::StringNotEquals(_), ConditionPredicate::StringNotEquals(_))
        | (ConditionPredicate::StringNotEquals(_), ConditionPredicate::StringContains(_))
        | (ConditionPredicate::StringContains(_), ConditionPredicate::StringNotEquals(_))
        | (ConditionPredicate::StringNotEquals(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::StringNotEquals(_))
        | (ConditionPredicate::StringNotEquals(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::StringNotEquals(_))
        | (ConditionPredicate::StringNotEquals(_), ConditionPredicate::JsonEquals { .. })
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::StringNotEquals(_))
        | (ConditionPredicate::StringNotEquals(_), ConditionPredicate::BoolEquals(_))
        | (ConditionPredicate::BoolEquals(_), ConditionPredicate::StringNotEquals(_))
        | (ConditionPredicate::StringContains(_), ConditionPredicate::StringContains(_))
        | (ConditionPredicate::StringContains(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::StringContains(_))
        | (ConditionPredicate::StringContains(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::StringContains(_))
        | (ConditionPredicate::StringContains(_), ConditionPredicate::JsonEquals { .. })
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::StringContains(_))
        | (ConditionPredicate::StringContains(_), ConditionPredicate::BoolEquals(_))
        | (ConditionPredicate::BoolEquals(_), ConditionPredicate::StringContains(_))
        | (ConditionPredicate::StringEquals(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::StringEquals(_))
        | (ConditionPredicate::StringEquals(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::StringEquals(_))
        | (ConditionPredicate::StringEquals(_), ConditionPredicate::JsonEquals { .. })
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::StringEquals(_))
        | (ConditionPredicate::StringIn(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::StringIn(_))
        | (ConditionPredicate::StringIn(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::StringIn(_))
        | (ConditionPredicate::StringIn(_), ConditionPredicate::JsonEquals { .. })
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::StringIn(_))
        | (ConditionPredicate::StringIn(_), ConditionPredicate::BoolEquals(_))
        | (ConditionPredicate::BoolEquals(_), ConditionPredicate::StringIn(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::JsonEquals { .. })
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::NumberGreaterThan(_), ConditionPredicate::BoolEquals(_))
        | (ConditionPredicate::BoolEquals(_), ConditionPredicate::NumberGreaterThan(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::JsonEquals { .. })
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonPointerExists(_), ConditionPredicate::BoolEquals(_))
        | (ConditionPredicate::BoolEquals(_), ConditionPredicate::JsonPointerExists(_))
        | (ConditionPredicate::JsonEquals { .. }, ConditionPredicate::BoolEquals(_))
        | (ConditionPredicate::BoolEquals(_), ConditionPredicate::JsonEquals { .. }) => false,
    }
}

fn is_expression_validation_code(code: WorkflowDiagnosticCode) -> bool {
    matches!(
        code,
        WorkflowDiagnosticCode::InvalidExpressionSyntax
            | WorkflowDiagnosticCode::ExpressionProducerMissing
            | WorkflowDiagnosticCode::ExpressionOutputPortMissing
            | WorkflowDiagnosticCode::ExpressionSelfReference
    )
}

fn expression_validation_covered_by_lint(
    diagnostic: &WorkflowDiagnostic,
    covered_fields: &BTreeSet<(NodeId, String)>,
) -> bool {
    let Some(node_id) = diagnostic.node_id else {
        return false;
    };
    covered_fields.iter().any(|(covered_node, covered_path)| {
        *covered_node == node_id
            && diagnostic.message.strip_prefix(covered_path.as_str()).is_some_and(|rest| rest.starts_with(": "))
    })
}

fn check_condition_merge_all_deadlocks(
    workflow: &Workflow,
    topology: &WorkflowTopology,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) -> BTreeSet<NodeId> {
    let mut deadlocked_merges = BTreeSet::new();
    let (_, topo_order, _) = topology.topological_waves();

    let merge_all_nodes: Vec<NodeId> = topology
        .node_ids
        .iter()
        .copied()
        .filter(|&node_id| {
            matches!(
                workflow.node_config(node_id),
                Some(NodeConfig::Merge(cfg)) if cfg.policy == MergePolicy::All
            )
        })
        .collect();
    if merge_all_nodes.is_empty() {
        return deadlocked_merges;
    }

    for &cond_id in &topology.node_ids {
        let Some(NodeConfig::Condition(cond_cfg)) = workflow.node_config(cond_id) else {
            continue;
        };
        let Some(cond_node) = workflow.graph.node(cond_id) else {
            continue;
        };

        let mut branch_port_skips: Vec<(String, &ConditionPredicate, BTreeSet<NodeId>, BTreeSet<PortId>)> = Vec::new();
        for branch in &cond_cfg.branches {
            let Some(port) = cond_node.output_ports.iter().find(|port| port.label == branch.label) else {
                continue;
            };
            let (skipped_nodes, skipped_ports) =
                forced_skips_when_port_disabled(workflow, topology, &topo_order, port.id);
            branch_port_skips.push((branch.label.clone(), &branch.predicate, skipped_nodes, skipped_ports));
        }

        let cond_name = topology.display_name(cond_id);

        for &merge_id in &merge_all_nodes {
            let mut reported_for_pair = false;
            for left_idx in 0..branch_port_skips.len() {
                if reported_for_pair {
                    break;
                }
                for right_idx in (left_idx + 1)..branch_port_skips.len() {
                    let (ref left_label, left_pred, ref left_nodes, ref left_ports) = branch_port_skips[left_idx];
                    let (ref right_label, right_pred, ref right_nodes, ref right_ports) = branch_port_skips[right_idx];

                    if !predicates_mutually_exclusive(left_pred, right_pred) {
                        continue;
                    }
                    let left_blocks_merge = merge_all_input_blocked(topology, merge_id, left_nodes, left_ports);
                    let right_blocks_merge = merge_all_input_blocked(topology, merge_id, right_nodes, right_ports);

                    if left_blocks_merge && right_blocks_merge {
                        deadlocked_merges.insert(merge_id);
                        let merge_name = topology.display_name(merge_id);
                        diagnostics.push(ShiftLeftDiagnostic {
                            severity: ShiftLeftSeverity::Fatal,
                            code: ShiftLeftDiagnosticCode::ConditionMergeAllDeadlock,
                            node_id: Some(merge_id),
                            node_label: Some(merge_name.clone()),
                            edge_source: Some(cond_id),
                            edge_target: Some(merge_id),
                            message: format!(
                                "Merge(All) node '{merge_name}' is guaranteed to deadlock: required inputs depend exclusively on mutually exclusive branches '{left_label}' and '{right_label}' of condition '{cond_name}'"
                            ),
                            remediation: Some(format!(
                                "change '{merge_name}' merge policy from 'all' to 'first' (or 'collect') or split into separate terminal sinks"
                            )),
                        });
                        reported_for_pair = true;
                        break;
                    }
                }
            }
        }
    }

    deadlocked_merges
}

fn forced_skips_when_port_disabled(
    workflow: &Workflow,
    topology: &WorkflowTopology,
    topo_order: &[NodeId],
    disabled_port: PortId,
) -> (BTreeSet<NodeId>, BTreeSet<PortId>) {
    let mut skipped_nodes = BTreeSet::new();
    let mut skipped_ports = BTreeSet::from([disabled_port]);

    for &node_id in topo_order {
        let incoming_data = topology.incoming_edges.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
        let incoming_bindings = topology.incoming_bindings.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
        let incoming_ctrl: Vec<NodeId> = topology
            .control_dependencies
            .iter()
            .filter_map(|&(src, dst)| (dst == node_id).then_some(src))
            .collect();

        let total_inputs =
            incoming_data.len().saturating_add(incoming_ctrl.len()).saturating_add(incoming_bindings.len());
        if total_inputs == 0 {
            continue;
        }

        let mut skipped_input_count = 0usize;
        for edge in incoming_data {
            if skipped_ports.contains(&edge.source_port) || skipped_nodes.contains(&edge.source_node) {
                skipped_input_count = skipped_input_count.saturating_add(1);
            }
        }
        for binding in incoming_bindings {
            if binding.source_port.is_some_and(|port| skipped_ports.contains(&port))
                || skipped_nodes.contains(&binding.source_node)
            {
                skipped_input_count = skipped_input_count.saturating_add(1);
            }
        }
        for src in &incoming_ctrl {
            if skipped_nodes.contains(src) {
                skipped_input_count = skipped_input_count.saturating_add(1);
            }
        }

        let node_is_skipped = match workflow.node_config(node_id) {
            Some(NodeConfig::Merge(cfg)) => match cfg.policy {
                MergePolicy::All => skipped_input_count > 0,
                MergePolicy::First | MergePolicy::Last | MergePolicy::Collect => skipped_input_count == total_inputs,
                MergePolicy::Settled => false,
            },
            _ => skipped_input_count > 0,
        };

        if node_is_skipped {
            skipped_nodes.insert(node_id);
            if let Some(node) = workflow.graph.node(node_id) {
                for port in &node.output_ports {
                    skipped_ports.insert(port.id);
                }
            }
        }
    }

    (skipped_nodes, skipped_ports)
}

fn merge_all_input_blocked(
    topology: &WorkflowTopology,
    merge_id: NodeId,
    skipped_nodes: &BTreeSet<NodeId>,
    skipped_ports: &BTreeSet<PortId>,
) -> bool {
    let data_blocked = topology.incoming_edges.get(&merge_id).is_some_and(|edges| {
        edges
            .iter()
            .any(|edge| skipped_ports.contains(&edge.source_port) || skipped_nodes.contains(&edge.source_node))
    });
    if data_blocked {
        return true;
    }
    topology
        .control_dependencies
        .iter()
        .any(|&(src, dst)| dst == merge_id && skipped_nodes.contains(&src))
}

fn check_broken_template_refs(
    workflow: &Workflow,
    topology: &WorkflowTopology,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) -> BTreeSet<(NodeId, String)> {
    let ancestors = topology.strict_ancestors();
    let mut covered_fields = BTreeSet::new();

    let mut label_to_nodes: BTreeMap<&str, Vec<NodeId>> = BTreeMap::new();
    let mut output_port_owner: BTreeMap<PortId, NodeId> = BTreeMap::new();
    for node in workflow.graph.nodes() {
        label_to_nodes.entry(node.label.as_str()).or_default().push(node.id);
        for port in &node.output_ports {
            output_port_owner.insert(port.id, node.id);
        }
    }

    for &node_id in &topology.node_ids {
        let Some(config) = workflow.node_config(node_id) else {
            continue;
        };
        let node_name = topology.display_name(node_id);
        let node_ancestors = ancestors.get(&node_id);
        let fields = collect_template_fields(config);

        for field in fields {
            let diag_count_before = diagnostics.len();
            for span in extract_template_spans(&field.text) {
                match span {
                    TemplateSpan::Malformed(reason) => {
                        diagnostics.push(ShiftLeftDiagnostic {
                            severity: ShiftLeftSeverity::Fatal,
                            code: ShiftLeftDiagnosticCode::BrokenTemplateRef,
                            node_id: Some(node_id),
                            node_label: Some(node_name.clone()),
                            edge_source: None,
                            edge_target: None,
                            message: format!(
                                "node '{node_name}' field '{}' has malformed template expression: {reason}",
                                field.display_path
                            ),
                            remediation: Some(
                                "use valid '{{node:<id>:port:<port_id>}}' syntax, or escape literal braces as '\\{{' / '\\}}' (avoid unescaped adjacent '}}' such as nested shell '${A:-${B:-}}')"
                                    .to_string(),
                            ),
                        });
                    }
                    TemplateSpan::Body(body) => {
                        validate_template_body(
                            TemplateValidationCtx {
                                workflow,
                                topology,
                                consumer_id: node_id,
                                consumer_name: &node_name,
                                field_path: &field.display_path,
                                body: &body,
                                node_ancestors,
                                label_to_nodes: &label_to_nodes,
                                output_port_owner: &output_port_owner,
                            },
                            diagnostics,
                        );
                    }
                }
            }
            if diagnostics.len() > diag_count_before {
                covered_fields.insert((node_id, field.validation_path));
            }
        }
    }

    covered_fields
}

struct TemplateValidationCtx<'a> {
    workflow: &'a Workflow,
    topology: &'a WorkflowTopology,
    consumer_id: NodeId,
    consumer_name: &'a str,
    field_path: &'a str,
    body: &'a str,
    node_ancestors: Option<&'a BTreeSet<NodeId>>,
    label_to_nodes: &'a BTreeMap<&'a str, Vec<NodeId>>,
    output_port_owner: &'a BTreeMap<PortId, NodeId>,
}

fn validate_template_body(ctx: TemplateValidationCtx<'_>, diagnostics: &mut Vec<ShiftLeftDiagnostic>) {
    let trimmed = ctx.body.trim();
    if trimmed.is_empty() {
        diagnostics.push(ShiftLeftDiagnostic {
            severity: ShiftLeftSeverity::Fatal,
            code: ShiftLeftDiagnosticCode::BrokenTemplateRef,
            node_id: Some(ctx.consumer_id),
            node_label: Some(ctx.consumer_name.to_string()),
            edge_source: None,
            edge_target: None,
            message: format!(
                "node '{}' field '{}' contains an empty template expression '{{{{}}}}'",
                ctx.consumer_name, ctx.field_path
            ),
            remediation: Some("remove the empty expression or reference an upstream node output".to_string()),
        });
        return;
    }

    if trimmed.starts_with("node:") {
        let wrapped = format!("{{{{{trimmed}}}}}");
        match crate::expressions::parse_expression_template(&wrapped) {
            Ok(template) => {
                for segment in template.segments {
                    let crate::expressions::ExpressionSegment::Reference(reference) = segment else {
                        continue;
                    };
                    let ref_node = NodeId(reference.node_id);
                    let ref_port = PortId(reference.port_id.0);
                    if ref_node == ctx.consumer_id {
                        diagnostics.push(broken_ref(
                            ctx.consumer_id,
                            ctx.consumer_name,
                            ctx.field_path,
                            format!("template '{{{{{trimmed}}}}}' references the consumer node itself"),
                        ));
                    } else if ctx.workflow.graph.node(ref_node).is_none() {
                        diagnostics.push(broken_ref(
                            ctx.consumer_id,
                            ctx.consumer_name,
                            ctx.field_path,
                            format!("template '{{{{{trimmed}}}}}' references missing node {ref_node}"),
                        ));
                    } else if ctx.output_port_owner.get(&ref_port) != Some(&ref_node) {
                        diagnostics.push(broken_ref(
                            ctx.consumer_id,
                            ctx.consumer_name,
                            ctx.field_path,
                            format!(
                                "template '{{{{{trimmed}}}}}' references missing output port {ref_port} on node {ref_node}"
                            ),
                        ));
                    } else if !ctx.node_ancestors.is_some_and(|anc| anc.contains(&ref_node)) {
                        let producer_name = ctx.topology.display_name(ref_node);
                        diagnostics.push(broken_ref(
                            ctx.consumer_id,
                            ctx.consumer_name,
                            ctx.field_path,
                            format!(
                                "template '{{{{{trimmed}}}}}' references '{producer_name}' ({ref_node}), which is not a strict topological ancestor of '{}'",
                                ctx.consumer_name
                            ),
                        ));
                    }
                }
            }
            Err(error) => {
                diagnostics.push(broken_ref(
                    ctx.consumer_id,
                    ctx.consumer_name,
                    ctx.field_path,
                    format!("invalid template expression '{{{{{trimmed}}}}}': {error}"),
                ));
            }
        }
        return;
    }

    let stripped = trimmed.strip_prefix("steps.").or_else(|| trimmed.strip_prefix("nodes.")).unwrap_or(trimmed);
    let head = stripped.split(['.', ':', '|', '[', ' ', '\t']).next().unwrap_or("").trim();

    if head.is_empty() {
        diagnostics.push(broken_ref(
            ctx.consumer_id,
            ctx.consumer_name,
            ctx.field_path,
            format!("template '{{{{{trimmed}}}}}' does not identify a producer node"),
        ));
        return;
    }

    let resolved: Option<NodeId> = ctx
        .label_to_nodes
        .get(head)
        .and_then(|ids| ids.first().copied())
        .or_else(|| head.parse::<u64>().ok().map(NodeId).filter(|id| ctx.workflow.graph.node(*id).is_some()));

    let Some(producer_id) = resolved else {
        diagnostics.push(broken_ref(
            ctx.consumer_id,
            ctx.consumer_name,
            ctx.field_path,
            format!("template '{{{{{trimmed}}}}}' references unknown node '{head}'"),
        ));
        return;
    };

    if producer_id == ctx.consumer_id {
        diagnostics.push(broken_ref(
            ctx.consumer_id,
            ctx.consumer_name,
            ctx.field_path,
            format!("template '{{{{{trimmed}}}}}' references the consumer node itself"),
        ));
        return;
    }

    if !ctx.node_ancestors.is_some_and(|anc| anc.contains(&producer_id)) {
        let producer_name = ctx.topology.display_name(producer_id);
        diagnostics.push(broken_ref(
            ctx.consumer_id,
            ctx.consumer_name,
            ctx.field_path,
            format!(
                "template '{{{{{trimmed}}}}}' references '{producer_name}', which is not a strict topological ancestor of '{}'",
                ctx.consumer_name
            ),
        ));
        return;
    }

    let producer_name = ctx.topology.display_name(producer_id);
    diagnostics.push(broken_ref(
        ctx.consumer_id,
        ctx.consumer_name,
        ctx.field_path,
        format!(
            "template '{{{{{trimmed}}}}}' uses unsupported syntax for ancestor '{producer_name}'; Lattice expressions must start with 'node:' (e.g. '{{{{node:{}:port:<port_id>}}}}')",
            producer_id.0
        ),
    ));
}

fn broken_ref(node_id: NodeId, node_name: &str, field_path: &str, detail: String) -> ShiftLeftDiagnostic {
    ShiftLeftDiagnostic {
        severity: ShiftLeftSeverity::Fatal,
        code: ShiftLeftDiagnosticCode::BrokenTemplateRef,
        node_id: Some(node_id),
        node_label: Some(node_name.to_string()),
        edge_source: None,
        edge_target: None,
        message: format!("node '{node_name}' field '{field_path}': {detail}"),
        remediation: Some(
            "ensure the referenced node exists and is connected upstream via a directed edge or control dependency"
                .to_string(),
        ),
    }
}

enum TemplateSpan {
    Body(String),
    Malformed(&'static str),
}

fn extract_template_spans(input: &str) -> Vec<TemplateSpan> {
    let mut spans = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("\\{{") {
            rest = after;
        } else if let Some(after) = rest.strip_prefix("\\}}") {
            rest = after;
        } else if let Some(after_open) = rest.strip_prefix("{{") {
            if let Some(close_idx) = after_open.find("}}") {
                spans.push(TemplateSpan::Body(after_open[..close_idx].to_string()));
                rest = &after_open[close_idx + 2..];
            } else {
                spans.push(TemplateSpan::Malformed("missing closing '}}' delimiter"));
                break;
            }
        } else if let Some(after_close) = rest.strip_prefix("}}") {
            spans.push(TemplateSpan::Malformed("unexpected closing '}}' delimiter"));
            rest = after_close;
        } else if let Some(ch) = rest.chars().next() {
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    spans
}

struct TemplateField {
    display_path: String,
    validation_path: String,
    text: String,
}

impl TemplateField {
    fn same(path: impl Into<String>, text: String) -> Self {
        let path = path.into();
        Self {
            validation_path: path.clone(),
            display_path: path,
            text,
        }
    }

    fn mapped(display_path: String, validation_path: String, text: String) -> Self {
        Self {
            display_path,
            validation_path,
            text,
        }
    }
}

fn collect_template_fields(config: &NodeConfig) -> Vec<TemplateField> {
    let mut fields = Vec::new();
    match config {
        NodeConfig::Shell { command, cwd, env, .. } => {
            fields.push(TemplateField::same("shell.command", command.clone()));
            if let Some(cwd) = cwd {
                fields.push(TemplateField::same("shell.cwd", cwd.clone()));
            }
            let mut sorted_env: Vec<(&String, &String)> = env.iter().collect();
            sorted_env.sort_by(|left, right| left.0.cmp(right.0));
            for (key, value) in sorted_env {
                fields.push(TemplateField::mapped(
                    format!("shell.env[{key}]"),
                    format!("shell.env[{key:?}]"),
                    value.clone(),
                ));
            }
        }
        NodeConfig::Http {
            method,
            url,
            headers,
            body,
            ..
        } => {
            fields.push(TemplateField::same("http.method", method.clone()));
            fields.push(TemplateField::same("http.url", url.clone()));
            let mut sorted_headers: Vec<(&String, &String)> = headers.iter().collect();
            sorted_headers.sort_by(|left, right| left.0.cmp(right.0));
            for (key, value) in sorted_headers {
                fields.push(TemplateField::mapped(
                    format!("http.headers[{key}]"),
                    format!("http.headers[{key:?}]"),
                    value.clone(),
                ));
            }
            if let Some(body) = body {
                fields.push(TemplateField::same("http.body", body.clone()));
            }
        }
        NodeConfig::File {
            path,
            content,
            allowed_roots,
            ..
        } => {
            fields.push(TemplateField::same("file.path", path.clone()));
            if let Some(content) = content {
                fields.push(TemplateField::same("file.content", content.clone()));
            }
            for (idx, root) in allowed_roots.iter().enumerate() {
                fields.push(TemplateField::same(format!("file.allowed_roots[{idx}]"), root.clone()));
            }
        }
        NodeConfig::ImageInput {
            path, allowed_roots, ..
        } => {
            fields.push(TemplateField::same("image_input.path", path.clone()));
            for (idx, root) in allowed_roots.iter().enumerate() {
                fields.push(TemplateField::same(format!("image_input.allowed_roots[{idx}]"), root.clone()));
            }
        }
        NodeConfig::Agent(settings) => {
            fields.push(TemplateField::same("agent.prompt", settings.prompt.clone()));
            if let Some(model_hint) = &settings.model_hint {
                fields.push(TemplateField::same("agent.model_hint", model_hint.clone()));
            }
            fields.push(TemplateField::same("agent.tool_policy", settings.tool_policy.clone()));
            for (idx, reference) in settings.context_refs.iter().enumerate() {
                fields.push(TemplateField::same(format!("agent.context_refs[{idx}]"), reference.clone()));
            }
            if let Some(cwd) = &settings.cwd {
                fields.push(TemplateField::same("agent.cwd", cwd.clone()));
            }
            if let Some(session) = &settings.session {
                fields.push(TemplateField::same("agent.session", session.clone()));
            }
        }
        NodeConfig::Operation(_)
        | NodeConfig::OperationPack(_)
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_)
        | NodeConfig::Approval(_) => {}
    }
    fields
}

fn check_shell_injection_hazards(
    workflow: &Workflow,
    topology: &WorkflowTopology,
    strict: bool,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) {
    let severity = if strict {
        ShiftLeftSeverity::Fatal
    } else {
        ShiftLeftSeverity::Warning
    };

    for &node_id in &topology.node_ids {
        let Some(NodeConfig::Shell { command, .. }) = workflow.node_config(node_id) else {
            continue;
        };
        let hazardous = find_shell_injection_expressions(command);
        if hazardous.is_empty() {
            continue;
        }
        let node_name = topology.display_name(node_id);
        for expr in hazardous {
            diagnostics.push(ShiftLeftDiagnostic {
                severity,
                code: ShiftLeftDiagnosticCode::ShellInjectionHazard,
                node_id: Some(node_id),
                node_label: Some(node_name.clone()),
                edge_source: None,
                edge_target: None,
                message: format!(
                    "shell node '{node_name}' interpolates '{{{{{expr}}}}}' directly inside shell command string"
                ),
                remediation: Some(
                    "pass template values via node 'env' bindings and reference them as quoted \"$VAR\", or pass via argv instead of interpolating {{...}} into shell commands"
                        .to_string(),
                ),
            });
        }
    }
}

fn find_shell_injection_expressions(command: &str) -> Vec<String> {
    let invokes_nested_shell = command_invokes_shell_c(command);
    let mut results = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut rest = command;

    while !rest.is_empty() {
        if escaped {
            escaped = false;
            if let Some(ch) = rest.chars().next() {
                rest = &rest[ch.len_utf8()..];
            }
            continue;
        }
        if let Some(after) = rest.strip_prefix("\\{{") {
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix("\\}}") {
            rest = after;
            continue;
        }
        if let Some(after_open) = rest.strip_prefix("{{")
            && let Some(close_idx) = after_open.find("}}")
        {
            let body = after_open[..close_idx].trim();
            if !body.is_empty() && (!in_single || invokes_nested_shell) {
                results.push(body.to_string());
            }
            rest = &after_open[close_idx + 2..];
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            _ => {}
        }
        rest = &rest[ch.len_utf8()..];
    }

    results
}

fn command_invokes_shell_c(command: &str) -> bool {
    let tokens: Vec<&str> = command.split_whitespace().collect();
    for pair in tokens.windows(2) {
        let prog = pair[0].rsplit('/').next().unwrap_or(pair[0]);
        let is_shell = matches!(prog, "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash");
        if is_shell && pair[1].starts_with('-') && pair[1].contains('c') {
            return true;
        }
    }
    false
}

fn check_unbounded_execution(
    workflow: &Workflow,
    topology: &WorkflowTopology,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) {
    for &node_id in &topology.node_ids {
        let Some(config) = workflow.node_config(node_id) else {
            continue;
        };
        let node_name = topology.display_name(node_id);
        match config {
            NodeConfig::Shell { timeout_secs, .. } => {
                if *timeout_secs == 0 {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!("shell node '{node_name}' has no explicit timeout bound (timeout_secs = 0)"),
                        "set a positive finite timeout_secs (e.g. 60 or 300)",
                    ));
                } else if *timeout_secs > MAX_RECOMMENDED_TIMEOUT_SECS {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!(
                            "shell node '{node_name}' timeout_secs ({timeout_secs}s) exceeds recommended bound ({MAX_RECOMMENDED_TIMEOUT_SECS}s)"
                        ),
                        "reduce timeout_secs to a bounded duration <= 86400s",
                    ));
                }
            }
            NodeConfig::Http { timeout_secs, .. } => {
                if *timeout_secs == 0 {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!("HTTP node '{node_name}' has no explicit timeout bound (timeout_secs = 0)"),
                        "set a positive finite timeout_secs (e.g. 30 or 60)",
                    ));
                } else if *timeout_secs > MAX_RECOMMENDED_TIMEOUT_SECS {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!(
                            "HTTP node '{node_name}' timeout_secs ({timeout_secs}s) exceeds recommended bound ({MAX_RECOMMENDED_TIMEOUT_SECS}s)"
                        ),
                        "reduce timeout_secs to a bounded duration <= 86400s",
                    ));
                }
            }
            NodeConfig::Operation(plan) => {
                if plan.bounds.timeout_seconds == 0 {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!("operation node '{node_name}' has no explicit timeout bound (timeout_seconds = 0)"),
                        "set a positive finite bounds.timeout_seconds",
                    ));
                }
            }
            NodeConfig::OperationPack(pack_config) => {
                if pack_config.timeout_secs == Some(0) {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!("operation pack node '{node_name}' has timeout_secs = 0"),
                        "omit timeout_secs to inherit admitted pack bounds or set a positive finite timeout_secs",
                    ));
                } else if let Some(timeout_secs) = pack_config.timeout_secs
                    && timeout_secs > MAX_RECOMMENDED_TIMEOUT_SECS
                {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!(
                            "operation pack node '{node_name}' timeout_secs ({timeout_secs}s) exceeds recommended bound ({MAX_RECOMMENDED_TIMEOUT_SECS}s)"
                        ),
                        "reduce timeout_secs to a bounded duration <= 86400s",
                    ));
                }
            }
            NodeConfig::Agent(settings) => {
                let policy = settings.tool_policy.trim();
                let has_timeout_annotation = settings.prompt.contains("@timeout_secs:");
                let unrestricted_tools = policy.is_empty()
                    || policy.eq_ignore_ascii_case("unrestricted")
                    || policy.eq_ignore_ascii_case("allow_all")
                    || policy == "*";
                if unrestricted_tools && !has_timeout_annotation {
                    diagnostics.push(unbounded_warning(
                        node_id,
                        &node_name,
                        format!("agent node '{node_name}' has no explicit tool_policy or timeout execution bound"),
                        "declare a bounded agent tool_policy (e.g. 'read_only') or explicit '@timeout_secs:<n>' bound",
                    ));
                }
            }
            NodeConfig::File { .. }
            | NodeConfig::ImageInput { .. }
            | NodeConfig::Condition(_)
            | NodeConfig::Merge(_)
            | NodeConfig::Subworkflow(_)
            | NodeConfig::Approval(_) => {}
        }

        if let Some(runner) = workflow.node_runner_settings(node_id)
            && let Some(reason) = check_retry_policy_unbounded(&runner.retry_policy)
        {
            diagnostics.push(unbounded_warning(
                node_id,
                &node_name,
                format!(
                    "node '{node_name}' has unbounded or excessive retry_policy '{}': {reason}",
                    runner.retry_policy
                ),
                "configure a bounded retry_policy such as 'none' or '3|exponential'",
            ));
        }
    }
}

fn check_retry_policy_unbounded(raw_policy: &str) -> Option<String> {
    let trimmed = raw_policy.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") || trimmed == "0" {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "unbounded" | "infinite" | "unlimited" | "forever" | "always")
        || lower.contains("unbounded")
        || lower.contains("infinite")
        || lower.contains("unlimited")
    {
        return Some("retries are unbounded".to_string());
    }
    let count_part = trimmed
        .split(['|', ',', ';', ' '])
        .next()
        .unwrap_or("")
        .trim()
        .strip_prefix("max_attempts=")
        .or_else(|| trimmed.strip_prefix("max_retries="))
        .unwrap_or_else(|| trimmed.split(['|', ',', ';', ' ']).next().unwrap_or("").trim());
    if let Ok(attempts) = count_part.parse::<u64>()
        && attempts > MAX_RECOMMENDED_RETRIES
    {
        return Some(format!("retry count {attempts} exceeds recommended ceiling of {MAX_RECOMMENDED_RETRIES}"));
    }
    None
}

fn unbounded_warning(node_id: NodeId, node_name: &str, message: String, remediation: &str) -> ShiftLeftDiagnostic {
    ShiftLeftDiagnostic {
        severity: ShiftLeftSeverity::Warning,
        code: ShiftLeftDiagnosticCode::UnboundedExecution,
        node_id: Some(node_id),
        node_label: Some(node_name.to_string()),
        edge_source: None,
        edge_target: None,
        message,
        remediation: Some(remediation.to_string()),
    }
}

fn check_dead_branches_and_orphans(
    workflow: &Workflow,
    topology: &WorkflowTopology,
    deadlocked_merges: &BTreeSet<NodeId>,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) {
    let connected_source_ports: BTreeSet<PortId> = topology
        .data_edges
        .iter()
        .map(|edge| edge.source_port)
        .chain(topology.implicit_binding_edges.iter().filter_map(|edge| edge.source_port))
        .collect();

    for &node_id in &topology.node_ids {
        if !matches!(workflow.node_config(node_id), Some(NodeConfig::Condition(_))) {
            continue;
        }
        let Some(node) = workflow.graph.node(node_id) else {
            continue;
        };
        let node_name = topology.display_name(node_id);
        for port in &node.output_ports {
            if !connected_source_ports.contains(&port.id) {
                diagnostics.push(ShiftLeftDiagnostic {
                    severity: ShiftLeftSeverity::Warning,
                    code: ShiftLeftDiagnosticCode::DeadBranchOrOrphanNode,
                    node_id: Some(node_id),
                    node_label: Some(node_name.clone()),
                    edge_source: None,
                    edge_target: None,
                    message: format!("condition node '{node_name}' branch '{}' has no outgoing edge", port.label),
                    remediation: Some(format!(
                        "connect branch '{}' to a downstream handler or remove the unused branch",
                        port.label
                    )),
                });
            }
        }
    }

    if topology.node_ids.len() > 1 {
        for &node_id in &topology.node_ids {
            let has_preds = topology.predecessors.get(&node_id).is_some_and(|set| !set.is_empty());
            let has_succs = topology.successors.get(&node_id).is_some_and(|set| !set.is_empty());
            if !has_preds && !has_succs {
                let node_name = topology.display_name(node_id);
                diagnostics.push(ShiftLeftDiagnostic {
                    severity: ShiftLeftSeverity::Warning,
                    code: ShiftLeftDiagnosticCode::DeadBranchOrOrphanNode,
                    node_id: Some(node_id),
                    node_label: Some(node_name.clone()),
                    edge_source: None,
                    edge_target: None,
                    message: format!("orphan node '{node_name}' has no incoming or outgoing edges"),
                    remediation: Some("connect the node into the workflow DAG or remove it".to_string()),
                });
            }
        }
    }

    if !deadlocked_merges.is_empty() {
        let (_, topo_order, _) = topology.topological_waves();
        let mut unreachable = deadlocked_merges.clone();
        for &node_id in &topo_order {
            if deadlocked_merges.contains(&node_id) {
                continue;
            }
            let Some(preds) = topology.predecessors.get(&node_id) else {
                continue;
            };
            if preds.is_empty() {
                continue;
            }
            let blocked = match workflow.node_config(node_id) {
                Some(NodeConfig::Merge(cfg)) => match cfg.policy {
                    MergePolicy::All => preds.iter().any(|pred| unreachable.contains(pred)),
                    MergePolicy::First | MergePolicy::Last | MergePolicy::Collect => {
                        preds.iter().all(|pred| unreachable.contains(pred))
                    }
                    MergePolicy::Settled => false,
                },
                _ => preds.iter().any(|pred| unreachable.contains(pred)),
            };
            if blocked {
                unreachable.insert(node_id);
                let node_name = topology.display_name(node_id);
                diagnostics.push(ShiftLeftDiagnostic {
                    severity: ShiftLeftSeverity::Warning,
                    code: ShiftLeftDiagnosticCode::DeadBranchOrOrphanNode,
                    node_id: Some(node_id),
                    node_label: Some(node_name.clone()),
                    edge_source: None,
                    edge_target: None,
                    message: format!(
                        "node '{node_name}' is unreachable because it depends on a guaranteed-deadlocked Merge(All)"
                    ),
                    remediation: Some("resolve the upstream Merge(All) deadlock".to_string()),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::workflow::WorkflowTimestamp;

    #[test]
    fn predicate_mutual_exclusion_covers_standard_disjoint_pairs() {
        assert!(predicates_mutually_exclusive(
            &ConditionPredicate::BoolEquals(true),
            &ConditionPredicate::BoolEquals(false),
        ));
        assert!(predicates_mutually_exclusive(
            &ConditionPredicate::StringEquals("PASS".to_string()),
            &ConditionPredicate::StringNotEquals("PASS".to_string()),
        ));
        assert!(predicates_mutually_exclusive(
            &ConditionPredicate::StringIn(vec!["A".to_string(), "B".to_string()]),
            &ConditionPredicate::StringIn(vec!["C".to_string(), "D".to_string()]),
        ));
        assert!(predicates_mutually_exclusive(
            &ConditionPredicate::JsonEquals {
                pointer: "/bugs_found".to_string(),
                expected: serde_json::json!(true),
            },
            &ConditionPredicate::JsonEquals {
                pointer: "/bugs_found".to_string(),
                expected: serde_json::json!(false),
            },
        ));
        assert!(!predicates_mutually_exclusive(
            &ConditionPredicate::JsonEquals {
                pointer: "/bugs_found".to_string(),
                expected: serde_json::json!(true),
            },
            &ConditionPredicate::JsonEquals {
                pointer: "/bugs_found".to_string(),
                expected: serde_json::json!(true),
            },
        ));
        assert!(!predicates_mutually_exclusive(
            &ConditionPredicate::JsonEquals {
                pointer: "/a".to_string(),
                expected: serde_json::json!(true),
            },
            &ConditionPredicate::JsonEquals {
                pointer: "/b".to_string(),
                expected: serde_json::json!(false),
            },
        ));
        assert!(!predicates_mutually_exclusive(&ConditionPredicate::Always, &ConditionPredicate::Always,));
        assert!(predicates_mutually_exclusive(
            &ConditionPredicate::JsonEquals {
                pointer: "/passed".to_string(),
                expected: serde_json::json!(true),
            },
            &ConditionPredicate::Else,
        ));
        assert!(predicates_mutually_exclusive(&ConditionPredicate::Else, &ConditionPredicate::Always));
        assert!(!predicates_mutually_exclusive(&ConditionPredicate::Else, &ConditionPredicate::Else));
        assert!(!predicates_mutually_exclusive(
            &ConditionPredicate::StringIn(vec!["A".to_string(), "B".to_string()]),
            &ConditionPredicate::StringIn(vec!["B".to_string(), "C".to_string()]),
        ));
    }

    #[test]
    fn escaped_template_braces_do_not_trigger_broken_ref_or_shell_injection() {
        let mut workflow = Workflow::new("escaped-braces", WorkflowTimestamp::epoch());
        workflow.add_shell_node("jq_step", r#"echo "\{{not_a_template\}}""#);

        let report = lint_workflow_with_options(&workflow, LintOptions { strict: true });
        assert!(report.passed, "escaped braces must not fail lint: {:?}", report.diagnostics);
        assert_eq!(report.warning_count, 0);
    }

    #[test]
    fn nested_posix_shell_fallback_braces_fail_both_lint_and_validate_workflow() {
        let mut workflow = Workflow::new("nested-posix-fallback", WorkflowTimestamp::epoch());
        workflow.add_shell_node("posix_step", r#"printf '%s\n' "${A:-${B:-}}""#);

        let validation = crate::workflow_validation::validate_workflow(&workflow);
        assert!(
            validation.iter().any(|diag| diag.code == WorkflowDiagnosticCode::InvalidExpressionSyntax),
            "validate_workflow must reject unescaped '}}' in nested POSIX fallback: {validation:?}"
        );

        for strict in [false, true] {
            let report = lint_workflow_with_options(&workflow, LintOptions { strict });
            assert!(
                !report.passed,
                "lint (strict={strict}) must reject nested POSIX fallback '${{A:-${{B:-}}}}' to match validate_workflow: {:?}",
                report.diagnostics
            );
            assert_eq!(
                report.fatal_count, 1,
                "expected single deduplicated fatal diagnostic: {:?}",
                report.diagnostics
            );
            assert_eq!(report.diagnostics[0].code, ShiftLeftDiagnosticCode::BrokenTemplateRef);
            assert!(
                report.diagnostics[0].message.contains("unexpected closing '}}' delimiter"),
                "unexpected message: {}",
                report.diagnostics[0].message
            );
        }
    }

    #[test]
    fn escaped_nested_closing_braces_pass_both_lint_and_validate_workflow() {
        let mut workflow = Workflow::new("escaped-nested-braces", WorkflowTimestamp::epoch());
        workflow.add_shell_node("posix_step", r#"printf '%s\n' "${A:-${B:-\}}""#);

        let validation = crate::workflow_validation::validate_workflow(&workflow);
        assert!(
            !crate::workflow_validation::has_fatal_diagnostics(&validation),
            "validate_workflow must accept escaped '\\}}': {validation:?}"
        );

        let report = lint_workflow_with_options(&workflow, LintOptions { strict: true });
        assert!(report.passed, "lint must accept escaped '\\}}': {:?}", report.diagnostics);
        assert_eq!(report.fatal_count, 0);
    }

    #[test]
    fn retry_policy_ceiling_flags_unbounded_and_excessive_counts() {
        assert!(check_retry_policy_unbounded("none").is_none());
        assert!(check_retry_policy_unbounded("3|exponential").is_none());
        assert!(check_retry_policy_unbounded("unbounded").is_some());
        assert!(check_retry_policy_unbounded("25|exponential").is_some());
        assert!(check_retry_policy_unbounded("max_attempts=99").is_some());
    }
}
