//! Bounded parallel ready-frontier execution for branch-aware, settled-merge,
//! approval-gated, and checkpoint-resumed workflow runs.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;

use futures::StreamExt;
use tracing::debug;
use tracing::error;
use tracing::info;

use super::ApprovalRunOutcome;
use super::ApprovalSuspensionPoint;
use super::BranchAdmission;
use super::BranchAdmissionContext;
use super::EffectExecution;
use super::ExecutionControl;
use super::Executor;
use super::NodeExecution;
use super::NodeProgress;
use super::NodeStatus;
use super::RunId;
use super::StepResult;
use super::approval_gate_outputs_valid;
use super::checkpoint_has_waived_merge_edges;
use super::choregraph_execution_error;
use super::completed_step_result;
use super::effect_operation;
use super::emit_finished_progress;
use super::evaluate_branch_admission;
use super::expression_context_from_admitted_values;
use super::expression_values_for_consumer;
use super::failed_product_step;
use super::gather_inputs;
use super::input_values_hash;
use super::node_execution_cache_key_with_credentials;
use super::node_execution_cache_key_with_expression_values;
use super::progress;
use super::restore_branch_skipped_nodes;
use super::runner_step_state;
use crate::control_flow;
use crate::engine::frontier;
use crate::engine::runner;
use crate::engine::value::ContentHash;
use crate::engine::value::Value;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;

type SharedSession = std::sync::Arc<parking_lot::Mutex<crate::engine::effect::execution::Session>>;

const FRONTIER_STALLED_FALLBACK: &str = "ready-frontier dispatch cannot make progress";

pub(super) struct BranchFrontierRequest<'a> {
    pub(super) executor: &'a Executor,
    pub(super) workflow: &'a Workflow,
    pub(super) cache: &'a HashMap<ContentHash, HashMap<PortId, Value>>,
    pub(super) bound_inputs: &'a HashMap<PortId, Value>,
    pub(super) run_id: RunId,
    pub(super) runner_plan: &'a runner::RunnerWorkflow,
    pub(super) topo: &'a [NodeId],
    pub(super) product_session: Option<SharedSession>,
    pub(super) control: ExecutionControl<'a>,
}

pub(super) struct BranchFrontierOutcome {
    pub(super) outcome: ApprovalRunOutcome,
    pub(super) observed_completion_order: Vec<NodeId>,
}

struct ReadyNode {
    node_id: NodeId,
    waived_merge_predecessors: BTreeSet<NodeId>,
    waive_behavior: control_flow::MergeSkipBehavior,
}

struct PreparedDispatch {
    node_id: NodeId,
    inputs: HashMap<PortId, Value>,
    expression_context: crate::expressions::ExpressionContext,
    input_hash: ContentHash,
    reservation: frontier::Reservation,
}

enum DispatchOutcome {
    InFlight(PreparedDispatch),
    SettledSynchronously,
}

struct BranchState<'a> {
    executor: &'a Executor,
    workflow: &'a Workflow,
    cache: &'a HashMap<ContentHash, HashMap<PortId, Value>>,
    bound_inputs: &'a HashMap<PortId, Value>,
    runner_plan: &'a runner::RunnerWorkflow,
    topo: &'a [NodeId],
    topo_index: HashMap<u64, usize>,
    predecessors: BTreeMap<u64, Vec<u64>>,
    product_session: Option<SharedSession>,
    control: ExecutionControl<'a>,
    progress: Option<progress::Sender>,
    results_by_node: BTreeMap<u64, StepResult>,
    observed_completion_order: Vec<NodeId>,
    port_values: HashMap<PortId, Value>,
    runner_states: BTreeMap<u64, runner::RunnerStepState>,
    branch_skipped_nodes: HashSet<NodeId>,
    has_waived_merge_edges: bool,
    running: BTreeMap<u64, frontier::Reservation>,
}

