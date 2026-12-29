//! Pillar #1 (Execution Plan): Static topological waves, critical-path latency bound,
//! and per-node authority preflight audit.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use super::WorkflowTopology;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;
use crate::file_node::FileOperationKind;
use crate::operation::CapabilityClass;

pub const PLAN_REPORT_SCHEMA: &str = "lattice.plan.v1";

/// Static execution plan and authority preflight report (`schema: "lattice.plan.v1"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowPlanReport {
    pub schema: String,
    pub workflow_name: String,
    pub node_count: usize,
    pub edge_count: usize,
    pub has_cycle: bool,
    pub waves: Vec<Vec<String>>,
    pub critical_path_nodes: Vec<String>,
    pub estimated_max_timeout_ms: u64,
    pub required_authorities: BTreeMap<String, Vec<String>>,
    pub all_authorities: Vec<String>,
    pub unbounded_nodes: Vec<String>,
}

/// Compute a deterministic static execution plan, critical path, latency bound, and authority map.
#[must_use]
pub fn explain_workflow_plan(workflow: &Workflow) -> WorkflowPlanReport {
    let topology = WorkflowTopology::from_workflow(workflow);
    let (id_waves, topo_order, has_cycle) = topology.topological_waves();

    let waves: Vec<Vec<String>> =
        id_waves.iter().map(|wave| wave.iter().map(|&id| topology.display_name(id)).collect()).collect();

    let mut node_weights: BTreeMap<NodeId, u64> = BTreeMap::new();
    let mut unbounded_nodes = Vec::new();
    let mut required_authorities = BTreeMap::new();
    let mut all_authorities_set = BTreeSet::new();

    for &node_id in &topology.node_ids {
        let name = topology.display_name(node_id);
        let (timeout_ms, is_unbounded) = node_timeout_bound_ms(workflow, node_id);
        node_weights.insert(node_id, timeout_ms);
        if is_unbounded {
            unbounded_nodes.push(name.clone());
        }

        let authorities = node_required_authorities(workflow, node_id);
        for authority in &authorities {
            all_authorities_set.insert(authority.clone());
        }
        required_authorities.insert(name, authorities);
    }

    let (critical_path_ids, estimated_max_timeout_ms) = compute_critical_path(&topology, &topo_order, &node_weights);
    let critical_path_nodes = critical_path_ids.into_iter().map(|id| topology.display_name(id)).collect();

    let existing_pairs: BTreeSet<(NodeId, NodeId)> = topology
        .data_edges
        .iter()
        .map(|edge| (edge.source_node, edge.target_node))
        .chain(topology.control_dependencies.iter().copied())
        .collect();
    let implicit_only_pairs: BTreeSet<(NodeId, NodeId)> = topology
        .implicit_binding_edges
        .iter()
        .map(|edge| (edge.source_node, edge.target_node))
        .filter(|pair| !existing_pairs.contains(pair))
        .collect();

    WorkflowPlanReport {
        schema: PLAN_REPORT_SCHEMA.to_string(),
        workflow_name: workflow.meta.name.clone(),
        node_count: topology.node_ids.len(),
        edge_count: topology
            .data_edges
            .len()
            .saturating_add(topology.control_dependencies.len())
            .saturating_add(implicit_only_pairs.len()),
        has_cycle,
        waves,
        critical_path_nodes,
        estimated_max_timeout_ms,
        required_authorities,
        all_authorities: all_authorities_set.into_iter().collect(),
        unbounded_nodes,
    }
}

fn compute_critical_path(
    topology: &WorkflowTopology,
    topo_order: &[NodeId],
    weights_ms: &BTreeMap<NodeId, u64>,
) -> (Vec<NodeId>, u64) {
    let mut dist_ms: BTreeMap<NodeId, u64> = BTreeMap::new();
    let mut depth: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut prev: BTreeMap<NodeId, Option<NodeId>> = BTreeMap::new();

    for &node_id in topo_order {
        let own_ms = weights_ms.get(&node_id).copied().unwrap_or(0);
        let mut best_pred: Option<NodeId> = None;
        let mut best_score = (0u64, 0usize);

        if let Some(preds) = topology.predecessors.get(&node_id) {
            for &pred in preds {
                let Some(&pred_ms) = dist_ms.get(&pred) else {
                    continue;
                };
                let pred_depth = depth.get(&pred).copied().unwrap_or(0);
                let candidate = (pred_ms, pred_depth);
                if best_pred.is_none() || candidate > best_score {
                    best_pred = Some(pred);
                    best_score = candidate;
                }
            }
        }

        dist_ms.insert(node_id, best_score.0.saturating_add(own_ms));
        depth.insert(node_id, best_score.1.saturating_add(1));
        prev.insert(node_id, best_pred);
    }

    let mut best_sink: Option<NodeId> = None;
    let mut best_sink_score = (0u64, 0usize);
    for &node_id in topo_order {
        let score = (dist_ms.get(&node_id).copied().unwrap_or(0), depth.get(&node_id).copied().unwrap_or(0));
        if best_sink.is_none() || score > best_sink_score {
            best_sink = Some(node_id);
            best_sink_score = score;
        }
    }

    let mut path = Vec::new();
    let mut cursor = best_sink;
    while let Some(curr) = cursor {
        path.push(curr);
        cursor = prev.get(&curr).copied().flatten();
    }
    path.reverse();

    (path, best_sink_score.0)
}

