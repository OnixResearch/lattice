use std::collections::BTreeMap;
use std::collections::HashMap;

use super::NodeStatus;
use super::StepResult;
use super::hashing::fold_runtime_node_input_hash;
use super::hashing::input_values_hash;
use super::hashing::node_execution_cache_key_with_credentials;
use super::hashing::node_execution_cache_key_with_expression_values;
use super::mapping::expression_context_from_admitted_values;
use super::mapping::expression_values_for_consumer;
use super::mapping::value_to_json;
use crate::control_flow;
use crate::engine::runner;
use crate::engine::value::ContentHash;
use crate::engine::workflow::Node;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;

/// Gather input values for a node from upstream edge outputs.
pub(in crate::engine) fn gather_inputs(
    workflow: &Workflow,
    node_id: crate::engine::workflow::NodeId,
    port_values: &HashMap<PortId, crate::engine::value::Value>,
) -> HashMap<PortId, crate::engine::value::Value> {
    let Some(node) = workflow.graph.node(node_id) else {
        return HashMap::new();
    };
    let mut inputs = HashMap::with_capacity(node.input_ports.len());

    for input_port in &node.input_ports {
        // Find the edge targeting this input port.
        for edge in workflow.graph.edges() {
            if edge.target == input_port.id
                && let Some(value) = port_values.get(&edge.source)
            {
                inputs.insert(input_port.id, value.clone());
            }
        }
    }

    inputs
}

pub(super) enum BranchAdmission {
    Execute {
        waived_merge_predecessors: std::collections::BTreeSet<crate::engine::workflow::NodeId>,
        waive_behavior: control_flow::MergeSkipBehavior,
    },
    SkipBranchDeactivated,
    SkipBlocked,
}

pub(super) fn checkpoint_has_waived_merge_edges(
    workflow: &Workflow,
    checkpoint_nodes: &std::collections::HashSet<crate::engine::workflow::NodeId>,
    runner_plan: &runner::RunnerWorkflow,
    runner_states: &BTreeMap<u64, runner::RunnerStepState>,
) -> bool {
    checkpoint_nodes.iter().any(|&node_id| {
        let Some(NodeConfig::Merge(config)) = workflow.node_config(node_id) else {
            return false;
        };
        if config.policy.skip_behavior() == control_flow::MergeSkipBehavior::RequireAllBranches
            || runner_states.get(&node_id.0) != Some(&runner::RunnerStepState::Completed)
        {
            return false;
        }
        let edge_waived = runner_plan
            .edges
            .iter()
            .filter(|edge| edge.target_node == node_id.0)
            .any(|edge| runner_states.get(&edge.source_node) != Some(&runner::RunnerStepState::Completed));
        let expr_waived = runner_plan
            .expression_dependencies
            .iter()
            .filter(|dependency| dependency.consumer_node == node_id.0)
            .any(|dependency| {
                runner_states.get(&dependency.producer_node) != Some(&runner::RunnerStepState::Completed)
            });
        let control_waived = runner_plan
            .control_dependencies
            .iter()
            .filter(|&&(_, target_node)| target_node == node_id.0)
            .any(|&(source_node, _)| runner_states.get(&source_node) != Some(&runner::RunnerStepState::Completed));
        edge_waived || expr_waived || control_waived
    })
}