impl<'a> BranchState<'a> {
    fn new(request: &BranchFrontierRequest<'a>) -> Self {
        let max_steps = request.topo.len();
        assert!(
            request.control.checkpoint.len() <= max_steps,
            "approval checkpoint cannot contain more nodes than the admitted workflow"
        );
        let topo_index = request
            .topo
            .iter()
            .enumerate()
            .map(|(index, node_id)| (node_id.0, index))
            .collect::<HashMap<_, _>>();
        let predecessors = direct_predecessors_map(request.runner_plan, request.topo);
        let mut results_by_node = BTreeMap::new();
        let mut observed_completion_order = Vec::with_capacity(max_steps);
        let mut port_values = HashMap::with_capacity(max_steps);
        let mut runner_states = BTreeMap::new();
        let mut checkpoint_nodes = HashSet::with_capacity(request.control.checkpoint.len());
        let mut branch_skipped_nodes = HashSet::with_capacity(request.topo.len());
        for step in request.control.checkpoint {
            checkpoint_nodes.insert(step.node_id);
            runner_states.insert(step.node_id.0, runner_step_state(&step.status));
            if let NodeStatus::Completed { outputs, .. } = &step.status {
                for (port_id, value) in outputs {
                    port_values.insert(*port_id, value.clone());
                }
            }
            observed_completion_order.push(step.node_id);
            results_by_node.insert(step.node_id.0, step.clone());
        }
        restore_branch_skipped_nodes(
            request.topo,
            &checkpoint_nodes,
            request.runner_plan,
            &runner_states,
            &mut branch_skipped_nodes,
        );
        let has_waived_merge_edges =
            checkpoint_has_waived_merge_edges(request.workflow, &checkpoint_nodes, request.runner_plan, &runner_states);
        Self {
            executor: request.executor,
            workflow: request.workflow,
            cache: request.cache,
            bound_inputs: request.bound_inputs,
            runner_plan: request.runner_plan,
            topo: request.topo,
            topo_index,
            predecessors,
            product_session: request.product_session.clone(),
            control: request.control,
            progress: request.executor.progress_sender(),
            results_by_node,
            observed_completion_order,
            port_values,
            runner_states,
            branch_skipped_nodes,
            has_waived_merge_edges,
            running: BTreeMap::new(),
        }
    }

    fn all_predecessors_terminal(&self, node_id: NodeId) -> bool {
        let Some(preds) = self.predecessors.get(&node_id.0) else {
            return true;
        };
        preds.iter().all(|pred_id| {
            matches!(
                self.runner_states.get(pred_id),
                Some(
                    runner::RunnerStepState::Completed
                        | runner::RunnerStepState::Failed
                        | runner::RunnerStepState::Cancelled
                )
            )
        })
    }

    fn settle_and_collect_ready(&mut self) -> (Vec<ReadyNode>, Option<ApprovalSuspensionPoint>) {
        loop {
            let mut progressed = false;
            let mut ready_nodes = Vec::with_capacity(self.topo.len());
            let mut pending_approval = None;
            for &node_id in self.topo {
                if self.results_by_node.contains_key(&node_id.0) || self.running.contains_key(&node_id.0) {
                    continue;
                }
                if !self.all_predecessors_terminal(node_id) {
                    continue;
                }
                let decision = runner::durable_runner_decision(self.runner_plan, &self.runner_states, node_id.0);
                let branch_ctx = BranchAdmissionContext {
                    workflow: self.workflow,
                    runner_plan: self.runner_plan,
                    runner_states: &self.runner_states,
                    port_values: &self.port_values,
                    branch_skipped_nodes: &self.branch_skipped_nodes,
                    has_waived_merge_edges: self.has_waived_merge_edges,
                };
                match evaluate_branch_admission(&branch_ctx, node_id, decision) {
                    BranchAdmission::SkipBranchDeactivated => {
                        debug!(node = ?node_id, ?decision, "unselected condition branch deactivated node execution");
                        self.record_skipped(node_id, true);
                        progressed = true;
                    }
                    BranchAdmission::SkipBlocked => {
                        debug!(node = ?node_id, ?decision, "shared graph lifecycle blocked node execution");
                        self.record_skipped(node_id, false);
                        progressed = true;
                    }
                    BranchAdmission::Execute {
                        waived_merge_predecessors,
                        waive_behavior,
                    } => {
                        if matches!(self.workflow.node_config(node_id), Some(NodeConfig::Approval(_)))
                            && self.control.stop_at_approval
                        {
                            if self.control.resumed_gate == Some(node_id) {
                                self.complete_resumed_approval_gate(node_id);
                                progressed = true;
                                continue;
                            }
                            if pending_approval.is_none() {
                                let inputs =
                                    gather_node_inputs(self.workflow, node_id, &self.port_values, self.bound_inputs);
                                pending_approval = Some(ApprovalSuspensionPoint { node_id, inputs });
                            }
                            continue;
                        }
                        ready_nodes.push(ReadyNode {
                            node_id,
                            waived_merge_predecessors,
                            waive_behavior,
                        });
                    }
                }
            }
            if !progressed {
                return (ready_nodes, pending_approval);
            }
        }
    }

