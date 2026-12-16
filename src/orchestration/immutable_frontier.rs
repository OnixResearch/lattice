//! `ImmutableTreeSnapshot(tree_id)` conflict-free ready-frontier scheduler and
//! Cairn typed obligation -> `lattice.workflow-intent-plan.v1` compiler & comparator.
//!
//! - Dispatches downstream wave nodes the instant their exact parent `tree_id`
//!   completes without blocking on unrelated parallel arms.
//! - Treats `ImmutableTreeSnapshot(tree_id)` accesses as mutually non-conflicting
//!   while retaining conservative conflict rules for mutable host file reads/writes
//!   and rejecting undeclared mutable paths posing as immutable snapshots.
//! - Compiles Cairn typed obligation graphs into canonical inert
//!   `lattice.workflow-intent-plan.v1` plans and requires explicit owner readmission
//!   on any obligation diff.

// r[impl derive.lattice.immutable_frontier]
// r[impl derive.lattice.self_deriving_dag]

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

pub const WORKFLOW_INTENT_PLAN_SCHEMA: &str = "lattice.workflow-intent-plan.v1";
const OBLIGATION_DIGEST_DOMAIN: &[u8] = b"lattice.workflow-intent-plan.v1:obligation";
const PLAN_ID_DOMAIN: &[u8] = b"lattice.workflow-intent-plan.v1:plan";

/// Content-addressed immutable `mantle-vcs` tree snapshot (`b3:<64 lowercase hex>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ImmutableTreeSnapshot(pub String);

impl ImmutableTreeSnapshot {
    /// Constructs a validated `ImmutableTreeSnapshot`, rejecting mutable file paths
    /// or non-`b3:<64 lowercase hex>` identifiers fail-closed.
    pub fn new(tree_id: impl Into<String>) -> Result<Self, ImmutableFrontierError> {
        let tree_id = tree_id.into();
        if !is_valid_b3(&tree_id) {
            return Err(ImmutableFrontierError::InvalidImmutableSnapshotAlias(tree_id));
        }
        Ok(Self(tree_id))
    }

    pub fn tree_id(&self) -> &str {
        &self.0
    }
}

/// Resource access declaration for ready-frontier conflict analysis.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "target", rename_all = "snake_case")]
pub enum ResourceAccess {
    ImmutableSnapshot(ImmutableTreeSnapshot),
    MutableFileRead(String),
    MutableFileWrite(String),
}

/// One schedulable node in a barrier-free ready-frontier DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrontierDagNode {
    pub node_id: String,
    pub wave_arm: String,
    pub required_parent_tree_id: Option<ImmutableTreeSnapshot>,
    pub parent_node_ids: Vec<String>,
    pub resources: Vec<ResourceAccess>,
    pub lane: String,
}

/// Barrier-free ready-frontier scheduler over `ImmutableTreeSnapshot(tree_id)` dependencies.
#[derive(Debug, Clone)]
pub struct ReadyFrontierScheduler {
    max_parallel_slots: usize,
    available_trees: BTreeSet<String>,
    nodes: BTreeMap<String, FrontierDagNode>,
    running: BTreeSet<String>,
    completed: BTreeSet<String>,
}

/// Typed Cairn obligation input for compiling a self-deriving Lattice DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CairnObligationSpec {
    pub obligation_id: String,
    pub change_id: String,
    pub requirement_ref: String,
    pub operation_profile: String,
    pub prerequisites: Vec<String>,
    pub required_capabilities: BTreeSet<String>,
    pub input_digest: String,
}

/// One topologically normalized node inside `WorkflowIntentPlanV1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompiledPlanNode {
    pub node_id: String,
    pub obligation_id: String,
    pub change_id: String,
    pub requirement_ref: String,
    pub operation_profile: String,
    pub prerequisites: Vec<String>,
    pub required_capabilities: BTreeSet<String>,
    pub obligation_digest: String,
}

/// Canonical `lattice.workflow-intent-plan.v1` plan compiled from Cairn obligations.
/// Always inert (`execution_grant == false`); never self-grants host effects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowIntentPlanV1 {
    pub schema: String,
    pub plan_id: String,
    pub source_change_ids: Vec<String>,
    pub nodes: Vec<CompiledPlanNode>,
    pub execution_grant: bool,
}

