//! Controlled Choregraph edge waiver for `Merge` joins whose policy permits
//! skipped conditional branches (`First`, `Last`, `Collect`) or settled
//! failed/skipped branches (`Settled`).
//!
//! Skipped and failed upstream nodes remain terminally `Cancelled` or `Failed`
//! in machine state and never mask upstream run failures. The canonical workflow
//! `MachineIdentity` stored in the session's `TransitionContext` is preserved
//! unchanged so downstream effect bindings stay bound to the admitted workflow graph.

use std::collections::BTreeSet;

use choregraph_core::concrete::effect::ConcreteEffectDeclaration;
use choregraph_core::concrete::effect::ConcreteEffectDeclarationSpec;
use choregraph_core::concrete::machine::MachineSpecV2;
use choregraph_core::concrete::reference::ConcreteReferenceSpec;
use choregraph_core::concrete::reference::ReferenceBinding;
use choregraph_core::concrete::reference::ReferenceBindingSpec;
use choregraph_core::model::automaton::AdmittedMachine;
use choregraph_core::model::automaton::MachineSpec;
use choregraph_core::model::automaton::MachineState;
use choregraph_core::model::dispatch::EffectDeclaration;
use choregraph_core::model::dispatch::EffectDeclarationSpec;
use choregraph_core::model::graph::EdgeSpec;
use choregraph_core::model::graph::NodeSpec;
use choregraph_core::model::pause::SuspensionDeclaration;
use choregraph_core::model::pause::SuspensionDeclarationSpec;
use choregraph_core::model::semantics::DURABLE_SUSPENSION_V1;
use choregraph_core::model::semantics::LINEAR_LIFECYCLE_V1;
use choregraph_core::model::semantics::LifecycleProfile;
use choregraph_core::model::semantics::LocalState;
use choregraph_core::model::semantics::MachineSchema;

use crate::control_flow::MergeSkipBehavior;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;

pub(super) fn waive_merge_predecessors(
    machine: &AdmittedMachine,
    state: &MachineState,
    merge_node: NodeId,
    skip_behavior: MergeSkipBehavior,
    waived_predecessors: &BTreeSet<NodeId>,
) -> Result<Option<AdmittedMachine>, super::Error> {
    if waived_predecessors.is_empty() {
        return Ok(None);
    }
    let allow_failed = match skip_behavior {
        MergeSkipBehavior::RequireAllBranches => return Err(super::Error::TransitionDenied),
        MergeSkipBehavior::AllowSkippedBranches => false,
        MergeSkipBehavior::AllowSettledBranches => true,
    };
    let merge_ref = super::node_reference(merge_node);
    let merge_id = machine
        .node_ids()
        .iter()
        .find(|candidate| candidate.as_str() == merge_ref)
        .ok_or(super::Error::TransitionDenied)?;
    if state.state(merge_id) != Some(LocalState::Pending) {
        return Err(super::Error::TransitionDenied);
    }
    let waived_refs =
        waived_predecessors.iter().map(|node_id| super::node_reference(*node_id)).collect::<BTreeSet<_>>();
    let dependencies = machine.dependencies(merge_id).ok_or(super::Error::TransitionDenied)?;
    let mut completed_count = 0usize;
    let mut waived_edges = BTreeSet::new();
    for dependency in dependencies {
        match state.state(dependency) {
            Some(LocalState::Completed) => {
                completed_count = completed_count.saturating_add(1);
            }
            Some(LocalState::Cancelled) if waived_refs.contains(dependency.as_str()) => {
                waived_edges.insert((dependency.as_str().to_owned(), merge_ref.clone()));
            }
            Some(LocalState::Failed) if allow_failed && waived_refs.contains(dependency.as_str()) => {
                waived_edges.insert((dependency.as_str().to_owned(), merge_ref.clone()));
            }
            Some(
                LocalState::Pending
                | LocalState::Ready
                | LocalState::Running
                | LocalState::Failed
                | LocalState::Cancelled
                | LocalState::Suspended,
            )
            | None => return Err(super::Error::TransitionDenied),
        }
    }
    if waived_edges.is_empty() {
        return Ok(None);
    }
    if !allow_failed && completed_count == 0 {
        return Err(super::Error::TransitionDenied);
    }
    let pruned = prune_waived_edges(machine, &waived_edges)?;
    if !choregraph_core::invariant::invariant(&pruned, state) {
        return Err(super::Error::TransitionDenied);
    }
    Ok(Some(pruned))
}

