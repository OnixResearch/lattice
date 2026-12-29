//! Pillar #2: Deterministic exhaustive branch simulator (`lattice.sim.v1`).
//!
//! Pure, zero-I/O symbolic state machine that explores all reachable combinations
//! of `Condition` branch decisions (and/or injected node failure), propagates
//! `Merge(All)` and `Merge(First | Last | Collect)` token semantics, detects
//! exact deadlocked scenarios, and measures branch coverage.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use super::WorkflowTopology;
use super::lint::predicates_mutually_exclusive;
use crate::control_flow::ConditionPredicate;
use crate::control_flow::MergePolicy;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;

pub const SIM_REPORT_SCHEMA: &str = "lattice.sim.v1";
pub const DEFAULT_MAX_SCENARIOS: usize = 256;

/// Mode configuring how `simulate_workflow` explores scenarios.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulationMode {
    AllBranches { max_scenarios: usize },
    FailAtNode { node_id: String },
}

impl Default for SimulationMode {
    fn default() -> Self {
        Self::AllBranches {
            max_scenarios: DEFAULT_MAX_SCENARIOS,
        }
    }
}

/// Terminal outcome of one simulated execution scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioStatus {
    Completed,
    Deadlocked,
    Failed,
}

/// One symbolic branch selection made at a `Condition` node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BranchDecision {
    pub condition_node: String,
    pub selected_branch: String,
}

/// Deterministic trace of one simulated scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioTrace {
    pub scenario_id: usize,
    pub decisions: Vec<BranchDecision>,
    pub executed_nodes: Vec<String>,
    pub skipped_nodes: Vec<String>,
    pub failed_nodes: Vec<String>,
    pub deadlocked_nodes: Vec<String>,
    pub status: ScenarioStatus,
}

/// Complete simulation report (`schema: "lattice.sim.v1"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowSimulationReport {
    pub schema: String,
    pub workflow_name: String,
    pub mode: SimulationMode,
    pub scenarios_run: usize,
    pub completed_scenarios: usize,
    pub deadlocked_scenarios: usize,
    pub failed_scenarios: usize,
    pub truncated: bool,
    pub branches_covered: usize,
    pub total_branches: usize,
    pub branch_coverage_pct: f64,
    pub scenarios: Vec<ScenarioTrace>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimToken {
    Active,
    Skipped,
    Failed,
    Deadlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimNodeOutcome {
    Executed,
    Skipped,
    Failed,
    Deadlocked,
}

#[derive(Debug, Clone, Default)]
struct SimState {
    decisions: Vec<BranchDecision>,
    node_outcomes: BTreeMap<NodeId, SimNodeOutcome>,
    active_ports: BTreeSet<PortId>,
    skipped_ports: BTreeSet<PortId>,
    failed_ports: BTreeSet<PortId>,
    deadlocked_ports: BTreeSet<PortId>,
    covered_branches: BTreeSet<(NodeId, String)>,
}

struct SimContext<'a> {
    workflow: &'a Workflow,
    topology: &'a WorkflowTopology,
    topo_order: &'a [NodeId],
    fail_target: Option<NodeId>,
    max_scenarios: usize,
}