/// Comparison report between two compiled `WorkflowIntentPlanV1` plans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentPlanDiff {
    pub base_plan_id: String,
    pub proposed_plan_id: String,
    pub added_obligations: Vec<String>,
    pub removed_obligations: Vec<String>,
    pub changed_obligations: Vec<String>,
    pub owner_readmission_required: bool,
    pub disposition: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImmutableFrontierError {
    ZeroParallelSlots,
    InvalidImmutableSnapshotAlias(String),
    EmptyField(&'static str),
    DuplicateNodeId(String),
    SelfDependency(String),
    UnknownNodeId(String),
    NodeNotRunning(String),
    EmptyObligations,
    DuplicateObligationId(String),
    MissingPrerequisite {
        obligation_id: String,
        prerequisite: String,
    },
    CycleDetected(Vec<String>),
    InvalidDigest {
        field: &'static str,
        value: String,
    },
    UnsupportedPlanSchema(String),
    PlanTampered {
        expected_plan_id: String,
        observed_plan_id: String,
    },
    ExecutionGrantForbidden,
}

impl std::fmt::Display for ImmutableFrontierError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroParallelSlots => formatter.write_str("ready-frontier max_parallel_slots must be positive"),
            Self::InvalidImmutableSnapshotAlias(alias) => {
                write!(formatter, "invalid ImmutableTreeSnapshot alias (must be b3:<64 lowercase hex>): {alias}")
            }
            Self::EmptyField(field) => write!(formatter, "required field `{field}` must not be empty"),
            Self::DuplicateNodeId(node_id) => write!(formatter, "duplicate frontier DAG node_id: {node_id}"),
            Self::SelfDependency(node_id) => write!(formatter, "frontier DAG node cannot depend on itself: {node_id}"),
            Self::UnknownNodeId(node_id) => write!(formatter, "unknown frontier DAG node_id: {node_id}"),
            Self::NodeNotRunning(node_id) => write!(formatter, "frontier DAG node is not currently running: {node_id}"),
            Self::EmptyObligations => formatter.write_str("Cairn obligation list must not be empty"),
            Self::DuplicateObligationId(id) => write!(formatter, "duplicate Cairn obligation_id: {id}"),
            Self::MissingPrerequisite {
                obligation_id,
                prerequisite,
            } => write!(formatter, "obligation `{obligation_id}` references missing prerequisite `{prerequisite}`"),
            Self::CycleDetected(nodes) => write!(formatter, "obligation dependency cycle detected: {}", nodes.join(", ")),
            Self::InvalidDigest { field, value } => {
                write!(formatter, "invalid b3:<64 hex> digest for `{field}`: {value}")
            }
            Self::UnsupportedPlanSchema(schema) => write!(formatter, "unsupported workflow intent plan schema: {schema}"),
            Self::PlanTampered {
                expected_plan_id,
                observed_plan_id,
            } => write!(
                formatter,
                "workflow intent plan integrity failed: expected {expected_plan_id}, observed {observed_plan_id}"
            ),
            Self::ExecutionGrantForbidden => {
                formatter.write_str("compiled workflow-intent plan must remain inert (execution_grant = false)")
            }
        }
    }
}

impl std::error::Error for ImmutableFrontierError {}

fn is_valid_b3(value: &str) -> bool {
    let Some(hex_part) = value.strip_prefix("b3:") else {
        return false;
    };
    hex_part.len() == 64 && hex_part.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn hash_str(hasher: &mut blake3::Hasher, value: &str) {
    let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_be_bytes());
    hasher.update(value.as_bytes());
}

/// Returns `true` iff two resource accesses conflict and cannot execute concurrently.
///
/// - Two `ImmutableSnapshot` accesses NEVER conflict (even on the same `tree_id`).
/// - A `MutableFileWrite(path)` conflicts with any `MutableFileRead(path)` or
///   `MutableFileWrite(path)` on the same normalized path.
/// - Two `MutableFileRead` accesses do not conflict with each other.
pub fn resources_conflict(left: &ResourceAccess, right: &ResourceAccess) -> bool {
    match (left, right) {
        (ResourceAccess::ImmutableSnapshot(_), _) | (_, ResourceAccess::ImmutableSnapshot(_)) => false,
        (ResourceAccess::MutableFileWrite(a), ResourceAccess::MutableFileWrite(b))
        | (ResourceAccess::MutableFileWrite(a), ResourceAccess::MutableFileRead(b))
        | (ResourceAccess::MutableFileRead(a), ResourceAccess::MutableFileWrite(b)) => a.trim() == b.trim(),
        (ResourceAccess::MutableFileRead(_), ResourceAccess::MutableFileRead(_)) => false,
    }
}

