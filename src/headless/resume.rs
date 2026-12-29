//! Durable step-level resume checkpoint reconstruction for headless workflow runs.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

use crate::control_flow;
use crate::engine::ContentHash;
use crate::engine::executor::NodeStatus;
use crate::engine::executor::RunId;
use crate::engine::executor::StepResult;
use crate::engine::value::Value;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;
use crate::store::RunNodeDetail;
use crate::store::RunNodeDetailStatus;
use crate::store::Store;
use crate::store::StoreError;

const LATEST_TARGET_TOKEN: &str = "latest";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeTarget {
    LatestForWorkflow,
    RunId(RunId),
}

impl ResumeTarget {
    pub fn parse(raw: &str) -> Result<Self, ResumeCheckpointError> {
        if raw == LATEST_TARGET_TOKEN {
            return Ok(Self::LatestForWorkflow);
        }
        let id = raw.parse::<u64>().map_err(|_| ResumeCheckpointError::InvalidTarget(raw.to_string()))?;
        Ok(Self::RunId(RunId(id)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeCheckpointError {
    InvalidTarget(String),
    Store(String),
    RunNotFound(RunId),
    NoPriorRunForWorkflow(String),
    WorkflowMismatch {
        run_id: RunId,
        expected: String,
        actual: String,
    },
    MissingRunDetails(RunId),
    MissingNodeInWorkflow {
        run_id: RunId,
        node_id: NodeId,
    },
    MissingInputHash {
        run_id: RunId,
        node_id: NodeId,
        node_label: String,
    },
    InvalidInputHash {
        run_id: RunId,
        node_id: NodeId,
        raw_hash: String,
    },
    MissingCachedOutputs {
        run_id: RunId,
        node_id: NodeId,
        node_label: String,
        input_hash: String,
    },
    InputsMismatch {
        run_id: RunId,
    },
    WorkflowNotAdmitted {
        run_id: RunId,
    },
    TopologyDrift {
        run_id: RunId,
        node_id: NodeId,
        node_label: String,
        detail: String,
    },
    InputHashMismatch {
        run_id: RunId,
        node_id: NodeId,
        node_label: String,
        expected: String,
        persisted: String,
    },
    CaVerificationFailed {
        run_id: RunId,
        node_id: NodeId,
        node_label: String,
        detail: String,
    },
}

impl From<StoreError> for ResumeCheckpointError {
    fn from(error: StoreError) -> Self {
        Self::Store(error.to_string())
    }
}

impl fmt::Display for ResumeCheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTarget(raw) => {
                write!(f, "invalid --resume target '{raw}': expected a numeric run id or '{LATEST_TARGET_TOKEN}'")
            }
            Self::Store(error) => write!(f, "resume store error: {error}"),
            Self::RunNotFound(run_id) => write!(f, "resume run {} not found in store", run_id.0),
            Self::NoPriorRunForWorkflow(workflow) => {
                write!(f, "no prior run found in store for workflow '{workflow}'")
            }
            Self::WorkflowMismatch {
                run_id,
                expected,
                actual,
            } => write!(f, "resume run {} belongs to workflow '{actual}', not '{expected}'", run_id.0),
            Self::MissingRunDetails(run_id) => {
                write!(f, "resume run {} has no persisted node details", run_id.0)
            }
            Self::MissingNodeInWorkflow { run_id, node_id } => write!(
                f,
                "resume run {} completed node {} which is missing from the current workflow",
                run_id.0, node_id.0
            ),
            Self::MissingInputHash {
                run_id,
                node_id,
                node_label,
            } => write!(
                f,
                "resume run {} completed node {} ('{node_label}') has no persisted input_hash",
                run_id.0, node_id.0
            ),
            Self::InvalidInputHash {
                run_id,
                node_id,
                raw_hash,
            } => {
                write!(f, "resume run {} completed node {} has malformed input_hash '{raw_hash}'", run_id.0, node_id.0)
            }
            Self::MissingCachedOutputs {
                run_id,
                node_id,
                node_label,
                input_hash,
            } => write!(
                f,
                "resume run {} completed node {} ('{node_label}') is missing cached outputs for input_hash {input_hash}",
                run_id.0, node_id.0
            ),
            Self::InputsMismatch { run_id } => {
                write!(f, "resume run {} has different template inputs than the requested run", run_id.0)
            }
            Self::WorkflowNotAdmitted { run_id } => write!(
                f,
                "cannot verify resume checkpoint from run {}: current workflow failed graph admission",
                run_id.0
            ),
            Self::TopologyDrift {
                run_id,
                node_id,
                node_label,
                detail,
            } => write!(
                f,
                "stale resume checkpoint from run {}: node {} ('{node_label}') violates graph predecessor closure ({detail}); workflow topology differs from prior run",
                run_id.0, node_id.0
            ),
            Self::InputHashMismatch {
                run_id,
                node_id,
                node_label,
                expected,
                persisted,
            } => write!(
                f,
                "stale resume checkpoint from run {}: node {} ('{node_label}') input hash changed (expected {expected}, persisted {persisted}); --env or node configuration differs from prior run",
                run_id.0, node_id.0
            ),
            Self::CaVerificationFailed {
                run_id,
                node_id,
                node_label,
                detail,
            } => write!(
                f,
                "stale resume checkpoint from run {}: node {} ('{node_label}') failed CA verification ({detail})",
                run_id.0, node_id.0
            ),
        }
    }
}

impl std::error::Error for ResumeCheckpointError {}

/// Reconstruct completed-node checkpoint steps from a prior run in `store`.
///
/// Only nodes that reached `RunNodeDetailStatus::Completed` in the resolved prior run are
/// restored (marked `cached: true`), so failed, skipped, or unrun downstream nodes execute fresh
/// from the frontier.
pub fn load_resume_checkpoint(
    store: &Store,
    workflow: &Workflow,
    target: ResumeTarget,
) -> Result<(RunId, Vec<StepResult>), ResumeCheckpointError> {
    load_resume_checkpoint_for_inputs(store, workflow, target, None)
}

/// Runtime override context needed to verify restored node hashes against effective
/// subworkflow revisions (`--env`) and resolved capability roots (`--root` / authority profile).
#[derive(Debug)]
pub struct ResumeVerificationContext<'a> {
    pub env_overrides: &'a [(String, String)],
    pub root_bindings: &'a BTreeMap<String, PathBuf>,
}