/// Run deterministic symbolic branch simulation over `workflow`.
#[must_use]
pub fn simulate_workflow(workflow: &Workflow, mode: SimulationMode) -> WorkflowSimulationReport {
    let topology = WorkflowTopology::from_workflow(workflow);
    let (_, topo_order, has_cycle) = topology.topological_waves();

    let total_branches: usize = topology
        .node_ids
        .iter()
        .filter_map(|&node_id| match workflow.node_config(node_id) {
            Some(NodeConfig::Condition(cfg)) => Some(cfg.branches.len()),
            _ => None,
        })
        .sum();

    if has_cycle {
        let cycle_nodes: Vec<String> = topology
            .node_ids
            .iter()
            .filter(|id| !topo_order.contains(id))
            .map(|&id| topology.display_name(id))
            .collect();
        let scenario = ScenarioTrace {
            scenario_id: 0,
            decisions: Vec::new(),
            executed_nodes: Vec::new(),
            skipped_nodes: Vec::new(),
            failed_nodes: Vec::new(),
            deadlocked_nodes: cycle_nodes,
            status: ScenarioStatus::Deadlocked,
        };
        return WorkflowSimulationReport {
            schema: SIM_REPORT_SCHEMA.to_string(),
            workflow_name: workflow.meta.name.clone(),
            mode,
            scenarios_run: 1,
            completed_scenarios: 0,
            deadlocked_scenarios: 1,
            failed_scenarios: 0,
            truncated: false,
            branches_covered: 0,
            total_branches,
            branch_coverage_pct: 0.0,
            scenarios: vec![scenario],
        };
    }

    let (max_scenarios, fail_target) = match &mode {
        SimulationMode::AllBranches { max_scenarios } => ((*max_scenarios).max(1), None),
        SimulationMode::FailAtNode { node_id } => {
            (DEFAULT_MAX_SCENARIOS, resolve_target_node(workflow, &topology, node_id))
        }
    };

    let ctx = SimContext {
        workflow,
        topology: &topology,
        topo_order: &topo_order,
        fail_target,
        max_scenarios,
    };

    let mut finished_states = Vec::new();
    let mut truncated = false;
    explore_scenarios(&ctx, 0, SimState::default(), &mut finished_states, &mut truncated);

    let mut all_covered_branches: BTreeSet<(NodeId, String)> = BTreeSet::new();
    let mut completed_scenarios = 0usize;
    let mut deadlocked_scenarios = 0usize;
    let mut failed_scenarios = 0usize;
    let mut scenarios = Vec::with_capacity(finished_states.len());

    for (idx, state) in finished_states.into_iter().enumerate() {
        all_covered_branches.extend(state.covered_branches);

        let mut executed_nodes = Vec::new();
        let mut skipped_nodes = Vec::new();
        let mut failed_nodes = Vec::new();
        let mut deadlocked_nodes = Vec::new();

        for &node_id in &topo_order {
            let name = topology.display_name(node_id);
            match state.node_outcomes.get(&node_id).copied() {
                Some(SimNodeOutcome::Executed) => executed_nodes.push(name),
                Some(SimNodeOutcome::Skipped) => skipped_nodes.push(name),
                Some(SimNodeOutcome::Failed) => failed_nodes.push(name),
                Some(SimNodeOutcome::Deadlocked) => deadlocked_nodes.push(name),
                None => skipped_nodes.push(name),
            }
        }

        let status = if !deadlocked_nodes.is_empty() {
            deadlocked_scenarios = deadlocked_scenarios.saturating_add(1);
            ScenarioStatus::Deadlocked
        } else if !failed_nodes.is_empty() {
            failed_scenarios = failed_scenarios.saturating_add(1);
            ScenarioStatus::Failed
        } else {
            completed_scenarios = completed_scenarios.saturating_add(1);
            ScenarioStatus::Completed
        };

        scenarios.push(ScenarioTrace {
            scenario_id: idx,
            decisions: state.decisions,
            executed_nodes,
            skipped_nodes,
            failed_nodes,
            deadlocked_nodes,
            status,
        });
    }

    let branches_covered = all_covered_branches.len();
    let branch_coverage_pct = if total_branches == 0 {
        100.0
    } else {
        let raw = (branches_covered as f64 / total_branches as f64) * 100.0;
        (raw * 100.0).round() / 100.0
    };

    WorkflowSimulationReport {
        schema: SIM_REPORT_SCHEMA.to_string(),
        workflow_name: workflow.meta.name.clone(),
        mode,
        scenarios_run: scenarios.len(),
        completed_scenarios,
        deadlocked_scenarios,
        failed_scenarios,
        truncated,
        branches_covered,
        total_branches,
        branch_coverage_pct,
        scenarios,
    }
}