impl ReadyFrontierScheduler {
    pub fn new(
        initial_snapshots: Vec<ImmutableTreeSnapshot>,
        max_parallel_slots: usize,
    ) -> Result<Self, ImmutableFrontierError> {
        if max_parallel_slots == 0 {
            return Err(ImmutableFrontierError::ZeroParallelSlots);
        }
        let mut available_trees = BTreeSet::new();
        for snapshot in initial_snapshots {
            if !is_valid_b3(snapshot.tree_id()) {
                return Err(ImmutableFrontierError::InvalidImmutableSnapshotAlias(snapshot.0));
            }
            available_trees.insert(snapshot.0);
        }
        Ok(Self {
            max_parallel_slots,
            available_trees,
            nodes: BTreeMap::new(),
            running: BTreeSet::new(),
            completed: BTreeSet::new(),
        })
    }

    /// Registers a node into the frontier DAG after validating immutable snapshot aliases
    /// and mutable path declarations fail-closed.
    pub fn add_node(&mut self, node: FrontierDagNode) -> Result<(), ImmutableFrontierError> {
        if node.node_id.trim().is_empty() {
            return Err(ImmutableFrontierError::EmptyField("node_id"));
        }
        if node.wave_arm.trim().is_empty() {
            return Err(ImmutableFrontierError::EmptyField("wave_arm"));
        }
        if node.lane.trim().is_empty() {
            return Err(ImmutableFrontierError::EmptyField("lane"));
        }
        if self.nodes.contains_key(&node.node_id) {
            return Err(ImmutableFrontierError::DuplicateNodeId(node.node_id));
        }
        if let Some(required_tree) = &node.required_parent_tree_id
            && !is_valid_b3(required_tree.tree_id())
        {
            return Err(ImmutableFrontierError::InvalidImmutableSnapshotAlias(required_tree.0.clone()));
        }
        for parent in &node.parent_node_ids {
            if parent == &node.node_id {
                return Err(ImmutableFrontierError::SelfDependency(node.node_id));
            }
        }
        for resource in &node.resources {
            match resource {
                ResourceAccess::ImmutableSnapshot(snapshot) => {
                    if !is_valid_b3(snapshot.tree_id()) {
                        return Err(ImmutableFrontierError::InvalidImmutableSnapshotAlias(snapshot.0.clone()));
                    }
                }
                ResourceAccess::MutableFileRead(path) | ResourceAccess::MutableFileWrite(path) => {
                    if path.trim().is_empty() {
                        return Err(ImmutableFrontierError::EmptyField("mutable_file_path"));
                    }
                }
            }
        }
        self.nodes.insert(node.node_id.clone(), node);
        Ok(())
    }

    /// Dispatches the next conflict-free batch of ready nodes without imposing coarse wave
    /// barriers across unrelated parallel arms.
    pub fn next_ready_batch(&mut self) -> Vec<String> {
        let mut active_resources: Vec<ResourceAccess> = self
            .running
            .iter()
            .filter_map(|node_id| self.nodes.get(node_id))
            .flat_map(|node| node.resources.iter().cloned())
            .collect();

        let mut selected = Vec::new();
        for (node_id, node) in &self.nodes {
            if self.running.len() + selected.len() >= self.max_parallel_slots {
                break;
            }
            if self.completed.contains(node_id) || self.running.contains(node_id) {
                continue;
            }
            let parent_tree_ready = node
                .required_parent_tree_id
                .as_ref()
                .is_none_or(|tree| self.available_trees.contains(tree.tree_id()));
            if !parent_tree_ready {
                continue;
            }
            let parent_nodes_ready = node.parent_node_ids.iter().all(|parent| self.completed.contains(parent));
            if !parent_nodes_ready {
                continue;
            }
            let has_conflict = node
                .resources
                .iter()
                .any(|candidate| active_resources.iter().any(|active| resources_conflict(candidate, active)));
            if has_conflict {
                continue;
            }
            active_resources.extend(node.resources.iter().cloned());
            selected.push(node_id.clone());
        }

        for node_id in &selected {
            self.running.insert(node_id.clone());
        }
        selected
    }