pub(super) fn restore_branch_skipped_nodes(
    topo: &[crate::engine::workflow::NodeId],
    checkpoint_nodes: &std::collections::HashSet<crate::engine::workflow::NodeId>,
    runner_plan: &runner::RunnerWorkflow,
    runner_states: &BTreeMap<u64, runner::RunnerStepState>,
    branch_skipped_nodes: &mut std::collections::HashSet<crate::engine::workflow::NodeId>,
) {
    for &node_id in topo {
        if !checkpoint_nodes.contains(&node_id)
            || runner_states.get(&node_id.0) != Some(&runner::RunnerStepState::Cancelled)
        {
            continue;
        }
        let predecessor_is_ok = |source_node: u64| -> bool {
            runner_states.get(&source_node) == Some(&runner::RunnerStepState::Completed)
                || branch_skipped_nodes.contains(&crate::engine::workflow::NodeId(source_node))
        };
        let edges_ok = runner_plan
            .edges
            .iter()
            .filter(|edge| edge.target_node == node_id.0)
            .all(|edge| predecessor_is_ok(edge.source_node));
        let exprs_ok = runner_plan
            .expression_dependencies
            .iter()
            .filter(|dependency| dependency.consumer_node == node_id.0)
            .all(|dependency| predecessor_is_ok(dependency.producer_node));
        let controls_ok = runner_plan
            .control_dependencies
            .iter()
            .filter(|&&(_, target_node)| target_node == node_id.0)
            .all(|&(source_node, _)| predecessor_is_ok(source_node));
        if edges_ok && exprs_ok && controls_ok {
            branch_skipped_nodes.insert(node_id);
        }
    }
}

pub(super) struct BranchAdmissionContext<'a> {
    pub(super) workflow: &'a Workflow,
    pub(super) runner_plan: &'a runner::RunnerWorkflow,
    pub(super) runner_states: &'a BTreeMap<u64, runner::RunnerStepState>,
    pub(super) port_values: &'a HashMap<PortId, crate::engine::value::Value>,
    pub(super) branch_skipped_nodes: &'a std::collections::HashSet<crate::engine::workflow::NodeId>,
    pub(super) has_waived_merge_edges: bool,
}

pub(super) fn evaluate_branch_admission(
    ctx: &BranchAdmissionContext<'_>,
    node_id: crate::engine::workflow::NodeId,
    decision: runner::DurableRunnerDecision,
) -> BranchAdmission {
    if matches!(
        ctx.runner_states.get(&node_id.0),
        Some(runner::RunnerStepState::Completed | runner::RunnerStepState::Failed | runner::RunnerStepState::Cancelled)
    ) {
        return BranchAdmission::SkipBlocked;
    }

    if let Some(NodeConfig::Merge(config)) = ctx.workflow.node_config(node_id) {
        return evaluate_merge_branch_admission(ctx, node_id, config.policy);
    }

    if is_non_merge_branch_deactivated(
        ctx.workflow,
        ctx.runner_plan,
        node_id,
        ctx.port_values,
        ctx.branch_skipped_nodes,
    ) {
        return BranchAdmission::SkipBranchDeactivated;
    }
    if decision == runner::DurableRunnerDecision::Execute {
        return BranchAdmission::Execute {
            waived_merge_predecessors: std::collections::BTreeSet::new(),
            waive_behavior: control_flow::MergeSkipBehavior::RequireAllBranches,
        };
    }
    if (!ctx.branch_skipped_nodes.is_empty() || ctx.has_waived_merge_edges)
        && all_direct_predecessors_completed(ctx.runner_plan, ctx.runner_states, node_id)
    {
        return BranchAdmission::Execute {
            waived_merge_predecessors: std::collections::BTreeSet::new(),
            waive_behavior: control_flow::MergeSkipBehavior::RequireAllBranches,
        };
    }
    BranchAdmission::SkipBlocked
}