    fn record_skipped(&mut self, node_id: NodeId, is_branch_deactivated: bool) {
        let inputs = gather_node_inputs(self.workflow, node_id, &self.port_values, self.bound_inputs);
        let base_input_hash = self.compute_base_input_hash(node_id, &inputs);
        if is_branch_deactivated {
            self.branch_skipped_nodes.insert(node_id);
        }
        let step = match self.product_session.as_ref() {
            Some(session) => match session.lock().cancel(node_id) {
                Ok(()) => StepResult {
                    node_id,
                    status: NodeStatus::Skipped,
                    input_hash: base_input_hash,
                },
                Err(error) => failed_product_step(node_id, base_input_hash, &choregraph_execution_error(error)),
            },
            None => StepResult {
                node_id,
                status: NodeStatus::Skipped,
                input_hash: base_input_hash,
            },
        };
        self.runner_states.insert(node_id.0, runner::RunnerStepState::Cancelled);
        emit_finished_progress(self.progress.as_ref(), &step, None);
        self.observed_completion_order.push(node_id);
        self.results_by_node.insert(node_id.0, step);
    }

    fn complete_resumed_approval_gate(&mut self, node_id: NodeId) {
        let inputs = gather_node_inputs(self.workflow, node_id, &self.port_values, self.bound_inputs);
        let base_input_hash = self.compute_base_input_hash(node_id, &inputs);
        let expression_values = match expression_values_for_consumer(self.runner_plan, node_id, &self.port_values) {
            Ok(values) => values,
            Err(error) => {
                let step = failed_product_step(node_id, base_input_hash, &error);
                self.record_terminal_without_session(step, None);
                return;
            }
        };
        let expression_context = expression_context_from_admitted_values(&expression_values);
        let input_hash =
            self.compute_full_input_hash(node_id, &inputs, &expression_values, &expression_context, base_input_hash);
        let Some(node) = self.workflow.graph.node(node_id) else {
            let step = failed_product_step(node_id, input_hash, "approval node is missing from workflow graph");
            self.record_terminal_without_session(step, None);
            return;
        };
        let Some(outputs) = self.control.resumed_gate_outputs else {
            let step = failed_product_step(node_id, input_hash, "approved resume inputs are missing");
            self.record_terminal_without_session(step, None);
            return;
        };
        if !approval_gate_outputs_valid(node, outputs) {
            let step = failed_product_step(node_id, input_hash, "approved resume outputs do not match the gate schema");
            self.record_terminal_without_session(step, None);
            return;
        }
        if let Some(session) = self.product_session.as_ref()
            && {
                let mut locked = session.lock();
                locked.mark_ready(node_id).is_err() || locked.start_pure(node_id).is_err()
            }
        {
            let step = failed_product_step(node_id, input_hash, super::CHOREGRAPH_EXECUTION_FAILURE);
            self.record_terminal_without_session(step, None);
            return;
        }
        let step = completed_step_result(node_id, input_hash, node, outputs.clone(), false);
        self.record_completed_step(step, None);
    }