    /// Completes a running node, releases its active resource reservations, and publishes
    /// its produced `ImmutableTreeSnapshot` so downstream nodes waiting on that exact `tree_id`
    /// become immediately eligible.
    pub fn complete_node(
        &mut self,
        node_id: &str,
        produced_tree_id: Option<ImmutableTreeSnapshot>,
    ) -> Result<(), ImmutableFrontierError> {
        if !self.nodes.contains_key(node_id) {
            return Err(ImmutableFrontierError::UnknownNodeId(node_id.to_string()));
        }
        if !self.running.contains(node_id) {
            return Err(ImmutableFrontierError::NodeNotRunning(node_id.to_string()));
        }
        if let Some(snapshot) = produced_tree_id {
            if !is_valid_b3(snapshot.tree_id()) {
                return Err(ImmutableFrontierError::InvalidImmutableSnapshotAlias(snapshot.0));
            }
            self.available_trees.insert(snapshot.0);
        }
        self.running.remove(node_id);
        self.completed.insert(node_id.to_string());
        Ok(())
    }

    pub fn running_nodes(&self) -> Vec<String> {
        self.running.iter().cloned().collect()
    }

    pub fn completed_nodes(&self) -> Vec<String> {
        self.completed.iter().cloned().collect()
    }

    pub fn is_complete(&self) -> bool {
        self.completed.len() == self.nodes.len() && self.running.is_empty()
    }
}