/// Reconstruct completed-node (and branch-deactivated skipped-node) checkpoint steps from a prior
/// run in `store`, enforcing that the prior run's recorded template input identity matches
/// `expected_inputs` (both absent for an inputless run, or identical bound/workflow/values
/// identities for a parameterized run).
pub fn load_resume_checkpoint_for_inputs(
    store: &Store,
    workflow: &Workflow,
    target: ResumeTarget,
    expected_inputs: Option<&crate::workflow_template::inputs::InputIdentity>,
) -> Result<(RunId, Vec<StepResult>), ResumeCheckpointError> {
    let empty_roots = BTreeMap::new();
    let context = ResumeVerificationContext {
        env_overrides: &[],
        root_bindings: &empty_roots,
    };
    load_resume_checkpoint_for_inputs_with_context(store, workflow, target, expected_inputs, &context)
}

/// Reconstruct checkpoint steps from a prior run in `store` and verify them against `workflow`
/// under active `--env` and `--root` / authority-root bindings.
pub fn load_resume_checkpoint_for_inputs_with_context(
    store: &Store,
    workflow: &Workflow,
    target: ResumeTarget,
    expected_inputs: Option<&crate::workflow_template::inputs::InputIdentity>,
    context: &ResumeVerificationContext<'_>,
) -> Result<(RunId, Vec<StepResult>), ResumeCheckpointError> {
    let prior_run_id = resolve_prior_run_id(store, &workflow.meta.name, target)?;
    let prior_inputs = store.load_run_inputs(prior_run_id)?;
    match (expected_inputs, prior_inputs) {
        (Some(expected), Some(prior))
            if prior.inputs.bound == expected.bound
                && prior.inputs.workflow == expected.workflow
                && prior.inputs.values == expected.values => {}
        (None, None) => {}
        (Some(_), Some(_) | None) | (None, Some(_)) => {
            return Err(ResumeCheckpointError::InputsMismatch { run_id: prior_run_id });
        }
    }
    let details = store
        .load_run_details(prior_run_id)?
        .ok_or(ResumeCheckpointError::MissingRunDetails(prior_run_id))?;

    let mut checkpoint = Vec::with_capacity(details.nodes.len());
    let mut completed_nodes = HashSet::with_capacity(details.nodes.len());
    let mut completed_port_values: HashMap<PortId, Value> = HashMap::new();
    let mut skipped_details: HashMap<NodeId, &RunNodeDetail> = HashMap::new();
    for detail in &details.nodes {
        match detail.status {
            RunNodeDetailStatus::Completed => {
                if workflow.graph.node(detail.node_id).is_none() {
                    return Err(ResumeCheckpointError::MissingNodeInWorkflow {
                        run_id: prior_run_id,
                        node_id: detail.node_id,
                    });
                }
                let raw_hash = detail.input_hash.as_deref().ok_or_else(|| ResumeCheckpointError::MissingInputHash {
                    run_id: prior_run_id,
                    node_id: detail.node_id,
                    node_label: detail.node_label.clone(),
                })?;
                let input_hash =
                    ContentHash::from_hex(raw_hash).map_err(|_| ResumeCheckpointError::InvalidInputHash {
                        run_id: prior_run_id,
                        node_id: detail.node_id,
                        raw_hash: raw_hash.to_string(),
                    })?;
                let outputs =
                    store.get_cache(&input_hash)?.ok_or_else(|| ResumeCheckpointError::MissingCachedOutputs {
                        run_id: prior_run_id,
                        node_id: detail.node_id,
                        node_label: detail.node_label.clone(),
                        input_hash: raw_hash.to_string(),
                    })?;
                for (port_id, value) in &outputs {
                    completed_port_values.insert(*port_id, value.clone());
                }
                completed_nodes.insert(detail.node_id);
                checkpoint.push(StepResult {
                    node_id: detail.node_id,
                    status: NodeStatus::Completed { outputs, cached: true },
                    input_hash,
                });
            }
            RunNodeDetailStatus::Skipped => {
                skipped_details.insert(detail.node_id, detail);
            }
            RunNodeDetailStatus::Pending | RunNodeDetailStatus::Running | RunNodeDetailStatus::Failed => {}
        }
    }

    if !skipped_details.is_empty() && !completed_nodes.is_empty() {
        let Some((runner_plan, topo)) = crate::engine::executor::admitted_runner_execution(workflow) else {
            return Err(ResumeCheckpointError::WorkflowNotAdmitted { run_id: prior_run_id });
        };
        let mut branch_skipped: HashSet<NodeId> = HashSet::new();
        for node_id in topo {
            let Some(detail) = skipped_details.get(&node_id).copied() else {
                continue;
            };
            if !is_branch_deactivated_skip(
                workflow,
                &runner_plan,
                node_id,
                &completed_nodes,
                &completed_port_values,
                &branch_skipped,
            ) {
                continue;
            }
            let raw_hash = detail.input_hash.as_deref().ok_or_else(|| ResumeCheckpointError::MissingInputHash {
                run_id: prior_run_id,
                node_id: detail.node_id,
                node_label: detail.node_label.clone(),
            })?;
            let input_hash = ContentHash::from_hex(raw_hash).map_err(|_| ResumeCheckpointError::InvalidInputHash {
                run_id: prior_run_id,
                node_id: detail.node_id,
                raw_hash: raw_hash.to_string(),
            })?;
            branch_skipped.insert(node_id);
            checkpoint.push(StepResult {
                node_id,
                status: NodeStatus::Skipped,
                input_hash,
            });
        }
    }

    if !checkpoint.is_empty() {
        let verification_context = crate::engine::executor::CheckpointVerificationContext {
            env_overrides: context.env_overrides,
            root_bindings: context.root_bindings,
            workflow_repository: Some(store),
        };
        crate::engine::executor::verify_checkpoint_input_hashes(workflow, &checkpoint, &verification_context).map_err(
            |error| match error {
                crate::engine::executor::CheckpointInputVerificationError::WorkflowNotAdmitted => {
                    ResumeCheckpointError::WorkflowNotAdmitted { run_id: prior_run_id }
                }
                crate::engine::executor::CheckpointInputVerificationError::InvalidPredecessorClosure {
                    node_id,
                    detail,
                } => {
                    let node_label = workflow.graph.node(node_id).map(|node| node.label.clone()).unwrap_or_default();
                    ResumeCheckpointError::TopologyDrift {
                        run_id: prior_run_id,
                        node_id,
                        node_label,
                        detail,
                    }
                }
                crate::engine::executor::CheckpointInputVerificationError::MissingExpressionInputs {
                    node_id,
                    message,
                } => {
                    let node_label = workflow.graph.node(node_id).map(|node| node.label.clone()).unwrap_or_default();
                    ResumeCheckpointError::InputHashMismatch {
                        run_id: prior_run_id,
                        node_id,
                        node_label,
                        expected: message,
                        persisted: "unavailable".to_string(),
                    }
                }
                crate::engine::executor::CheckpointInputVerificationError::InputHashMismatch {
                    node_id,
                    expected,
                    persisted,
                } => {
                    let node_label = workflow.graph.node(node_id).map(|node| node.label.clone()).unwrap_or_default();
                    ResumeCheckpointError::InputHashMismatch {
                        run_id: prior_run_id,
                        node_id,
                        node_label,
                        expected: expected.to_hex(),
                        persisted: persisted.to_hex(),
                    }
                }
                crate::engine::executor::CheckpointInputVerificationError::CaVerificationFailed { node_id, detail } => {
                    let node_label = workflow.graph.node(node_id).map(|node| node.label.clone()).unwrap_or_default();
                    ResumeCheckpointError::CaVerificationFailed {
                        run_id: prior_run_id,
                        node_id,
                        node_label,
                        detail,
                    }
                }
            },
        )?;
    }
    Ok((prior_run_id, checkpoint))
}