fn evaluate_merge_branch_admission(
    ctx: &BranchAdmissionContext<'_>,
    node_id: crate::engine::workflow::NodeId,
    policy: control_flow::MergePolicy,
) -> BranchAdmission {
    let mut predecessor_states = Vec::new();
    let mut waived_merge_predecessors = std::collections::BTreeSet::new();
    let mut classify = |source_node: crate::engine::workflow::NodeId, source_port: Option<PortId>| {
        if ctx.branch_skipped_nodes.contains(&source_node) {
            predecessor_states.push(control_flow::MergePredecessorState::BranchSkipped);
            waived_merge_predecessors.insert(source_node);
        } else if let Some(source_port) = source_port
            && matches!(ctx.workflow.node_config(source_node), Some(NodeConfig::Condition(_)))
            && ctx.runner_states.get(&source_node.0) == Some(&runner::RunnerStepState::Completed)
            && !ctx.port_values.contains_key(&source_port)
        {
            predecessor_states.push(control_flow::MergePredecessorState::BranchSkipped);
        } else {
            let state = match ctx.runner_states.get(&source_node.0).copied() {
                Some(runner::RunnerStepState::Completed) => control_flow::MergePredecessorState::Completed,
                Some(runner::RunnerStepState::Failed | runner::RunnerStepState::Cancelled) => {
                    if policy.skip_behavior() == control_flow::MergeSkipBehavior::AllowSettledBranches {
                        waived_merge_predecessors.insert(source_node);
                    }
                    control_flow::MergePredecessorState::Failed
                }
                Some(
                    runner::RunnerStepState::Pending
                    | runner::RunnerStepState::Ready
                    | runner::RunnerStepState::Running,
                )
                | None => control_flow::MergePredecessorState::Incomplete,
            };
            predecessor_states.push(state);
        }
    };
    for edge in &ctx.runner_plan.edges {
        if edge.target_node == node_id.0 {
            classify(crate::engine::workflow::NodeId(edge.source_node), Some(PortId(edge.source_port)));
        }
    }
    for dependency in &ctx.runner_plan.expression_dependencies {
        if dependency.consumer_node == node_id.0 {
            classify(
                crate::engine::workflow::NodeId(dependency.producer_node),
                Some(PortId(dependency.producer_output_port.0)),
            );
        }
    }
    for &(source_node, target_node) in &ctx.runner_plan.control_dependencies {
        if target_node == node_id.0 {
            classify(crate::engine::workflow::NodeId(source_node), None);
        }
    }
    match control_flow::evaluate_merge_predecessors(policy, &predecessor_states) {
        control_flow::MergePredecessorAdmission::Ready => BranchAdmission::Execute {
            waived_merge_predecessors,
            waive_behavior: policy.skip_behavior(),
        },
        control_flow::MergePredecessorAdmission::BlockedBySkippedBranches => BranchAdmission::SkipBranchDeactivated,
        control_flow::MergePredecessorAdmission::BlockedByFailureOrIncomplete => BranchAdmission::SkipBlocked,
    }
}

fn is_non_merge_branch_deactivated(
    workflow: &Workflow,
    runner_plan: &runner::RunnerWorkflow,
    node_id: crate::engine::workflow::NodeId,
    port_values: &HashMap<PortId, crate::engine::value::Value>,
    branch_skipped_nodes: &std::collections::HashSet<crate::engine::workflow::NodeId>,
) -> bool {
    let inactive_data_edge = runner_plan.edges.iter().any(|edge| {
        if edge.target_node != node_id.0 {
            return false;
        }
        let source_node = crate::engine::workflow::NodeId(edge.source_node);
        let source_port = PortId(edge.source_port);
        branch_skipped_nodes.contains(&source_node)
            || (matches!(workflow.node_config(source_node), Some(NodeConfig::Condition(_)))
                && !port_values.contains_key(&source_port))
    });
    if inactive_data_edge {
        return true;
    }
    let inactive_control_dep = runner_plan.control_dependencies.iter().any(|&(source_node, target_node)| {
        target_node == node_id.0 && branch_skipped_nodes.contains(&crate::engine::workflow::NodeId(source_node))
    });
    if inactive_control_dep {
        return true;
    }
    runner_plan.expression_dependencies.iter().any(|dependency| {
        if dependency.consumer_node != node_id.0 {
            return false;
        }
        let producer_node = crate::engine::workflow::NodeId(dependency.producer_node);
        let producer_port = PortId(dependency.producer_output_port.0);
        branch_skipped_nodes.contains(&producer_node)
            || (matches!(workflow.node_config(producer_node), Some(NodeConfig::Condition(_)))
                && !port_values.contains_key(&producer_port))
    })
}