    fn prepare_selected_node(&mut self, ready: ReadyNode) -> DispatchOutcome {
        let node_id = ready.node_id;
        let inputs = gather_node_inputs(self.workflow, node_id, &self.port_values, self.bound_inputs);
        let base_input_hash = self.compute_base_input_hash(node_id, &inputs);
        let expression_values = match expression_values_for_consumer(self.runner_plan, node_id, &self.port_values) {
            Ok(values) => values,
            Err(error) => {
                let step = failed_product_step(node_id, base_input_hash, &error);
                self.record_terminal_without_session(step, None);
                return DispatchOutcome::SettledSynchronously;
            }
        };
        let expression_context = expression_context_from_admitted_values(&expression_values);
        let input_hash =
            self.compute_full_input_hash(node_id, &inputs, &expression_values, &expression_context, base_input_hash);

        if !ready.waived_merge_predecessors.is_empty() {
            self.has_waived_merge_edges = true;
        }
        if let Some(session) = self.product_session.as_ref() {
            let ready_result = {
                let mut locked = session.lock();
                locked
                    .waive_merge_predecessors(node_id, ready.waive_behavior, &ready.waived_merge_predecessors)
                    .and_then(|()| locked.mark_ready(node_id))
            };
            if let Err(error) = ready_result {
                let step = failed_product_step(node_id, input_hash, &choregraph_execution_error(error));
                self.record_terminal_without_session(step, None);
                return DispatchOutcome::SettledSynchronously;
            }
        }

        if !Executor::node_cache_disabled(self.workflow, node_id)
            && let Some(cached_outputs) =
                self.cache.get(&input_hash).cloned().or_else(|| self.executor.lookup_cache_fallback(&input_hash))
        {
            debug!(node = ?node_id, "cache hit, skipping execution");
            let Some(node) = self.workflow.graph.node(node_id) else {
                let step = failed_product_step(node_id, input_hash, "cached node is missing from workflow graph");
                self.record_terminal_without_session(step, None);
                return DispatchOutcome::SettledSynchronously;
            };
            let start_result = self.product_session.as_ref().map(|session| session.lock().start_pure(node_id));
            if let Some(Err(error)) = start_result {
                let step = failed_product_step(node_id, input_hash, &choregraph_execution_error(error));
                self.record_terminal_without_session(step, None);
                return DispatchOutcome::SettledSynchronously;
            }
            let step = completed_step_result(node_id, input_hash, node, cached_outputs, true);
            self.record_completed_step(step, None);
            return DispatchOutcome::SettledSynchronously;
        }

        let has_effectful_config = self.workflow.node_config(node_id).and_then(effect_operation).is_some();
        let pure_start_result = if has_effectful_config {
            None
        } else {
            self.product_session.as_ref().map(|session| session.lock().start_pure(node_id))
        };
        if let Some(Err(error)) = pure_start_result {
            let step = failed_product_step(node_id, input_hash, &choregraph_execution_error(error));
            self.record_terminal_without_session(step, None);
            return DispatchOutcome::SettledSynchronously;
        }

        let mut reservation = frontier::reservation(self.workflow.node_config(node_id));
        if let Some(conflict) = self.executor.effective_frontier_conflict(self.workflow, node_id) {
            reservation.conflict = conflict;
        }
        self.running.insert(node_id.0, reservation.clone());
        self.runner_states.insert(node_id.0, runner::RunnerStepState::Running);
        DispatchOutcome::InFlight(PreparedDispatch {
            node_id,
            inputs,
            expression_context,
            input_hash,
            reservation,
        })
    }

    fn record_completed_step(&mut self, step: StepResult, duration_millis: Option<u64>) {
        let step = match self.product_session.as_ref() {
            Some(session) => match session.lock().finish(step.node_id, &step.status) {
                Ok(()) => step,
                Err(error) => failed_product_step(step.node_id, step.input_hash, &choregraph_execution_error(error)),
            },
            None => step,
        };
        self.record_terminal_without_session(step, duration_millis);
    }

    fn record_terminal_without_session(&mut self, step: StepResult, duration_millis: Option<u64>) {
        if let NodeStatus::Completed { ref outputs, .. } = step.status {
            for (port_id, value) in outputs {
                self.port_values.insert(*port_id, value.clone());
            }
        }
        if matches!(step.status, NodeStatus::Skipped) {
            self.branch_skipped_nodes.insert(step.node_id);
        }
        self.runner_states.insert(step.node_id.0, runner_step_state(&step.status));
        emit_finished_progress(self.progress.as_ref(), &step, duration_millis);
        self.observed_completion_order.push(step.node_id);
        self.results_by_node.insert(step.node_id.0, step);
    }

    fn fail_unfinished(&mut self, diagnostic: &str) {
        for &node_id in self.topo {
            if self.results_by_node.contains_key(&node_id.0) {
                continue;
            }
            if let Some(session) = self.product_session.as_ref() {
                let mut locked = session.lock();
                let _was_marked = locked.mark_ready(node_id).and_then(|()| locked.start_pure(node_id));
            }
            let step = failed_product_step(node_id, ContentHash::from_bytes(b""), diagnostic);
            self.record_completed_step(step, None);
        }
    }

