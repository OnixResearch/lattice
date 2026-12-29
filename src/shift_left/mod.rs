//! Shift-left static workflow verification, planning, typed edge contracts, and
//! deterministic branch simulation.
//!
//! All core analyses (`lint_workflow`, `check_edge_contracts`,
//! `explain_workflow_plan`, `simulate_workflow`) are pure and zero-I/O,
//! operating directly on Lattice's `Workflow` model with deterministic
//! `BTreeMap`/`BTreeSet` ordering.

pub mod edge_contracts;
pub mod lint;
pub mod plan;
pub mod sim;

use std::collections::BTreeMap;
use std::collections::BTreeSet;

pub use edge_contracts::EdgeContractSpec;
pub use edge_contracts::QuantitySpec;
pub use edge_contracts::UnitConversionSpec;
pub use edge_contracts::check_edge_contracts;
pub use edge_contracts::extract_node_edge_contract;
pub use lint::LINT_REPORT_SCHEMA;
pub use lint::LintOptions;
pub use lint::ShiftLeftDiagnostic;
pub use lint::ShiftLeftDiagnosticCode;
pub use lint::ShiftLeftSeverity;
pub use lint::WorkflowLintReport;
pub use lint::lint_nickel_file;
pub use lint::lint_nickel_source;
pub use lint::lint_nickel_source_with_options;
pub use lint::lint_workflow;
pub use lint::lint_workflow_with_options;
pub use lint::load_workflow_from_nickel_file;
pub use lint::load_workflow_from_nickel_source;
pub use plan::PLAN_REPORT_SCHEMA;
pub use plan::WorkflowPlanReport;
pub use plan::explain_workflow_plan;
pub use sim::BranchDecision;
pub use sim::DEFAULT_MAX_SCENARIOS;
pub use sim::SIM_REPORT_SCHEMA;
pub use sim::ScenarioStatus;
pub use sim::ScenarioTrace;
pub use sim::SimulationMode;
pub use sim::WorkflowSimulationReport;
pub use sim::simulate_workflow;