fn explore_scenarios(
    ctx: &SimContext<'_>,
    start_idx: usize,
    mut state: SimState,
    finished: &mut Vec<SimState>,
    truncated: &mut bool,
) {
    if finished.len() >= ctx.max_scenarios {
        *truncated = true;
        return;
    }

    let mut idx = start_idx;
    while idx < ctx.topo_order.len() {
        let node_id = ctx.topo_order[idx];
        let Some(outcome) = evaluate_node_readiness(ctx, node_id, &state) else {
            // Node is ready to execute.
            if ctx.fail_target == Some(node_id) {
                mark_node_failed(ctx.workflow, node_id, &mut state);
                idx = idx.saturating_add(1);
                continue;
            }

            if let Some(NodeConfig::Condition(cond_cfg)) = ctx.workflow.node_config(node_id)
                && !cond_cfg.branches.is_empty()
            {
                let cond_name = ctx.topology.display_name(node_id);
                let node_ports =
                    ctx.workflow.graph.node(node_id).map(|node| node.output_ports.as_slice()).unwrap_or(&[]);

                for selected in &cond_cfg.branches {
                    if finished.len() >= ctx.max_scenarios {
                        *truncated = true;
                        return;
                    }
                    let mut forked = state.clone();
                    forked.node_outcomes.insert(node_id, SimNodeOutcome::Executed);
                    forked.decisions.push(BranchDecision {
                        condition_node: cond_name.clone(),
                        selected_branch: selected.label.clone(),
                    });
                    forked.covered_branches.insert((node_id, selected.label.clone()));

                    for branch in &cond_cfg.branches {
                        let Some(port) = node_ports.iter().find(|p| p.label == branch.label) else {
                            continue;
                        };
                        let also_fires = branch.label == selected.label
                            || (branch.predicate == ConditionPredicate::Always
                                && !predicates_mutually_exclusive(&selected.predicate, &branch.predicate));
                        if also_fires {
                            forked.active_ports.insert(port.id);
                            forked.covered_branches.insert((node_id, branch.label.clone()));
                        } else {
                            forked.skipped_ports.insert(port.id);
                        }
                    }

                    explore_scenarios(ctx, idx.saturating_add(1), forked, finished, truncated);
                }
                return;
            }

            mark_node_executed(ctx.workflow, node_id, &mut state);
            idx = idx.saturating_add(1);
            continue;
        };

        match outcome {
            SimNodeOutcome::Skipped => mark_node_skipped(ctx.workflow, node_id, &mut state),
            SimNodeOutcome::Deadlocked => mark_node_deadlocked(ctx.workflow, node_id, &mut state),
            SimNodeOutcome::Failed => mark_node_failed(ctx.workflow, node_id, &mut state),
            SimNodeOutcome::Executed => mark_node_executed(ctx.workflow, node_id, &mut state),
        }
        idx = idx.saturating_add(1);
    }

    if finished.len() < ctx.max_scenarios {
        finished.push(state);
    } else {
        *truncated = true;
    }
}