    fn build_candidates(&self, ready_nodes: &[ReadyNode]) -> Vec<lattice_core::scheduling::Candidate> {
        ready_nodes
            .iter()
            .map(|ready| {
                let mut candidate = frontier::candidate(
                    ready.node_id.0,
                    self.workflow.node_config(ready.node_id),
                    frontier::ProductFacts {
                        is_suspended: false,
                        is_cancelled: self.executor.cancellation_requested(),
                    },
                );
                if let Some(conflict) = self.executor.effective_frontier_conflict(self.workflow, ready.node_id) {
                    candidate.conflict = conflict;
                }
                candidate
            })
            .collect()
    }

    fn compute_base_input_hash(&self, node_id: NodeId, inputs: &HashMap<PortId, Value>) -> ContentHash {
        match self.workflow.node_config(node_id) {
            Some(config) => {
                let key = node_execution_cache_key_with_credentials(
                    node_id,
                    config,
                    self.workflow.node_credentials(node_id),
                    inputs,
                );
                self.executor
                    .runtime_node_cache_key(self.workflow, node_id, key, None, self.product_session.as_ref())
            }
            None => input_values_hash(inputs),
        }
    }

    fn compute_full_input_hash(
        &self,
        node_id: NodeId,
        inputs: &HashMap<PortId, Value>,
        expression_values: &BTreeMap<(u64, crate::expressions::ExpressionPortId), Value>,
        expression_context: &crate::expressions::ExpressionContext,
        base_input_hash: ContentHash,
    ) -> ContentHash {
        let raw_hash = match self.workflow.node_config(node_id) {
            Some(config) => {
                let key = node_execution_cache_key_with_expression_values(
                    node_id,
                    config,
                    self.workflow.node_credentials(node_id),
                    inputs,
                    expression_values,
                );
                self.executor.runtime_node_cache_key(
                    self.workflow,
                    node_id,
                    key,
                    Some(expression_context),
                    self.product_session.as_ref(),
                )
            }
            None => base_input_hash,
        };
        self.executor.policy_cache_key(self.workflow, node_id, raw_hash)
    }

    fn into_results(mut self, run_id: RunId, suspension: Option<ApprovalSuspensionPoint>) -> BranchFrontierOutcome {
        let results = self.topo.iter().filter_map(|node_id| self.results_by_node.remove(&node_id.0)).collect();
        BranchFrontierOutcome {
            outcome: ApprovalRunOutcome {
                run_id,
                results,
                suspension,
            },
            observed_completion_order: self.observed_completion_order,
        }
    }
}