fn is_branch_deactivated_skip(
    workflow: &Workflow,
    runner_plan: &crate::engine::runner::RunnerWorkflow,
    node_id: NodeId,
    completed_nodes: &HashSet<NodeId>,
    completed_port_values: &HashMap<PortId, Value>,
    branch_skipped: &HashSet<NodeId>,
) -> bool {
    let predecessor_resolved = |pred: NodeId| completed_nodes.contains(&pred) || branch_skipped.contains(&pred);
    let mut has_predecessor = false;
    for edge in &runner_plan.edges {
        if edge.target_node == node_id.0 {
            has_predecessor = true;
            if !predecessor_resolved(NodeId(edge.source_node)) {
                return false;
            }
        }
    }
    for &(source, target) in &runner_plan.control_dependencies {
        if target == node_id.0 {
            has_predecessor = true;
            if !predecessor_resolved(NodeId(source)) {
                return false;
            }
        }
    }
    for dependency in &runner_plan.expression_dependencies {
        if dependency.consumer_node == node_id.0 {
            has_predecessor = true;
            if !predecessor_resolved(NodeId(dependency.producer_node)) {
                return false;
            }
        }
    }
    if !has_predecessor {
        return false;
    }

    let is_inactive_source = |source_node: NodeId, source_port: PortId| -> bool {
        branch_skipped.contains(&source_node)
            || (matches!(workflow.node_config(source_node), Some(NodeConfig::Condition(_)))
                && completed_nodes.contains(&source_node)
                && !completed_port_values.contains_key(&source_port))
    };

    if let Some(NodeConfig::Merge(config)) = workflow.node_config(node_id) {
        let mut predecessor_states = Vec::new();
        for edge in &runner_plan.edges {
            if edge.target_node == node_id.0 {
                let state = if is_inactive_source(NodeId(edge.source_node), PortId(edge.source_port)) {
                    control_flow::MergePredecessorState::BranchSkipped
                } else {
                    control_flow::MergePredecessorState::Completed
                };
                predecessor_states.push(state);
            }
        }
        for dependency in &runner_plan.expression_dependencies {
            if dependency.consumer_node == node_id.0 {
                let state = if is_inactive_source(
                    NodeId(dependency.producer_node),
                    PortId(dependency.producer_output_port.0),
                ) {
                    control_flow::MergePredecessorState::BranchSkipped
                } else {
                    control_flow::MergePredecessorState::Completed
                };
                predecessor_states.push(state);
            }
        }
        return control_flow::evaluate_merge_predecessors(config.policy, &predecessor_states)
            == control_flow::MergePredecessorAdmission::BlockedBySkippedBranches;
    }

    let inactive_data_edge = runner_plan.edges.iter().any(|edge| {
        edge.target_node == node_id.0 && is_inactive_source(NodeId(edge.source_node), PortId(edge.source_port))
    });
    if inactive_data_edge {
        return true;
    }
    runner_plan.expression_dependencies.iter().any(|dependency| {
        dependency.consumer_node == node_id.0
            && is_inactive_source(NodeId(dependency.producer_node), PortId(dependency.producer_output_port.0))
    })
}