use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ResolvedEdge {
    pub source_node: NodeId,
    pub source_port: PortId,
    pub source_port_label: String,
    pub target_node: NodeId,
    pub target_port: PortId,
    pub target_port_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ImplicitBindingEdge {
    pub source_node: NodeId,
    pub source_port: Option<PortId>,
    pub source_port_label: String,
    pub target_node: NodeId,
    pub target_field_path: String,
    pub json_pointer: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct WorkflowTopology {
    pub node_ids: Vec<NodeId>,
    pub display_names: BTreeMap<NodeId, String>,
    pub data_edges: Vec<ResolvedEdge>,
    pub incoming_edges: BTreeMap<NodeId, Vec<ResolvedEdge>>,
    pub implicit_binding_edges: Vec<ImplicitBindingEdge>,
    pub incoming_bindings: BTreeMap<NodeId, Vec<ImplicitBindingEdge>>,
    pub control_dependencies: BTreeSet<(NodeId, NodeId)>,
    pub predecessors: BTreeMap<NodeId, BTreeSet<NodeId>>,
    pub successors: BTreeMap<NodeId, BTreeSet<NodeId>>,
}

impl WorkflowTopology {
    pub(crate) fn from_workflow(workflow: &Workflow) -> Self {
        let mut node_ids: Vec<NodeId> = workflow.graph.nodes().map(|node| node.id).collect();
        node_ids.sort();

        let mut label_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for node in workflow.graph.nodes() {
            let trimmed = node.label.trim();
            let entry = label_counts.entry(trimmed).or_insert(0);
            *entry = entry.saturating_add(1);
        }

        let mut display_names = BTreeMap::new();
        let mut incoming_edges: BTreeMap<NodeId, Vec<ResolvedEdge>> = BTreeMap::new();
        let mut incoming_bindings: BTreeMap<NodeId, Vec<ImplicitBindingEdge>> = BTreeMap::new();
        let mut predecessors: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
        let mut successors: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();

        for node in workflow.graph.nodes() {
            let trimmed = node.label.trim();
            let display = if trimmed.is_empty() {
                format!("node:{}", node.id.0)
            } else if label_counts.get(trimmed).copied().unwrap_or(0) > 1 {
                format!("{trimmed} (node:{})", node.id.0)
            } else {
                trimmed.to_string()
            };
            display_names.insert(node.id, display);
            incoming_edges.insert(node.id, Vec::new());
            incoming_bindings.insert(node.id, Vec::new());
            predecessors.insert(node.id, BTreeSet::new());
            successors.insert(node.id, BTreeSet::new());
        }

        let mut data_edges = Vec::new();
        for edge in workflow.graph.edges() {
            let Some(source_node) = workflow.graph.port_owner(edge.source) else {
                continue;
            };
            let Some(target_node) = workflow.graph.port_owner(edge.target) else {
                continue;
            };
            let Some(source_port) = workflow.graph.port(edge.source) else {
                continue;
            };
            let Some(target_port) = workflow.graph.port(edge.target) else {
                continue;
            };
            let resolved = ResolvedEdge {
                source_node,
                source_port: edge.source,
                source_port_label: source_port.label.clone(),
                target_node,
                target_port: edge.target,
                target_port_label: target_port.label.clone(),
            };
            data_edges.push(resolved);
        }
        data_edges.sort();

        for edge in &data_edges {
            if let Some(list) = incoming_edges.get_mut(&edge.target_node) {
                list.push(edge.clone());
            }
            if let Some(preds) = predecessors.get_mut(&edge.target_node) {
                preds.insert(edge.source_node);
            }
            if let Some(succs) = successors.get_mut(&edge.source_node) {
                succs.insert(edge.target_node);
            }
        }

        let mut control_dependencies = BTreeSet::new();
        for &(src, dst) in &workflow.control_dependencies {
            let source_node = NodeId(src);
            let target_node = NodeId(dst);
            if display_names.contains_key(&source_node) && display_names.contains_key(&target_node) {
                control_dependencies.insert((source_node, target_node));
                if let Some(preds) = predecessors.get_mut(&target_node) {
                    preds.insert(source_node);
                }
                if let Some(succs) = successors.get_mut(&source_node) {
                    succs.insert(target_node);
                }
            }
        }
        let mut implicit_binding_edges = Vec::new();
        for &target_node in &node_ids {
            let Some(crate::engine::workflow::NodeConfig::OperationPack(pack_config)) =
                workflow.node_config(target_node)
            else {
                continue;
            };
            if let Ok(bindings) = crate::operation_pack::node::collect_binding_refs(pack_config) {
                for (field_path, binding) in bindings {
                    let source_node = NodeId(binding.source_node_id);
                    if source_node != target_node && display_names.contains_key(&source_node) {
                        let source_port = workflow.graph.node(source_node).and_then(|node| {
                            node.output_ports
                                .iter()
                                .find(|port| port.label == binding.source_port)
                                .map(|port| port.id)
                        });
                        let edge = ImplicitBindingEdge {
                            source_node,
                            source_port,
                            source_port_label: binding.source_port,
                            target_node,
                            target_field_path: field_path,
                            json_pointer: binding.json_pointer,
                        };
                        implicit_binding_edges.push(edge);
                        if let Some(preds) = predecessors.get_mut(&target_node) {
                            preds.insert(source_node);
                        }
                        if let Some(succs) = successors.get_mut(&source_node) {
                            succs.insert(target_node);
                        }
                    }
                }
            }
        }
        implicit_binding_edges.sort();
        implicit_binding_edges.dedup();
        for edge in &implicit_binding_edges {
            if let Some(list) = incoming_bindings.get_mut(&edge.target_node) {
                list.push(edge.clone());
            }
        }

        Self {
            node_ids,
            display_names,
            data_edges,
            incoming_edges,
            implicit_binding_edges,
            incoming_bindings,
            control_dependencies,
            predecessors,
            successors,
        }
    }

    pub(crate) fn display_name(&self, node_id: NodeId) -> String {
        self.display_names.get(&node_id).cloned().unwrap_or_else(|| format!("node:{}", node_id.0))
    }

    /// Compute deterministic topological waves via Kahn's algorithm.
    /// Returns `(waves, flat_order, has_cycle)`.
    pub(crate) fn topological_waves(&self) -> (Vec<Vec<NodeId>>, Vec<NodeId>, bool) {
        let mut in_degree: BTreeMap<NodeId, usize> = BTreeMap::new();
        for &node_id in &self.node_ids {
            let deg = self.predecessors.get(&node_id).map_or(0, BTreeSet::len);
            in_degree.insert(node_id, deg);
        }

        let mut current_wave: Vec<NodeId> =
            in_degree.iter().filter_map(|(&node_id, &deg)| (deg == 0).then_some(node_id)).collect();
        current_wave.sort();

        let mut waves = Vec::new();
        let mut flat = Vec::with_capacity(self.node_ids.len());

        while !current_wave.is_empty() {
            let mut next_ready = BTreeSet::new();
            for &node_id in &current_wave {
                flat.push(node_id);
                if let Some(succs) = self.successors.get(&node_id) {
                    for &succ in succs {
                        if let Some(deg) = in_degree.get_mut(&succ) {
                            *deg = deg.saturating_sub(1);
                            if *deg == 0 {
                                next_ready.insert(succ);
                            }
                        }
                    }
                }
            }
            waves.push(current_wave);
            current_wave = next_ready.into_iter().collect();
        }

        let has_cycle = flat.len() < self.node_ids.len();
        (waves, flat, has_cycle)
    }

    /// Compute strict upstream ancestors for every node via edge/control-dependency traversal.
    pub(crate) fn strict_ancestors(&self) -> BTreeMap<NodeId, BTreeSet<NodeId>> {
        let mut result = BTreeMap::new();
        for &node_id in &self.node_ids {
            let mut visited = BTreeSet::new();
            let mut stack: Vec<NodeId> =
                self.predecessors.get(&node_id).map(|preds| preds.iter().copied().collect()).unwrap_or_default();
            while let Some(curr) = stack.pop() {
                if visited.insert(curr)
                    && let Some(preds) = self.predecessors.get(&curr)
                {
                    for &pred in preds {
                        if !visited.contains(&pred) {
                            stack.push(pred);
                        }
                    }
                }
            }
            result.insert(node_id, visited);
        }
        result
    }
}