pub(super) fn prune_restored_merge_edges(
    workflow: &Workflow,
    machine: &AdmittedMachine,
    state: &MachineState,
) -> Result<Option<AdmittedMachine>, super::Error> {
    let mut waived_edges = BTreeSet::new();
    for node in workflow.graph.nodes() {
        let Some(NodeConfig::Merge(config)) = workflow.node_config(node.id) else {
            continue;
        };
        let allow_failed = match config.policy.skip_behavior() {
            MergeSkipBehavior::RequireAllBranches => continue,
            MergeSkipBehavior::AllowSkippedBranches => false,
            MergeSkipBehavior::AllowSettledBranches => true,
        };
        let merge_ref = super::node_reference(node.id);
        let Some(merge_id) = machine.node_ids().iter().find(|candidate| candidate.as_str() == merge_ref) else {
            continue;
        };
        if state.state(merge_id) != Some(LocalState::Completed) {
            continue;
        }
        let Some(dependencies) = machine.dependencies(merge_id) else {
            continue;
        };
        let mut completed_count = 0usize;
        let mut merge_waivers = Vec::with_capacity(dependencies.len());
        for dependency in dependencies {
            match state.state(dependency) {
                Some(LocalState::Completed) => {
                    completed_count = completed_count.saturating_add(1);
                }
                Some(LocalState::Cancelled) => {
                    merge_waivers.push((dependency.as_str().to_owned(), merge_ref.clone()));
                }
                Some(LocalState::Failed) if allow_failed => {
                    merge_waivers.push((dependency.as_str().to_owned(), merge_ref.clone()));
                }
                Some(
                    LocalState::Pending
                    | LocalState::Ready
                    | LocalState::Running
                    | LocalState::Failed
                    | LocalState::Suspended,
                )
                | None => return Err(super::Error::InvalidCheckpoint),
            }
        }
        if !merge_waivers.is_empty() {
            if !allow_failed && completed_count == 0 {
                return Err(super::Error::InvalidCheckpoint);
            }
            waived_edges.extend(merge_waivers);
        }
    }
    if waived_edges.is_empty() {
        return Ok(None);
    }
    let pruned = prune_waived_edges(machine, &waived_edges).map_err(|_| super::Error::InvalidCheckpoint)?;
    if !choregraph_core::invariant::invariant(&pruned, state) {
        return Err(super::Error::InvalidCheckpoint);
    }
    Ok(Some(pruned))
}

fn prune_waived_edges(
    machine: &AdmittedMachine,
    waived_edges: &BTreeSet<(String, String)>,
) -> Result<AdmittedMachine, super::Error> {
    let nodes = machine
        .node_ids()
        .iter()
        .map(|node_id| {
            let operations = machine
                .operations(node_id)
                .map(|ops| ops.iter().map(|op| op.as_str().to_owned()).collect())
                .unwrap_or_default();
            NodeSpec::new(node_id.as_str().to_owned(), operations)
        })
        .collect::<Vec<_>>();
    let edges = machine
        .edges()
        .iter()
        .filter(|edge| !waived_edges.contains(&(edge.source.as_str().to_owned(), edge.target.as_str().to_owned())))
        .map(|edge| EdgeSpec::new(edge.source.as_str().to_owned(), edge.target.as_str().to_owned()))
        .collect::<Vec<_>>();
    let suspensions = machine.suspension_declarations().iter().map(suspension_spec).collect::<Vec<_>>();
    let lifecycle_profile = lifecycle_profile_label(machine.lifecycle_profile()).to_owned();
    let limits = machine.limits();

    match machine.schema_version() {
        MachineSchema::V1 => {
            let effects = machine.effect_declarations().iter().map(v1_effect_spec).collect::<Vec<_>>();
            let spec = MachineSpec {
                schema: machine.schema().to_owned(),
                lifecycle_profile,
                nodes,
                edges,
                effects,
                suspensions,
            };
            AdmittedMachine::admit(spec, limits).map_err(|_| super::Error::TransitionDenied)
        }
        MachineSchema::V2 => {
            let effects = machine.concrete_effect_declarations().iter().map(v2_effect_spec).collect::<Vec<_>>();
            let spec = MachineSpecV2 {
                schema: machine.schema().to_owned(),
                lifecycle_profile,
                nodes,
                edges,
                effects,
                suspensions,
            };
            AdmittedMachine::admit_v2(spec, limits).map_err(|_| super::Error::TransitionDenied)
        }
    }
}

const fn lifecycle_profile_label(profile: LifecycleProfile) -> &'static str {
    match profile {
        LifecycleProfile::LinearV1 => LINEAR_LIFECYCLE_V1,
        LifecycleProfile::DurableSuspensionV1 => DURABLE_SUSPENSION_V1,
    }
}

fn suspension_spec(declaration: &SuspensionDeclaration) -> SuspensionDeclarationSpec {
    SuspensionDeclarationSpec {
        node_id: declaration.node_id.as_str().to_owned(),
        class: declaration.class.as_str().to_owned(),
        reference: declaration.reference.as_str().to_owned(),
    }
}

fn v1_effect_spec(declaration: &EffectDeclaration) -> EffectDeclarationSpec {
    EffectDeclarationSpec {
        node_id: declaration.node_id.as_str().to_owned(),
        transition: declaration.transition,
        operation: declaration.operation.as_str().to_owned(),
        resource: declaration.resource.as_str().to_owned(),
        ability: declaration.ability.as_str().to_owned(),
        request: declaration.request.as_str().to_owned(),
        payload: declaration.payload.as_str().to_owned(),
    }
}

fn v2_effect_spec(declaration: &ConcreteEffectDeclaration) -> ConcreteEffectDeclarationSpec {
    ConcreteEffectDeclarationSpec {
        declaration_key: declaration.declaration_key.as_str().to_owned(),
        node_id: declaration.node_id.as_str().to_owned(),
        transition: declaration.transition,
        operation: declaration.operation.as_str().to_owned(),
        resource: declaration.resource.as_str().to_owned(),
        ability: declaration.ability.as_str().to_owned(),
        request_binding: reference_binding_spec(&declaration.request_binding),
        payload_binding: reference_binding_spec(&declaration.payload_binding),
    }
}

fn reference_binding_spec(binding: &ReferenceBinding) -> ReferenceBindingSpec {
    match binding {
        ReferenceBinding::Exact(reference) => ReferenceBindingSpec::Exact {
            reference: ConcreteReferenceSpec {
                profile: reference.profile.as_str().to_owned(),
                identity: reference.identity.as_str().to_owned(),
            },
        },
        ReferenceBinding::Slot { slot_id, source_ref } => ReferenceBindingSpec::Slot {
            slot_id: slot_id.as_str().to_owned(),
            source_ref: source_ref.as_str().to_owned(),
        },
    }
}