/// Evaluate whether `node_id` is skipped, deadlocked, or ready (`None` means ready to run).
fn evaluate_node_readiness(ctx: &SimContext<'_>, node_id: NodeId, state: &SimState) -> Option<SimNodeOutcome> {
    let incoming_edges = ctx.topology.incoming_edges.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
    let incoming_bindings = ctx.topology.incoming_bindings.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
    let incoming_ctrl: Vec<NodeId> = ctx
        .topology
        .control_dependencies
        .iter()
        .filter_map(|&(src, dst)| (dst == node_id).then_some(src))
        .collect();

    if incoming_edges.is_empty() && incoming_ctrl.is_empty() && incoming_bindings.is_empty() {
        return None;
    }

    let mut tokens = Vec::with_capacity(
        incoming_edges.len().saturating_add(incoming_ctrl.len()).saturating_add(incoming_bindings.len()),
    );
    for edge in incoming_edges {
        let token = if state.failed_ports.contains(&edge.source_port) {
            SimToken::Failed
        } else if state.deadlocked_ports.contains(&edge.source_port) {
            SimToken::Deadlocked
        } else if state.active_ports.contains(&edge.source_port) {
            SimToken::Active
        } else {
            SimToken::Skipped
        };
        tokens.push(token);
    }
    for binding in incoming_bindings {
        let token = if let Some(source_port) = binding.source_port {
            if state.failed_ports.contains(&source_port) {
                SimToken::Failed
            } else if state.deadlocked_ports.contains(&source_port) {
                SimToken::Deadlocked
            } else if state.active_ports.contains(&source_port) {
                SimToken::Active
            } else {
                SimToken::Skipped
            }
        } else {
            let is_condition = matches!(ctx.workflow.node_config(binding.source_node), Some(NodeConfig::Condition(_)));
            match state.node_outcomes.get(&binding.source_node).copied() {
                Some(SimNodeOutcome::Executed) if is_condition => SimToken::Skipped,
                Some(SimNodeOutcome::Executed) => SimToken::Active,
                Some(SimNodeOutcome::Failed) => SimToken::Failed,
                Some(SimNodeOutcome::Deadlocked) => SimToken::Deadlocked,
                Some(SimNodeOutcome::Skipped) | None => SimToken::Skipped,
            }
        };
        tokens.push(token);
    }
    for src in incoming_ctrl {
        let token = match state.node_outcomes.get(&src).copied() {
            Some(SimNodeOutcome::Executed) => SimToken::Active,
            Some(SimNodeOutcome::Failed) => SimToken::Failed,
            Some(SimNodeOutcome::Deadlocked) => SimToken::Deadlocked,
            Some(SimNodeOutcome::Skipped) | None => SimToken::Skipped,
        };
        tokens.push(token);
    }

    let active_count = tokens.iter().filter(|&&t| t == SimToken::Active).count();
    let skipped_count = tokens.iter().filter(|&&t| t == SimToken::Skipped).count();
    let failed_count = tokens.iter().filter(|&&t| t == SimToken::Failed).count();
    let deadlocked_count = tokens.iter().filter(|&&t| t == SimToken::Deadlocked).count();

    if let Some(NodeConfig::Merge(merge_cfg)) = ctx.workflow.node_config(node_id) {
        return match merge_cfg.policy {
            MergePolicy::All => {
                if failed_count > 0 {
                    Some(SimNodeOutcome::Skipped)
                } else if deadlocked_count > 0 {
                    Some(SimNodeOutcome::Deadlocked)
                } else if active_count == tokens.len()
                    && merge_all_required_ports_satisfied(ctx, node_id, &merge_cfg.required_inputs, state)
                {
                    None
                } else if active_count > 0 && skipped_count > 0 {
                    Some(SimNodeOutcome::Deadlocked)
                } else if active_count > 0 {
                    // Active token arrived on some input, but a required input has no incoming edge at all.
                    Some(SimNodeOutcome::Deadlocked)
                } else {
                    Some(SimNodeOutcome::Skipped)
                }
            }
            MergePolicy::First | MergePolicy::Last | MergePolicy::Collect => {
                if failed_count > 0 {
                    Some(SimNodeOutcome::Skipped)
                } else if active_count > 0 {
                    None
                } else if deadlocked_count > 0 {
                    Some(SimNodeOutcome::Deadlocked)
                } else {
                    Some(SimNodeOutcome::Skipped)
                }
            }
            MergePolicy::Settled => {
                if deadlocked_count > 0 {
                    Some(SimNodeOutcome::Deadlocked)
                } else {
                    None
                }
            }
        };
    }

    if failed_count > 0 {
        Some(SimNodeOutcome::Skipped)
    } else if deadlocked_count > 0 {
        Some(SimNodeOutcome::Deadlocked)
    } else if skipped_count > 0 {
        Some(SimNodeOutcome::Skipped)
    } else {
        None
    }
}