fn all_direct_predecessors_completed(
    runner_plan: &runner::RunnerWorkflow,
    runner_states: &BTreeMap<u64, runner::RunnerStepState>,
    node_id: crate::engine::workflow::NodeId,
) -> bool {
    let edges_completed = runner_plan
        .edges
        .iter()
        .filter(|edge| edge.target_node == node_id.0)
        .all(|edge| runner_states.get(&edge.source_node) == Some(&runner::RunnerStepState::Completed));
    let expressions_completed = runner_plan
        .expression_dependencies
        .iter()
        .filter(|dependency| dependency.consumer_node == node_id.0)
        .all(|dependency| runner_states.get(&dependency.producer_node) == Some(&runner::RunnerStepState::Completed));
    let controls_completed = runner_plan
        .control_dependencies
        .iter()
        .filter(|&&(_, target_node)| target_node == node_id.0)
        .all(|&(source_node, _)| runner_states.get(&source_node) == Some(&runner::RunnerStepState::Completed));
    edges_completed && expressions_completed && controls_completed
}

pub(super) fn approval_gate_outputs_valid(node: &Node, outputs: &HashMap<PortId, crate::engine::value::Value>) -> bool {
    if outputs.len() != node.output_ports.len() {
        return false;
    }
    node.output_ports.iter().all(|port| {
        outputs.get(&port.id).is_some_and(|value| {
            port.type_tag == crate::engine::value::TypeTag::Any.as_str() || port.type_tag == value.type_tag().as_str()
        })
    })
}

pub(in crate::engine) fn runner_step_state(status: &NodeStatus) -> runner::RunnerStepState {
    match status {
        NodeStatus::Completed { .. } => runner::RunnerStepState::Completed,
        NodeStatus::Failed { .. } => runner::RunnerStepState::Failed,
        NodeStatus::Skipped => runner::RunnerStepState::Cancelled,
        NodeStatus::Pending => runner::RunnerStepState::Pending,
        NodeStatus::Running => runner::RunnerStepState::Running,
    }
}

/// Admit the workflow through the shared graph core and return its stable order.
// r[impl n8nclone.workflow_execution.runner_core.compatibility]
// r[impl n8nclone.workflow_execution.trait_boundaries.compatibility]
// r[impl n8nclone.workflow_execution.seaglass_graph_core]
pub(crate) fn admitted_runner_execution(
    workflow: &Workflow,
) -> Option<(runner::RunnerWorkflow, Vec<crate::engine::workflow::NodeId>)> {
    let plan = runner::build_runner_plan(workflow).plan?;
    match runner::admit_runner_plan(&plan) {
        runner::RunnerAdmission::Accepted { topo_order } => {
            Some((plan, topo_order.into_iter().map(crate::engine::workflow::NodeId).collect()))
        }
        runner::RunnerAdmission::Rejected { .. } => None,
    }
}

/// Failure modes when verifying that a restored checkpoint matches the current workflow's
/// effective node configurations, credentials, topology, and upstream input hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckpointInputVerificationError {
    WorkflowNotAdmitted,
    InvalidPredecessorClosure {
        node_id: crate::engine::workflow::NodeId,
        detail: String,
    },
    MissingExpressionInputs {
        node_id: crate::engine::workflow::NodeId,
        message: String,
    },
    InputHashMismatch {
        node_id: crate::engine::workflow::NodeId,
        expected: ContentHash,
        persisted: ContentHash,
    },
    CaVerificationFailed {
        node_id: crate::engine::workflow::NodeId,
        detail: String,
    },
}

/// Runtime context needed to reproduce effective node `input_hash` values during checkpoint
/// verification (child subworkflow revisions under `--env` and resolved `--root` / authority
/// root paths).
pub(crate) struct CheckpointVerificationContext<'a> {
    pub env_overrides: &'a [(String, String)],
    pub root_bindings: &'a BTreeMap<String, std::path::PathBuf>,
    pub workflow_repository: Option<&'a dyn crate::store::WorkflowRepository>,
}

fn direct_predecessors(
    runner_plan: &runner::RunnerWorkflow,
    node_id: crate::engine::workflow::NodeId,
) -> std::collections::BTreeSet<crate::engine::workflow::NodeId> {
    let mut predecessors = std::collections::BTreeSet::new();
    for edge in &runner_plan.edges {
        if edge.target_node == node_id.0 {
            predecessors.insert(crate::engine::workflow::NodeId(edge.source_node));
        }
    }
    for &(source, target) in &runner_plan.control_dependencies {
        if target == node_id.0 {
            predecessors.insert(crate::engine::workflow::NodeId(source));
        }
    }
    for dependency in &runner_plan.expression_dependencies {
        if dependency.consumer_node == node_id.0 {
            predecessors.insert(crate::engine::workflow::NodeId(dependency.producer_node));
        }
    }
    predecessors
}