pub(super) async fn run(request: BranchFrontierRequest<'_>) -> BranchFrontierOutcome {
    let run_id = request.run_id;
    let executor = request.executor;
    let workflow = request.workflow;
    let mut state = BranchState::new(&request);
    let mut in_flight = futures::stream::FuturesUnordered::new();

    loop {
        let (mut ready_nodes, pending_approval) = state.settle_and_collect_ready();

        if let Some(suspension) = pending_approval {
            if let Some(gate_pos) = state.topo_index.get(&suspension.node_id.0).copied() {
                ready_nodes.retain(|ready| {
                    state.topo_index.get(&ready.node_id.0).copied().is_some_and(|ready_pos| ready_pos < gate_pos)
                });
            } else {
                ready_nodes.retain(|ready| state.topo_index.contains_key(&ready.node_id.0));
            }
            if ready_nodes.is_empty() {
                if let Some((step, reservation, duration_millis)) = in_flight.next().await {
                    let step: StepResult = step;
                    let removed = state.running.remove(&step.node_id.0);
                    debug_assert_eq!(removed, Some(reservation));
                    state.record_completed_step(step, duration_millis);
                    continue;
                }
                return state.into_results(run_id, Some(suspension));
            }
        }

        if ready_nodes.is_empty() && state.running.is_empty() {
            break;
        }

        let candidates = state.build_candidates(&ready_nodes);
        let active = frontier::active_reservations(&state.running);
        let plan = match lattice_core::scheduling::plan(&executor.frontier_policy, &active, &candidates) {
            Ok(plan) => plan,
            Err(error) => {
                let diagnostic = format!("{FRONTIER_STALLED_FALLBACK}: {error:?}");
                state.fail_unfinished(&diagnostic);
                break;
            }
        };

        let mut ready_by_id = ready_nodes.into_iter().map(|ready| (ready.node_id.0, ready)).collect::<HashMap<_, _>>();
        let mut dispatched_count = 0_u32;

        for selected in plan.selected_nodes {
            let Some(ready) = ready_by_id.remove(&selected) else {
                continue;
            };
            match state.prepare_selected_node(ready) {
                DispatchOutcome::SettledSynchronously => {
                    dispatched_count = dispatched_count.saturating_add(1);
                }
                DispatchOutcome::InFlight(prepared) => {
                    let session = state.product_session.clone();
                    let progress = state.progress.clone();
                    in_flight.push(async move {
                        let effect = match session.as_ref() {
                            Some(session) => EffectExecution::Product(session),
                            None => EffectExecution::Compatibility,
                        };
                        if let Some(sender) = progress.as_ref()
                            && let Err(fault) = sender.send(NodeProgress::Started {
                                node_id: prepared.node_id,
                            })
                        {
                            error!(node = ?prepared.node_id, ?fault, "executor start observation incomplete");
                        }
                        let started = std::time::Instant::now();
                        let step = executor
                            .execute_node_with_expression_context(NodeExecution {
                                workflow,
                                node_id: prepared.node_id,
                                inputs: &prepared.inputs,
                                expression_context: &prepared.expression_context,
                                input_hash: Some(prepared.input_hash),
                                parent_run_id: Some(run_id),
                                effect,
                            })
                            .await;
                        let duration_millis = u64::try_from(started.elapsed().as_millis()).ok();
                        (step, prepared.reservation, duration_millis)
                    });
                    dispatched_count = dispatched_count.saturating_add(1);
                }
            }
        }

        if dispatched_count > 0 && in_flight.is_empty() {
            continue;
        }

        if let Some((step, reservation, duration_millis)) = in_flight.next().await {
            let removed = state.running.remove(&step.node_id.0);
            debug_assert_eq!(removed, Some(reservation));
            state.record_completed_step(step, duration_millis);
            continue;
        }

        if dispatched_count == 0 && !ready_by_id.is_empty() {
            let diagnostic = plan.blocked_nodes.first().map_or_else(
                || FRONTIER_STALLED_FALLBACK.to_owned(),
                |blocked| frontier::stall_diagnostic(blocked.reason),
            );
            state.fail_unfinished(&diagnostic);
            break;
        }
    }

    info!(run = %run_id, steps = state.results_by_node.len(), "workflow branch-frontier execution complete");
    state.into_results(run_id, None)
}

fn direct_predecessors_map(runner_plan: &runner::RunnerWorkflow, topo: &[NodeId]) -> BTreeMap<u64, Vec<u64>> {
    let mut map = topo.iter().map(|node_id| (node_id.0, BTreeSet::new())).collect::<BTreeMap<_, _>>();
    for edge in &runner_plan.edges {
        if let Some(preds) = map.get_mut(&edge.target_node) {
            preds.insert(edge.source_node);
        }
    }
    for dependency in &runner_plan.expression_dependencies {
        if let Some(preds) = map.get_mut(&dependency.consumer_node) {
            preds.insert(dependency.producer_node);
        }
    }
    for &(source_node, target_node) in &runner_plan.control_dependencies {
        if let Some(preds) = map.get_mut(&target_node) {
            preds.insert(source_node);
        }
    }
    map.into_iter().map(|(node_id, preds)| (node_id, preds.into_iter().collect())).collect()
}

fn gather_node_inputs(
    workflow: &Workflow,
    node_id: NodeId,
    port_values: &HashMap<PortId, Value>,
    bound_inputs: &HashMap<PortId, Value>,
) -> HashMap<PortId, Value> {
    let mut inputs = gather_inputs(workflow, node_id, port_values);
    if let Some(node) = workflow.graph.node(node_id) {
        for port in &node.input_ports {
            if let Some(value) = bound_inputs.get(&port.id) {
                inputs.insert(port.id, value.clone());
            }
        }
    }
    inputs
}