fn merge_all_required_ports_satisfied(
    ctx: &SimContext<'_>,
    merge_id: NodeId,
    required_inputs: &[String],
    state: &SimState,
) -> bool {
    if required_inputs.is_empty() {
        return true;
    }
    let incoming_edges = ctx.topology.incoming_edges.get(&merge_id).map(Vec::as_slice).unwrap_or(&[]);
    required_inputs.iter().all(|req| {
        incoming_edges
            .iter()
            .any(|edge| edge.target_port_label == *req && state.active_ports.contains(&edge.source_port))
    })
}

fn mark_node_executed(workflow: &Workflow, node_id: NodeId, state: &mut SimState) {
    state.node_outcomes.insert(node_id, SimNodeOutcome::Executed);
    if let Some(node) = workflow.graph.node(node_id) {
        for port in &node.output_ports {
            state.active_ports.insert(port.id);
        }
    }
}

fn mark_node_skipped(workflow: &Workflow, node_id: NodeId, state: &mut SimState) {
    state.node_outcomes.insert(node_id, SimNodeOutcome::Skipped);
    if let Some(node) = workflow.graph.node(node_id) {
        for port in &node.output_ports {
            state.skipped_ports.insert(port.id);
        }
    }
}

fn mark_node_failed(workflow: &Workflow, node_id: NodeId, state: &mut SimState) {
    state.node_outcomes.insert(node_id, SimNodeOutcome::Failed);
    if let Some(node) = workflow.graph.node(node_id) {
        for port in &node.output_ports {
            state.failed_ports.insert(port.id);
        }
    }
}

fn mark_node_deadlocked(workflow: &Workflow, node_id: NodeId, state: &mut SimState) {
    state.node_outcomes.insert(node_id, SimNodeOutcome::Deadlocked);
    if let Some(node) = workflow.graph.node(node_id) {
        for port in &node.output_ports {
            state.deadlocked_ports.insert(port.id);
        }
    }
}