fn node_timeout_bound_ms(workflow: &Workflow, node_id: NodeId) -> (u64, bool) {
    let Some(config) = workflow.node_config(node_id) else {
        return (0, false);
    };
    match config {
        NodeConfig::Shell { timeout_secs, .. } | NodeConfig::Http { timeout_secs, .. } => {
            if *timeout_secs == 0 {
                (0, true)
            } else {
                (timeout_secs.saturating_mul(1_000), false)
            }
        }
        NodeConfig::Operation(plan) => {
            if plan.bounds.timeout_seconds == 0 {
                (0, true)
            } else {
                (plan.bounds.timeout_seconds.saturating_mul(1_000), false)
            }
        }
        NodeConfig::OperationPack(pack_config) => match pack_config.timeout_secs {
            Some(0) => (0, true),
            Some(secs) => (secs.saturating_mul(1_000), false),
            None => (crate::operation_pack::node::DEFAULT_ESTIMATED_TIMEOUT_MS, false),
        },
        NodeConfig::Approval(approval) => (approval.expiry.decision_ttl_millis, false),
        NodeConfig::Agent(settings) => {
            if let Some(secs) = extract_timeout_secs_annotation(&settings.prompt) {
                (secs.saturating_mul(1_000), false)
            } else {
                (0, true)
            }
        }
        NodeConfig::File { .. }
        | NodeConfig::ImageInput { .. }
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_) => (0, false),
    }
}

fn extract_timeout_secs_annotation(text: &str) -> Option<u64> {
    let marker = "@timeout_secs:";
    let pos = text.find(marker)?;
    let rest = &text[pos + marker.len()..];
    let end = rest.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(rest.len());
    let secs = rest[..end].parse::<u64>().ok()?;
    (secs > 0).then_some(secs)
}

fn node_required_authorities(workflow: &Workflow, node_id: NodeId) -> Vec<String> {
    let mut authorities = BTreeSet::new();
    let Some(config) = workflow.node_config(node_id) else {
        return Vec::new();
    };

    match config {
        NodeConfig::Shell { .. } => {
            authorities.insert("local_shell".to_string());
        }
        NodeConfig::Http { .. } => {
            authorities.insert("http_network".to_string());
        }
        NodeConfig::File { operation, .. } => {
            authorities.insert("filesystem".to_string());
            match operation {
                FileOperationKind::Read => {
                    authorities.insert("filesystem_read".to_string());
                }
                FileOperationKind::Write | FileOperationKind::Append => {
                    authorities.insert("filesystem_write".to_string());
                }
            }
        }
        NodeConfig::ImageInput { .. } => {
            authorities.insert("filesystem".to_string());
            authorities.insert("filesystem_read".to_string());
        }
        NodeConfig::Agent(_) => {
            authorities.insert("agent_model".to_string());
        }
        NodeConfig::Operation(plan) => {
            authorities.insert("typed_operation".to_string());
            for cap in &plan.capabilities {
                let label = match cap {
                    CapabilityClass::ProcessRead => "local_shell",
                    CapabilityClass::CredentialRead => "credentials",
                    CapabilityClass::FileRead => "filesystem_read",
                };
                authorities.insert(label.to_string());
                if matches!(cap, CapabilityClass::FileRead) {
                    authorities.insert("filesystem".to_string());
                }
            }
            if crate::operation::runtime::is_mutating_plan(plan) {
                authorities.insert("local_mutation".to_string());
                authorities.insert("filesystem_write".to_string());
            }
        }
        NodeConfig::OperationPack(pack_config) => {
            authorities.insert("typed_operation".to_string());
            authorities.insert("operation_pack".to_string());
            if pack_config.side_effect == crate::operation::model::SideEffectClass::Mutation {
                authorities.insert("process/mutate".to_string());
                authorities.insert("local_mutation".to_string());
                authorities.insert("filesystem_write".to_string());
            } else {
                authorities.insert("process/execute".to_string());
            }
        }
        NodeConfig::Subworkflow(_) => {
            authorities.insert("subworkflow_invoke".to_string());
        }
        NodeConfig::Approval(_) => {
            authorities.insert("human_approval".to_string());
        }
        NodeConfig::Condition(_) | NodeConfig::Merge(_) => {}
    }

    if workflow.node_credentials(node_id).is_some_and(|refs| !refs.is_empty()) {
        authorities.insert("credentials".to_string());
    }

    authorities.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::workflow::WorkflowTimestamp;

    #[test]
    fn empty_workflow_plan_is_valid_and_deterministic() {
        let workflow = Workflow::new("empty", WorkflowTimestamp::epoch());
        let plan = explain_workflow_plan(&workflow);
        assert_eq!(plan.schema, PLAN_REPORT_SCHEMA);
        assert_eq!(plan.node_count, 0);
        assert_eq!(plan.edge_count, 0);
        assert!(!plan.has_cycle);
        assert!(plan.waves.is_empty());
        assert!(plan.critical_path_nodes.is_empty());
        assert_eq!(plan.estimated_max_timeout_ms, 0);
    }
}