fn verify_checkpoint_predecessor_closure(
    workflow: &Workflow,
    runner_plan: &runner::RunnerWorkflow,
    checkpoint_by_node: &HashMap<crate::engine::workflow::NodeId, &StepResult>,
    node_id: crate::engine::workflow::NodeId,
    step: &StepResult,
) -> Result<(), CheckpointInputVerificationError> {
    let predecessors = direct_predecessors(runner_plan, node_id);
    match &step.status {
        NodeStatus::Completed { .. } => {
            let allows_skipped_branches = matches!(
                workflow.node_config(node_id),
                Some(NodeConfig::Merge(config))
                    if config.policy.skip_behavior() == control_flow::MergeSkipBehavior::AllowSkippedBranches
            );
            if allows_skipped_branches {
                let mut completed_count = 0usize;
                let mut skipped_count = 0usize;
                for pred_id in predecessors {
                    match checkpoint_by_node.get(&pred_id).map(|pred| &pred.status) {
                        Some(NodeStatus::Completed { .. }) => {
                            completed_count = completed_count.saturating_add(1);
                        }
                        Some(NodeStatus::Skipped) => {
                            skipped_count = skipped_count.saturating_add(1);
                        }
                        _ => {
                            return Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                                node_id,
                                detail: format!(
                                    "upstream predecessor node {} is neither completed nor branch-skipped in checkpoint",
                                    pred_id.0
                                ),
                            });
                        }
                    }
                }
                if skipped_count > 0 && completed_count == 0 {
                    return Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                        node_id,
                        detail: "merge node has no completed upstream predecessor in checkpoint".to_string(),
                    });
                }
            } else {
                for pred_id in predecessors {
                    if !matches!(
                        checkpoint_by_node.get(&pred_id).map(|pred| &pred.status),
                        Some(NodeStatus::Completed { .. })
                    ) {
                        return Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                            node_id,
                            detail: format!("upstream predecessor node {} is not completed in checkpoint", pred_id.0),
                        });
                    }
                }
            }
            Ok(())
        }
        NodeStatus::Skipped => {
            for pred_id in predecessors {
                if !matches!(
                    checkpoint_by_node.get(&pred_id).map(|pred| &pred.status),
                    Some(NodeStatus::Completed { .. } | NodeStatus::Skipped)
                ) {
                    return Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                        node_id,
                        detail: format!(
                            "upstream predecessor node {} is neither completed nor branch-skipped in checkpoint",
                            pred_id.0
                        ),
                    });
                }
            }
            Ok(())
        }
        NodeStatus::Failed { .. } | NodeStatus::Pending | NodeStatus::Running => {
            Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                node_id,
                detail: "checkpoint contains non-restorable node status".to_string(),
            })
        }
    }
}