fn resolve_target_node(workflow: &Workflow, topology: &WorkflowTopology, target: &str) -> Option<NodeId> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    for &node_id in &topology.node_ids {
        if let Some(node) = workflow.graph.node(node_id)
            && (node.label == trimmed || topology.display_name(node_id) == trimmed)
        {
            return Some(node_id);
        }
    }
    let numeric = trimmed.strip_prefix("node:").unwrap_or(trimmed);
    let parsed = numeric.parse::<u64>().ok()?;
    let candidate = NodeId(parsed);
    workflow.graph.node(candidate).map(|_| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_flow::ConditionBranch;
    use crate::control_flow::ConditionNodeConfig;
    use crate::engine::workflow::WorkflowTimestamp;

    fn wire(workflow: &mut Workflow, src: NodeId, src_label: &str, dst: NodeId, dst_label: &str) {
        let sp = workflow
            .graph
            .node(src)
            .expect("src")
            .output_ports
            .iter()
            .find(|p| p.label == src_label)
            .expect("src port")
            .id;
        let dp = workflow
            .graph
            .node(dst)
            .expect("dst")
            .input_ports
            .iter()
            .find(|p| p.label == dst_label)
            .expect("dst port")
            .id;
        workflow.graph.add_edge(sp, dp).expect("edge");
    }

    #[test]
    fn nested_condition_only_branches_when_reachable_and_respects_max_scenarios() {
        let mut workflow = Workflow::new("nested-cond", WorkflowTimestamp::epoch());
        let root = workflow.add_shell_node("root", "echo start");
        let c1 = workflow.add_condition_node("outer", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "yes".to_string(),
                    predicate: ConditionPredicate::BoolEquals(true),
                },
                ConditionBranch {
                    label: "no".to_string(),
                    predicate: ConditionPredicate::BoolEquals(false),
                },
            ],
        });
        let c2 = workflow.add_condition_node("inner", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "a".to_string(),
                    predicate: ConditionPredicate::StringEquals("a".to_string()),
                },
                ConditionBranch {
                    label: "b".to_string(),
                    predicate: ConditionPredicate::StringEquals("b".to_string()),
                },
            ],
        });
        let leaf_a = workflow.add_shell_node("leaf_a", "echo a");
        let leaf_b = workflow.add_shell_node("leaf_b", "echo b");
        let leaf_no = workflow.add_shell_node("leaf_no", "echo no");

        wire(&mut workflow, root, "stdout", c1, "value");
        wire(&mut workflow, c1, "yes", c2, "value");
        wire(&mut workflow, c1, "no", leaf_no, "stdin");
        wire(&mut workflow, c2, "a", leaf_a, "stdin");
        wire(&mut workflow, c2, "b", leaf_b, "stdin");

        // Reachable scenarios: (yes, a), (yes, b), (no) => 3 scenarios, NOT 4!
        let full = simulate_workflow(&workflow, SimulationMode::AllBranches { max_scenarios: 256 });
        assert_eq!(full.scenarios_run, 3);
        assert_eq!(full.completed_scenarios, 3);
        assert_eq!(full.deadlocked_scenarios, 0);
        assert!(!full.truncated);
        assert_eq!(full.branches_covered, 4);
        assert_eq!(full.total_branches, 4);
        assert!((full.branch_coverage_pct - 100.0).abs() < f64::EPSILON);

        let capped = simulate_workflow(&workflow, SimulationMode::AllBranches { max_scenarios: 2 });
        assert_eq!(capped.scenarios_run, 2);
        assert!(capped.truncated);
    }

    #[test]
    fn simulation_is_byte_for_byte_deterministic() {
        let mut workflow = Workflow::new("determinism", WorkflowTimestamp::epoch());
        let a = workflow.add_shell_node("a", "echo a");
        let b = workflow.add_shell_node("b", "echo b");
        wire(&mut workflow, a, "stdout", b, "stdin");

        let r1 = serde_json::to_string(&simulate_workflow(&workflow, SimulationMode::default())).expect("json");
        let r2 = serde_json::to_string(&simulate_workflow(&workflow, SimulationMode::default())).expect("json");
        assert_eq!(r1, r2);
    }

    #[test]
    fn condition_with_else_branch_simulates_both_branches_without_deadlock() {
        let mut workflow = Workflow::new("cond-else-sim", WorkflowTimestamp::epoch());
        let src = workflow.add_shell_node("eval", "echo '{\"passed\":true}'");
        let gate = workflow.add_condition_node("gate", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "pass".to_string(),
                    predicate: ConditionPredicate::JsonEquals {
                        pointer: "/passed".to_string(),
                        expected: serde_json::json!(true),
                    },
                },
                ConditionBranch {
                    label: "fail".to_string(),
                    predicate: ConditionPredicate::Else,
                },
            ],
        });
        let ok_sink = workflow.add_shell_node("ok_sink", "echo ok");
        let fail_sink = workflow.add_shell_node("fail_sink", "exit 1");

        wire(&mut workflow, src, "stdout", gate, "value");
        wire(&mut workflow, gate, "pass", ok_sink, "stdin");
        wire(&mut workflow, gate, "fail", fail_sink, "stdin");

        let report = simulate_workflow(&workflow, SimulationMode::AllBranches { max_scenarios: 16 });
        assert_eq!(report.scenarios_run, 2);
        assert_eq!(report.completed_scenarios, 2);
        assert_eq!(report.deadlocked_scenarios, 0);
        assert_eq!(report.branches_covered, 2);
        assert_eq!(report.total_branches, 2);
        assert!((report.branch_coverage_pct - 100.0).abs() < f64::EPSILON);
    }
}