/// Compiles normalized Cairn typed obligations into a canonical, inert
/// `lattice.workflow-intent-plan.v1` execution DAG plan.
pub fn compile_cairn_obligations_to_intent_plan(
    obligations: &[CairnObligationSpec],
) -> Result<WorkflowIntentPlanV1, ImmutableFrontierError> {
    if obligations.is_empty() {
        return Err(ImmutableFrontierError::EmptyObligations);
    }

    let mut by_id: BTreeMap<String, &CairnObligationSpec> = BTreeMap::new();
    let mut source_changes = BTreeSet::new();

    for spec in obligations {
        validate_obligation(spec)?;
        if by_id.insert(spec.obligation_id.clone(), spec).is_some() {
            return Err(ImmutableFrontierError::DuplicateObligationId(spec.obligation_id.clone()));
        }
        source_changes.insert(spec.change_id.clone());
    }

    // Validate prerequisites & construct Kahn's topological sort structures.
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, spec) in &by_id {
        let mut unique_prereqs = BTreeSet::new();
        for prereq in &spec.prerequisites {
            if !by_id.contains_key(prereq) {
                return Err(ImmutableFrontierError::MissingPrerequisite {
                    obligation_id: id.clone(),
                    prerequisite: prereq.clone(),
                });
            }
            unique_prereqs.insert(prereq.clone());
        }
        indegree.insert(id.clone(), unique_prereqs.len());
        for prereq in unique_prereqs {
            dependents.entry(prereq).or_default().push(id.clone());
        }
    }

    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|&(_, degree)| *degree == 0)
        .map(|(id, _)| id.clone())
        .collect();

    let mut ordered_nodes = Vec::with_capacity(by_id.len());
    while let Some(next_id) = ready.pop_first() {
        let spec = by_id[&next_id];
        let mut prereqs: Vec<String> =
            spec.prerequisites.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect();
        prereqs.sort();
        let obligation_digest = compute_obligation_digest(spec, &prereqs);
        ordered_nodes.push(CompiledPlanNode {
            node_id: format!("obligation:{}", spec.obligation_id),
            obligation_id: spec.obligation_id.clone(),
            change_id: spec.change_id.clone(),
            requirement_ref: spec.requirement_ref.clone(),
            operation_profile: spec.operation_profile.clone(),
            prerequisites: prereqs,
            required_capabilities: spec.required_capabilities.clone(),
            obligation_digest,
        });

        if let Some(children) = dependents.get(&next_id) {
            for child in children {
                if let Some(degree) = indegree.get_mut(child) {
                    *degree -= 1;
                    if *degree == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }

    if ordered_nodes.len() != by_id.len() {
        let remaining: Vec<String> = indegree
            .into_iter()
            .filter(|(_, degree)| *degree > 0)
            .map(|(id, _)| id)
            .collect();
        return Err(ImmutableFrontierError::CycleDetected(remaining));
    }

    let source_change_ids: Vec<String> = source_changes.into_iter().collect();
    let plan_id = compute_plan_id(&source_change_ids, &ordered_nodes);

    Ok(WorkflowIntentPlanV1 {
        schema: WORKFLOW_INTENT_PLAN_SCHEMA.to_string(),
        plan_id,
        source_change_ids,
        nodes: ordered_nodes,
        execution_grant: false,
    })
}

/// Compares two compiled `WorkflowIntentPlanV1` plans and requires explicit owner
/// readmission whenever any obligation is added, removed, or modified.
pub fn compare_intent_plans(
    base: &WorkflowIntentPlanV1,
    proposed: &WorkflowIntentPlanV1,
) -> Result<IntentPlanDiff, ImmutableFrontierError> {
    verify_plan_integrity(base)?;
    verify_plan_integrity(proposed)?;

    let base_map: BTreeMap<&str, &CompiledPlanNode> =
        base.nodes.iter().map(|node| (node.obligation_id.as_str(), node)).collect();
    let proposed_map: BTreeMap<&str, &CompiledPlanNode> =
        proposed.nodes.iter().map(|node| (node.obligation_id.as_str(), node)).collect();

    let added_obligations: Vec<String> = proposed_map
        .keys()
        .filter(|id| !base_map.contains_key(**id))
        .map(|id| (*id).to_string())
        .collect();
    let removed_obligations: Vec<String> = base_map
        .keys()
        .filter(|id| !proposed_map.contains_key(**id))
        .map(|id| (*id).to_string())
        .collect();
    let changed_obligations: Vec<String> = base_map
        .iter()
        .filter_map(|(id, base_node)| {
            proposed_map.get(id).filter(|proposed_node| *proposed_node != base_node).map(|_| (*id).to_string())
        })
        .collect();

    let owner_readmission_required = !added_obligations.is_empty()
        || !removed_obligations.is_empty()
        || !changed_obligations.is_empty()
        || base.plan_id != proposed.plan_id;

    let disposition = if owner_readmission_required {
        "owner_readmission_required"
    } else {
        "identical_inert_plan"
    };

    Ok(IntentPlanDiff {
        base_plan_id: base.plan_id.clone(),
        proposed_plan_id: proposed.plan_id.clone(),
        added_obligations,
        removed_obligations,
        changed_obligations,
        owner_readmission_required,
        disposition: disposition.to_string(),
    })
}

fn validate_obligation(spec: &CairnObligationSpec) -> Result<(), ImmutableFrontierError> {
    if spec.obligation_id.trim().is_empty() {
        return Err(ImmutableFrontierError::EmptyField("obligation_id"));
    }
    if spec.change_id.trim().is_empty() {
        return Err(ImmutableFrontierError::EmptyField("change_id"));
    }
    if spec.requirement_ref.trim().is_empty() {
        return Err(ImmutableFrontierError::EmptyField("requirement_ref"));
    }
    if spec.operation_profile.trim().is_empty() {
        return Err(ImmutableFrontierError::EmptyField("operation_profile"));
    }
    if !is_valid_b3(&spec.input_digest) {
        return Err(ImmutableFrontierError::InvalidDigest {
            field: "input_digest",
            value: spec.input_digest.clone(),
        });
    }
    Ok(())
}

fn verify_plan_integrity(plan: &WorkflowIntentPlanV1) -> Result<(), ImmutableFrontierError> {
    if plan.schema != WORKFLOW_INTENT_PLAN_SCHEMA {
        return Err(ImmutableFrontierError::UnsupportedPlanSchema(plan.schema.clone()));
    }
    if plan.execution_grant {
        return Err(ImmutableFrontierError::ExecutionGrantForbidden);
    }
    let expected = compute_plan_id(&plan.source_change_ids, &plan.nodes);
    if expected != plan.plan_id {
        return Err(ImmutableFrontierError::PlanTampered {
            expected_plan_id: expected,
            observed_plan_id: plan.plan_id.clone(),
        });
    }
    Ok(())
}

fn compute_obligation_digest(spec: &CairnObligationSpec, canonical_prereqs: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(OBLIGATION_DIGEST_DOMAIN);
    hash_str(&mut hasher, &spec.obligation_id);
    hash_str(&mut hasher, &spec.change_id);
    hash_str(&mut hasher, &spec.requirement_ref);
    hash_str(&mut hasher, &spec.operation_profile);
    hash_str(&mut hasher, &spec.input_digest);
    hasher.update(&(canonical_prereqs.len() as u64).to_be_bytes());
    for prereq in canonical_prereqs {
        hash_str(&mut hasher, prereq);
    }
    hasher.update(&(spec.required_capabilities.len() as u64).to_be_bytes());
    for capability in &spec.required_capabilities {
        hash_str(&mut hasher, capability);
    }
    format!("b3:{}", hasher.finalize().to_hex())
}

fn compute_plan_id(source_change_ids: &[String], nodes: &[CompiledPlanNode]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(PLAN_ID_DOMAIN);
    hash_str(&mut hasher, WORKFLOW_INTENT_PLAN_SCHEMA);
    hasher.update(&(source_change_ids.len() as u64).to_be_bytes());
    for change_id in source_change_ids {
        hash_str(&mut hasher, change_id);
    }
    hasher.update(&(nodes.len() as u64).to_be_bytes());
    for node in nodes {
        hash_str(&mut hasher, &node.node_id);
        hash_str(&mut hasher, &node.obligation_id);
        hash_str(&mut hasher, &node.change_id);
        hash_str(&mut hasher, &node.requirement_ref);
        hash_str(&mut hasher, &node.operation_profile);
        hash_str(&mut hasher, &node.obligation_digest);
    }
    format!("b3:{}", hasher.finalize().to_hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b3(label: &str) -> String {
        format!("b3:{}", blake3::hash(label.as_bytes()).to_hex())
    }

    fn snap(label: &str) -> ImmutableTreeSnapshot {
        ImmutableTreeSnapshot::new(b3(label)).expect("valid snapshot")
    }

    #[test]
    fn dispatches_downstream_wave_node_as_soon_as_exact_parent_tree_completes_without_barrier() {
        let root_tree = snap("tree-root");
        let arm_a_tree = snap("tree-arm-a-v1");
        let arm_b_tree = snap("tree-arm-b-v1");

        let mut scheduler = ReadyFrontierScheduler::new(vec![root_tree.clone()], 4).expect("scheduler");

        // Parallel Arm A step 1 and Arm B step 1 both read the SAME ImmutableTreeSnapshot(root_tree)
        // with zero conflict.
        scheduler
            .add_node(FrontierDagNode {
                node_id: "arm-a-step1".to_string(),
                wave_arm: "arm-a".to_string(),
                required_parent_tree_id: Some(root_tree.clone()),
                parent_node_ids: Vec::new(),
                resources: vec![ResourceAccess::ImmutableSnapshot(root_tree.clone())],
                lane: "verify".to_string(),
            })
            .expect("add a1");
        scheduler
            .add_node(FrontierDagNode {
                node_id: "arm-b-step1".to_string(),
                wave_arm: "arm-b".to_string(),
                required_parent_tree_id: Some(root_tree.clone()),
                parent_node_ids: Vec::new(),
                resources: vec![ResourceAccess::ImmutableSnapshot(root_tree)],
                lane: "verify".to_string(),
            })
            .expect("add b1");

        // Downstream Arm A step 2 depends ONLY on `arm_a_tree`, NOT on Arm B finishing!
        scheduler
            .add_node(FrontierDagNode {
                node_id: "arm-a-step2".to_string(),
                wave_arm: "arm-a".to_string(),
                required_parent_tree_id: Some(arm_a_tree.clone()),
                parent_node_ids: Vec::new(),
                resources: vec![ResourceAccess::ImmutableSnapshot(arm_a_tree.clone())],
                lane: "verify".to_string(),
            })
            .expect("add a2");

        let batch1 = scheduler.next_ready_batch();
        assert_eq!(batch1, vec!["arm-a-step1", "arm-b-step1"]);

        // Arm A finishes and produces `arm_a_tree` while Arm B is STILL RUNNING.
        scheduler.complete_node("arm-a-step1", Some(arm_a_tree)).expect("complete a1");
        assert_eq!(scheduler.running_nodes(), vec!["arm-b-step1"]);

        // Barrier-free dispatch: arm-a-step2 starts immediately without waiting for arm-b-step1!
        let batch2 = scheduler.next_ready_batch();
        assert_eq!(batch2, vec!["arm-a-step2"]);

        scheduler.complete_node("arm-a-step2", None).expect("complete a2");
        scheduler.complete_node("arm-b-step1", Some(arm_b_tree)).expect("complete b1");
        assert!(scheduler.is_complete());
    }

    #[test]
    fn mutable_file_conflicts_preserved_and_invalid_snapshot_alias_rejected_fail_closed() {
        // Undeclared mutable path posing as an ImmutableTreeSnapshot MUST fail closed
        let err = ImmutableTreeSnapshot::new("/home/brittonr/repo/src/lib.rs").expect_err("must reject file path");
        assert!(matches!(err, ImmutableFrontierError::InvalidImmutableSnapshotAlias(_)));

        // Conservative conflict rules on mutable host files remain intact
        let write_a = ResourceAccess::MutableFileWrite("Cargo.lock".to_string());
        let read_a = ResourceAccess::MutableFileRead("Cargo.lock".to_string());
        let snap_a = ResourceAccess::ImmutableSnapshot(snap("tree-x"));
        assert!(resources_conflict(&write_a, &read_a));
        assert!(resources_conflict(&write_a, &write_a));
        assert!(!resources_conflict(&snap_a, &snap_a));
        assert!(!resources_conflict(&snap_a, &write_a));

        let mut scheduler = ReadyFrontierScheduler::new(Vec::new(), 4).expect("scheduler");
        scheduler
            .add_node(FrontierDagNode {
                node_id: "mut-writer".to_string(),
                wave_arm: "host".to_string(),
                required_parent_tree_id: None,
                parent_node_ids: Vec::new(),
                resources: vec![write_a],
                lane: "host-io".to_string(),
            })
            .expect("writer");
        scheduler
            .add_node(FrontierDagNode {
                node_id: "mut-reader".to_string(),
                wave_arm: "host".to_string(),
                required_parent_tree_id: None,
                parent_node_ids: Vec::new(),
                resources: vec![read_a],
                lane: "host-io".to_string(),
            })
            .expect("reader");

        // Only one of the conflicting mutable-file nodes is dispatched at a time
        let batch1 = scheduler.next_ready_batch();
        assert_eq!(batch1, vec!["mut-reader"]);
        assert_eq!(scheduler.next_ready_batch(), Vec::<String>::new());

        scheduler.complete_node("mut-reader", None).expect("complete reader");
        assert_eq!(scheduler.next_ready_batch(), vec!["mut-writer"]);
    }

    #[test]
    fn compiles_cairn_obligations_deterministically_and_requires_owner_readmission_on_diff() {
        let obl_replay = CairnObligationSpec {
            obligation_id: "w4.wasm.replay".to_string(),
            change_id: "derive-world-lattice-fabric".to_string(),
            requirement_ref: "r[derive.lattice.wasm_pack_recipe]".to_string(),
            operation_profile: "mantle.vcs.replay".to_string(),
            prerequisites: Vec::new(),
            required_capabilities: BTreeSet::from(["cas:read".to_string()]),
            input_digest: b3("replay-inputs"),
        };
        let obl_verify = CairnObligationSpec {
            obligation_id: "w4.cairn.verify".to_string(),
            change_id: "derive-world-lattice-fabric".to_string(),
            requirement_ref: "r[derive.lattice.approval_bypass]".to_string(),
            operation_profile: "cairn.verify_recipe".to_string(),
            prerequisites: vec!["w4.wasm.replay".to_string()],
            required_capabilities: BTreeSet::from(["cairn:verify".to_string()]),
            input_digest: b3("verify-inputs"),
        };

        let plan_a = compile_cairn_obligations_to_intent_plan(&[obl_verify.clone(), obl_replay.clone()])
            .expect("compile plan a");
        let plan_b = compile_cairn_obligations_to_intent_plan(&[obl_replay.clone(), obl_verify.clone()])
            .expect("compile plan b");

        // Canonical topological order & plan_id independent of input ordering
        assert_eq!(plan_a, plan_b);
        assert_eq!(plan_a.schema, WORKFLOW_INTENT_PLAN_SCHEMA);
        assert!(!plan_a.execution_grant);
        assert_eq!(plan_a.nodes[0].obligation_id, "w4.wasm.replay");
        assert_eq!(plan_a.nodes[1].obligation_id, "w4.cairn.verify");

        let identical = compare_intent_plans(&plan_a, &plan_b).expect("identical diff");
        assert!(!identical.owner_readmission_required);
        assert_eq!(identical.disposition, "identical_inert_plan");

        // Mutating an obligation OR adding one MUST trigger owner readmission
        let mut obl_verify_changed = obl_verify;
        obl_verify_changed.operation_profile = "noble.triple_kernel_check".to_string();
        let obl_extra = CairnObligationSpec {
            obligation_id: "w4.egglog.saturate".to_string(),
            change_id: "derive-world-lattice-fabric".to_string(),
            requirement_ref: "r[derive.lattice.typed_ops]".to_string(),
            operation_profile: "egglog.saturate".to_string(),
            prerequisites: vec!["w4.wasm.replay".to_string()],
            required_capabilities: BTreeSet::from(["egglog:pure".to_string()]),
            input_digest: b3("egglog-inputs"),
        };

        let proposed = compile_cairn_obligations_to_intent_plan(&[obl_replay, obl_verify_changed, obl_extra])
            .expect("compile proposed");
        let diff = compare_intent_plans(&plan_a, &proposed).expect("diff");
        assert!(diff.owner_readmission_required);
        assert_eq!(diff.disposition, "owner_readmission_required");
        assert_eq!(diff.added_obligations, vec!["w4.egglog.saturate"]);
        assert_eq!(diff.changed_obligations, vec!["w4.cairn.verify"]);
        assert!(diff.removed_obligations.is_empty());
    }

    #[test]
    fn rejects_cyclic_obligations_and_tampered_plans_fail_closed() {
        let a = CairnObligationSpec {
            obligation_id: "a".to_string(),
            change_id: "derive-world-lattice-fabric".to_string(),
            requirement_ref: "r[a]".to_string(),
            operation_profile: "mantle.vcs.replay".to_string(),
            prerequisites: vec!["b".to_string()],
            required_capabilities: BTreeSet::new(),
            input_digest: b3("a"),
        };
        let b = CairnObligationSpec {
            obligation_id: "b".to_string(),
            change_id: "derive-world-lattice-fabric".to_string(),
            requirement_ref: "r[b]".to_string(),
            operation_profile: "cairn.verify_recipe".to_string(),
            prerequisites: vec!["a".to_string()],
            required_capabilities: BTreeSet::new(),
            input_digest: b3("b"),
        };

        let cycle_err = compile_cairn_obligations_to_intent_plan(&[a, b]).expect_err("must reject cycle");
        assert!(matches!(cycle_err, ImmutableFrontierError::CycleDetected(_)));

        let valid = compile_cairn_obligations_to_intent_plan(&[CairnObligationSpec {
            obligation_id: "solo".to_string(),
            change_id: "derive-world-lattice-fabric".to_string(),
            requirement_ref: "r[solo]".to_string(),
            operation_profile: "pure-inet".to_string(),
            prerequisites: Vec::new(),
            required_capabilities: BTreeSet::new(),
            input_digest: b3("solo"),
        }])
        .expect("valid plan");

        let mut forged = valid.clone();
        forged.execution_grant = true;
        let err = compare_intent_plans(&valid, &forged).expect_err("must reject execution_grant = true");
        assert!(matches!(err, ImmutableFrontierError::ExecutionGrantForbidden));
    }
}