/// Recompute the canonical executor `input_hash` for every restored node in `checkpoint` in
/// topological order against `workflow` (after any `--env` overrides have been applied).
///
/// Fails closed if any restored node violates predecessor closure or its persisted `input_hash`
/// differs from the current workflow's recomputed hash, preventing stale cached outputs from being
/// silently replayed across `--env`, `--root`, child workflow, topology, or node config changes.
pub(crate) fn verify_checkpoint_input_hashes(
    workflow: &Workflow,
    checkpoint: &[StepResult],
    context: &CheckpointVerificationContext<'_>,
) -> Result<(), CheckpointInputVerificationError> {
    if checkpoint.is_empty() {
        return Ok(());
    }
    let Some((runner_plan, topo)) = admitted_runner_execution(workflow) else {
        return Err(CheckpointInputVerificationError::WorkflowNotAdmitted);
    };
    let topo_set: std::collections::HashSet<crate::engine::workflow::NodeId> = topo.iter().copied().collect();
    let mut checkpoint_by_node: HashMap<crate::engine::workflow::NodeId, &StepResult> =
        HashMap::with_capacity(checkpoint.len());
    for step in checkpoint {
        if !topo_set.contains(&step.node_id) {
            return Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                node_id: step.node_id,
                detail: "checkpointed node is absent from admitted workflow topology".to_string(),
            });
        }
        if checkpoint_by_node.insert(step.node_id, step).is_some() {
            return Err(CheckpointInputVerificationError::InvalidPredecessorClosure {
                node_id: step.node_id,
                detail: "duplicate node entry in checkpoint".to_string(),
            });
        }
    }
    let mut port_values: HashMap<PortId, crate::engine::value::Value> =
        HashMap::with_capacity(checkpoint.len().saturating_mul(2));
    let subworkflow_hash = |child_name: &str| {
        context.workflow_repository.and_then(|repo| {
            crate::engine::child::effective_subworkflow_hash(
                repo,
                child_name,
                context.env_overrides,
                context.root_bindings,
            )
        })
    };
    let root_path = |root_id: &str| context.root_bindings.get(root_id).cloned();

    for node_id in topo {
        let Some(step) = checkpoint_by_node.get(&node_id).copied() else {
            continue;
        };
        verify_checkpoint_predecessor_closure(workflow, &runner_plan, &checkpoint_by_node, node_id, step)?;

        let inputs = gather_inputs(workflow, node_id, &port_values);
        let base_input_hash = match workflow.node_config(node_id) {
            Some(config) => {
                let key = node_execution_cache_key_with_credentials(
                    node_id,
                    config,
                    workflow.node_credentials(node_id),
                    &inputs,
                );
                fold_runtime_node_input_hash(config, key, None, subworkflow_hash, root_path)
            }
            None => input_values_hash(&inputs),
        };
        if matches!(step.status, NodeStatus::Skipped) {
            if base_input_hash != step.input_hash {
                return Err(CheckpointInputVerificationError::InputHashMismatch {
                    node_id,
                    expected: base_input_hash,
                    persisted: step.input_hash,
                });
            }
            continue;
        }
        let expression_values = expression_values_for_consumer(&runner_plan, node_id, &port_values)
            .map_err(|message| CheckpointInputVerificationError::MissingExpressionInputs { node_id, message })?;
        let expression_context = expression_context_from_admitted_values(&expression_values);
        let expected = match workflow.node_config(node_id) {
            Some(config) => {
                let key = node_execution_cache_key_with_expression_values(
                    node_id,
                    config,
                    workflow.node_credentials(node_id),
                    &inputs,
                    &expression_values,
                );
                fold_runtime_node_input_hash(config, key, Some(&expression_context), subworkflow_hash, root_path)
            }
            None => base_input_hash,
        };
        if expected != step.input_hash {
            return Err(CheckpointInputVerificationError::InputHashMismatch {
                node_id,
                expected,
                persisted: step.input_hash,
            });
        }
        if let NodeStatus::Completed { outputs, .. } = &step.status {
            if let Some(crate::engine::workflow::NodeConfig::OperationPack(pack_config)) = workflow.node_config(node_id)
                && let Some(ca_store_path) = pack_config.ca_store_path.as_deref()
            {
                let ca_store = crate::operation_pack::ca_plane::LatticeCaBaoStore::open_existing(ca_store_path)
                    .map_err(|error| CheckpointInputVerificationError::CaVerificationFailed {
                        node_id,
                        detail: format!("operation pack ca_store_path failed verification during resume: {error}"),
                    })?;
                for value in outputs.values() {
                    let json_value = value_to_json(value);
                    let _ = crate::operation_pack::ca_plane::verify_json_ca_refs(&ca_store, &json_value).map_err(
                        |error| CheckpointInputVerificationError::CaVerificationFailed {
                            node_id,
                            detail: format!("operation pack checkpoint output CA verification failed: {error}"),
                        },
                    )?;
                }
            }
            for (port_id, value) in outputs {
                port_values.insert(*port_id, value.clone());
            }
        }
    }
    Ok(())
}