fn resolve_prior_run_id(
    store: &Store,
    workflow_name: &str,
    target: ResumeTarget,
) -> Result<RunId, ResumeCheckpointError> {
    match target {
        ResumeTarget::RunId(run_id) => {
            let record = store.load_run(run_id)?.ok_or(ResumeCheckpointError::RunNotFound(run_id))?;
            if record.workflow_name != workflow_name {
                return Err(ResumeCheckpointError::WorkflowMismatch {
                    run_id,
                    expected: workflow_name.to_string(),
                    actual: record.workflow_name,
                });
            }
            Ok(run_id)
        }
        ResumeTarget::LatestForWorkflow => {
            let runs = store.list_runs(usize::MAX)?;
            let matched = runs
                .into_iter()
                .find(|record| record.workflow_name == workflow_name)
                .ok_or_else(|| ResumeCheckpointError::NoPriorRunForWorkflow(workflow_name.to_string()))?;
            Ok(matched.run_id)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_resume_target_handles_latest_numeric_and_invalid() {
        assert_eq!(ResumeTarget::parse("latest"), Ok(ResumeTarget::LatestForWorkflow));
        assert_eq!(ResumeTarget::parse("42"), Ok(ResumeTarget::RunId(RunId(42))));
        assert!(matches!(ResumeTarget::parse(""), Err(ResumeCheckpointError::InvalidTarget(_))));
        assert!(matches!(ResumeTarget::parse("abc"), Err(ResumeCheckpointError::InvalidTarget(_))));
        assert!(matches!(ResumeTarget::parse("-1"), Err(ResumeCheckpointError::InvalidTarget(_))));
    }
}
