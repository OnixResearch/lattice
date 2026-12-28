//! Pure control-flow and subworkflow admission core.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;
use serde::Serialize;

use crate::value::Value;
use crate::value::ValueData;

const PREDICATE_ALWAYS: &str = "always";
const PREDICATE_ELSE: &str = "else";
const PREDICATE_EXISTS: &str = "exists";
const PREDICATE_EQ_PREFIX: &str = "eq:";
const PREDICATE_NE_PREFIX: &str = "ne:";
const PREDICATE_CONTAINS_PREFIX: &str = "contains:";
const PREDICATE_IN_PREFIX: &str = "in:";
const PREDICATE_GT_PREFIX: &str = "gt:";
const PREDICATE_JSON_EXISTS_PREFIX: &str = "json_exists:";
const PREDICATE_JSON_EQ_PREFIX: &str = "json_eq:";
const PREDICATE_BOOL_PREFIX: &str = "bool:";
const MERGE_OUTPUT_PORT_LABEL: &str = "merged";
const SUBWORKFLOW_DEFAULT_OUTPUT_PORT_LABEL: &str = "result";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionPredicate {
    Always,
    Else,
    Exists,
    StringEquals(String),
    StringNotEquals(String),
    StringContains(String),
    StringIn(Vec<String>),
    NumberGreaterThan(f64),
    JsonPointerExists(String),
    JsonEquals {
        pointer: String,
        expected: serde_json::Value,
    },
    BoolEquals(bool),
}

impl ConditionPredicate {
    #[must_use]
    pub fn canonical_text(&self) -> String {
        match self {
            Self::Always => PREDICATE_ALWAYS.to_string(),
            Self::Else => PREDICATE_ELSE.to_string(),
            Self::Exists => PREDICATE_EXISTS.to_string(),
            Self::StringEquals(value) => format!("{PREDICATE_EQ_PREFIX}{value}"),
            Self::StringNotEquals(value) => format!("{PREDICATE_NE_PREFIX}{value}"),
            Self::StringContains(value) => format!("{PREDICATE_CONTAINS_PREFIX}{value}"),
            Self::StringIn(items) => format!("{PREDICATE_IN_PREFIX}{}", items.join(",")),
            Self::NumberGreaterThan(value) => format!("{PREDICATE_GT_PREFIX}{value}"),
            Self::JsonPointerExists(value) => format!("{PREDICATE_JSON_EXISTS_PREFIX}{value}"),
            Self::JsonEquals { pointer, expected } => format!("{PREDICATE_JSON_EQ_PREFIX}{pointer}={expected}"),
            Self::BoolEquals(value) => format!("{PREDICATE_BOOL_PREFIX}{value}"),
        }
    }
}

impl fmt::Display for ConditionPredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_text())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionBranch {
    pub label: String,
    pub predicate: ConditionPredicate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionNodeConfig {
    pub branches: Vec<ConditionBranch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergePolicy {
    All,
    First,
    Last,
    Collect,
    Settled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeSkipBehavior {
    /// Every upstream branch must complete; any skipped predecessor blocks the merge.
    RequireAllBranches,
    /// Skipped conditional branches are allowed when at least one upstream branch completes
    /// and no predecessor fails or remains incomplete.
    AllowSkippedBranches,
    /// Every upstream branch must settle (`Completed`, `BranchSkipped`, or `Failed`),
    /// and the merge fires even when some or all predecessors were skipped or failed.
    AllowSettledBranches,
}

impl MergePolicy {
    #[must_use]
    pub const fn skip_behavior(self) -> MergeSkipBehavior {
        match self {
            Self::All => MergeSkipBehavior::RequireAllBranches,
            Self::First | Self::Last | Self::Collect => MergeSkipBehavior::AllowSkippedBranches,
            Self::Settled => MergeSkipBehavior::AllowSettledBranches,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergePredecessorState {
    Completed,
    BranchSkipped,
    Failed,
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergePredecessorAdmission {
    Ready,
    BlockedBySkippedBranches,
    BlockedByFailureOrIncomplete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeNodeConfig {
    pub policy: MergePolicy,
    pub required_inputs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubworkflowInputMapping {
    pub parent_input: String,
    pub child_input: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubworkflowOutputMapping {
    pub child_output: String,
    pub parent_output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubworkflowNodeConfig {
    pub workflow_name: String,
    pub input_mappings: Vec<SubworkflowInputMapping>,
    pub output_mappings: Vec<SubworkflowOutputMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlFlowError {
    EmptyBranchLabel,
    DuplicateBranchLabel(String),
    InvalidPredicate(String),
    EmptyMergeInput,
    DuplicateMergeInput(String),
    MissingMergeInput(String),
    EmptySubworkflowName,
    MissingSubworkflow(String),
    RecursiveSubworkflow(String),
    InvalidMapping(String),
}

impl std::fmt::Display for ControlFlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyBranchLabel => write!(f, "condition branch label is empty"),
            Self::DuplicateBranchLabel(label) => write!(f, "duplicate condition branch label: {label}"),
            Self::InvalidPredicate(predicate) => write!(f, "invalid condition predicate: {predicate}"),
            Self::EmptyMergeInput => write!(f, "merge input label is empty"),
            Self::DuplicateMergeInput(input) => write!(f, "duplicate merge input label: {input}"),
            Self::MissingMergeInput(input) => write!(f, "merge input is not ready: {input}"),
            Self::EmptySubworkflowName => write!(f, "subworkflow name is empty"),
            Self::MissingSubworkflow(name) => write!(f, "missing subworkflow reference: {name}"),
            Self::RecursiveSubworkflow(name) => write!(f, "recursive subworkflow reference: {name}"),
            Self::InvalidMapping(message) => write!(f, "invalid subworkflow mapping: {message}"),
        }
    }
}

impl std::error::Error for ControlFlowError {}

#[derive(Debug, Clone)]
pub struct MergeInputValue {
    pub label: String,
    pub sequence: u64,
    pub value: Value,
}

#[derive(Debug, Clone)]
pub struct MergeDecision {
    pub ready: bool,
    pub selected: Vec<MergeInputValue>,
    pub missing_inputs: Vec<String>,
}

// r[impl n8nclone.workflow_execution.control_flow.condition]
pub fn parse_condition_predicate(input: &str) -> Result<ConditionPredicate, ControlFlowError> {
    let trimmed = input.trim();
    if trimmed == PREDICATE_ALWAYS {
        return Ok(ConditionPredicate::Always);
    }
    if trimmed == PREDICATE_ELSE {
        return Ok(ConditionPredicate::Else);
    }
    if trimmed == PREDICATE_EXISTS {
        return Ok(ConditionPredicate::Exists);
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_EQ_PREFIX) {
        return Ok(ConditionPredicate::StringEquals(value.to_string()));
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_NE_PREFIX) {
        return Ok(ConditionPredicate::StringNotEquals(value.to_string()));
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_CONTAINS_PREFIX) {
        return Ok(ConditionPredicate::StringContains(value.to_string()));
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_IN_PREFIX) {
        if value.is_empty() {
            return Err(ControlFlowError::InvalidPredicate(input.to_string()));
        }
        let mut items = Vec::new();
        for part in value.split(',') {
            let item = part.trim();
            if item.is_empty() {
                return Err(ControlFlowError::InvalidPredicate(input.to_string()));
            }
            items.push(item.to_string());
        }
        return Ok(ConditionPredicate::StringIn(items));
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_GT_PREFIX) {
        return value
            .parse::<f64>()
            .map(ConditionPredicate::NumberGreaterThan)
            .map_err(|_| ControlFlowError::InvalidPredicate(input.to_string()));
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_JSON_EXISTS_PREFIX) {
        return Ok(ConditionPredicate::JsonPointerExists(value.to_string()));
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_JSON_EQ_PREFIX) {
        return parse_json_equals_predicate(value, input);
    }
    if let Some(value) = trimmed.strip_prefix(PREDICATE_BOOL_PREFIX) {
        return match value {
            "true" => Ok(ConditionPredicate::BoolEquals(true)),
            "false" => Ok(ConditionPredicate::BoolEquals(false)),
            _ => Err(ControlFlowError::InvalidPredicate(input.to_string())),
        };
    }
    Err(ControlFlowError::InvalidPredicate(input.to_string()))
}

fn parse_json_equals_predicate(raw_body: &str, original_input: &str) -> Result<ConditionPredicate, ControlFlowError> {
    let Some((pointer, raw_expected)) = raw_body.split_once('=') else {
        return Err(ControlFlowError::InvalidPredicate(original_input.to_string()));
    };
    if !valid_json_pointer(pointer) {
        return Err(ControlFlowError::InvalidPredicate(original_input.to_string()));
    }
    let expected: serde_json::Value = serde_json::from_str(raw_expected)
        .map_err(|_| ControlFlowError::InvalidPredicate(original_input.to_string()))?;
    Ok(ConditionPredicate::JsonEquals {
        pointer: pointer.to_string(),
        expected,
    })
}

// r[impl n8nclone.workflow_execution.control_flow.condition]
pub fn evaluate_condition(config: &ConditionNodeConfig, value: Option<&Value>) -> Vec<String> {
    let mut matched = Vec::new();
    let mut else_label: Option<&str> = None;
    for branch in &config.branches {
        if matches!(branch.predicate, ConditionPredicate::Else) {
            if else_label.is_none() {
                else_label = Some(branch.label.as_str());
            }
        } else if predicate_matches(&branch.predicate, value) {
            matched.push(branch.label.clone());
        }
    }
    if matched.is_empty() {
        if let Some(label) = else_label {
            matched.push(label.to_string());
        }
    }
    matched
}

fn predicate_matches(predicate: &ConditionPredicate, value: Option<&Value>) -> bool {
    match predicate {
        ConditionPredicate::Always => true,
        ConditionPredicate::Else => false,
        ConditionPredicate::Exists => value.is_some(),
        ConditionPredicate::StringEquals(expected) => {
            value.and_then(value_as_string).is_some_and(|value| value == *expected)
        }
        ConditionPredicate::StringNotEquals(expected) => {
            value.and_then(value_as_string).is_some_and(|value| value != *expected)
        }
        ConditionPredicate::StringContains(needle) => {
            value.and_then(value_as_string).is_some_and(|value| value.contains(needle))
        }
        ConditionPredicate::StringIn(allowed) => {
            value.and_then(value_as_string).is_some_and(|value| allowed.iter().any(|item| item == &value))
        }
        ConditionPredicate::NumberGreaterThan(threshold) => {
            value.and_then(value_as_number).is_some_and(|value| value > *threshold)
        }
        ConditionPredicate::JsonPointerExists(pointer) => {
            value.and_then(value_as_json).is_some_and(|value| value.pointer(pointer).is_some())
        }
        ConditionPredicate::JsonEquals { pointer, expected } => {
            value.and_then(value_as_parsed_json).is_some_and(|doc| doc.pointer(pointer) == Some(expected))
        }
        ConditionPredicate::BoolEquals(expected) => value.and_then(value_as_bool) == Some(*expected),
    }
}

fn value_as_string(value: &Value) -> Option<String> {
    match &value.data {
        ValueData::String(value) => Some(value.clone()),
        ValueData::Json(value) => value.as_str().map(ToOwned::to_owned),
        _ => None,
    }
}

fn value_as_number(value: &Value) -> Option<f64> {
    match &value.data {
        ValueData::Json(value) => value.as_f64(),
        ValueData::String(value) => value.parse::<f64>().ok(),
        _ => None,
    }
}

fn value_as_json(value: &Value) -> Option<&serde_json::Value> {
    match &value.data {
        ValueData::Json(value) => Some(value),
        _ => None,
    }
}

fn value_as_parsed_json(value: &Value) -> Option<Cow<'_, serde_json::Value>> {
    match &value.data {
        ValueData::Json(doc) => Some(Cow::Borrowed(doc)),
        ValueData::String(raw) => serde_json::from_str::<serde_json::Value>(raw).ok().map(Cow::Owned),
        ValueData::Bytes(_) | ValueData::Image(_) | ValueData::ExitCode(_) | ValueData::Error { .. } => None,
    }
}

fn value_as_bool(value: &Value) -> Option<bool> {
    match &value.data {
        ValueData::Json(value) => value.as_bool(),
        ValueData::String(value) => match value.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

// r[impl n8nclone.workflow_validation.control_flow]
pub fn validate_condition_config(config: &ConditionNodeConfig) -> Result<(), ControlFlowError> {
    let mut seen = BTreeSet::new();
    let else_count =
        config.branches.iter().filter(|branch| matches!(branch.predicate, ConditionPredicate::Else)).count();
    if else_count > 1 {
        return Err(ControlFlowError::InvalidPredicate("else predicate may appear at most once".to_string()));
    }
    let last_idx = config.branches.len().saturating_sub(1);
    for (idx, branch) in config.branches.iter().enumerate() {
        if branch.label.trim().is_empty() {
            return Err(ControlFlowError::EmptyBranchLabel);
        }
        if !seen.insert(branch.label.clone()) {
            return Err(ControlFlowError::DuplicateBranchLabel(branch.label.clone()));
        }
        match &branch.predicate {
            ConditionPredicate::Else => {
                if idx != last_idx {
                    return Err(ControlFlowError::InvalidPredicate(
                        "else predicate must be the final condition branch".to_string(),
                    ));
                }
            }
            ConditionPredicate::Always
            | ConditionPredicate::Exists
            | ConditionPredicate::StringEquals(_)
            | ConditionPredicate::StringNotEquals(_)
            | ConditionPredicate::StringContains(_)
            | ConditionPredicate::BoolEquals(_) => {}
            ConditionPredicate::StringIn(items) => {
                if items.is_empty() || items.iter().any(|item| item.trim().is_empty() || item.contains(',')) {
                    return Err(ControlFlowError::InvalidPredicate(
                        "in predicate requires non-empty comma-free items".to_string(),
                    ));
                }
            }
            ConditionPredicate::NumberGreaterThan(value) => {
                if !value.is_finite() {
                    return Err(ControlFlowError::InvalidPredicate("numeric threshold must be finite".to_string()));
                }
            }
            ConditionPredicate::JsonPointerExists(pointer) => {
                if !valid_json_pointer(pointer) {
                    return Err(ControlFlowError::InvalidPredicate(format!("invalid JSON pointer: {pointer}")));
                }
            }
            ConditionPredicate::JsonEquals { pointer, expected: _ } => {
                if !valid_json_pointer(pointer) || pointer.contains('=') {
                    return Err(ControlFlowError::InvalidPredicate(format!(
                        "invalid JSON pointer for json_eq (must be valid RFC 6901 pointer without '='): {pointer}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn valid_json_pointer(pointer: &str) -> bool {
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return false;
    }
    let mut bytes = pointer.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return false;
        }
    }
    true
}

// r[impl n8nclone.workflow_execution.control_flow.merge]
pub fn merge_decision(
    config: &MergeNodeConfig,
    available_inputs: Vec<MergeInputValue>,
) -> Result<MergeDecision, ControlFlowError> {
    validate_merge_config(config)?;
    let available_by_label =
        available_inputs.into_iter().map(|input| (input.label.clone(), input)).collect::<HashMap<_, _>>();
    let missing_inputs = config
        .required_inputs
        .iter()
        .filter(|label| !available_by_label.contains_key(*label))
        .cloned()
        .collect::<Vec<_>>();
    if config.policy == MergePolicy::All && !missing_inputs.is_empty() {
        return Ok(MergeDecision {
            ready: false,
            selected: Vec::new(),
            missing_inputs,
        });
    }
    let mut available = available_by_label.into_values().collect::<Vec<_>>();
    available.sort_by_key(|input| input.sequence);
    let selected = match config.policy {
        MergePolicy::All | MergePolicy::Collect => available,
        MergePolicy::First | MergePolicy::Settled => available.into_iter().take(1).collect(),
        MergePolicy::Last => available.into_iter().rev().take(1).collect(),
    };
    let ready = match config.policy {
        MergePolicy::Settled => true,
        MergePolicy::All | MergePolicy::First | MergePolicy::Last | MergePolicy::Collect => !selected.is_empty(),
    };
    Ok(MergeDecision {
        ready,
        selected,
        missing_inputs,
    })
}

// r[impl n8nclone.workflow_execution.control_flow.merge]
#[must_use]
pub fn evaluate_merge_predecessors(
    policy: MergePolicy,
    predecessors: &[MergePredecessorState],
) -> MergePredecessorAdmission {
    let mut completed_count = 0usize;
    let mut branch_skipped_count = 0usize;
    let mut failed_count = 0usize;
    for state in predecessors {
        match state {
            MergePredecessorState::Completed => {
                completed_count = completed_count.saturating_add(1);
            }
            MergePredecessorState::BranchSkipped => {
                branch_skipped_count = branch_skipped_count.saturating_add(1);
            }
            MergePredecessorState::Failed => {
                failed_count = failed_count.saturating_add(1);
            }
            MergePredecessorState::Incomplete => {
                return MergePredecessorAdmission::BlockedByFailureOrIncomplete;
            }
        }
    }
    match policy.skip_behavior() {
        MergeSkipBehavior::RequireAllBranches => {
            if failed_count > 0 {
                MergePredecessorAdmission::BlockedByFailureOrIncomplete
            } else if branch_skipped_count == 0 {
                MergePredecessorAdmission::Ready
            } else {
                MergePredecessorAdmission::BlockedBySkippedBranches
            }
        }
        MergeSkipBehavior::AllowSkippedBranches => {
            if failed_count > 0 {
                MergePredecessorAdmission::BlockedByFailureOrIncomplete
            } else if branch_skipped_count == 0 || completed_count > 0 {
                MergePredecessorAdmission::Ready
            } else {
                MergePredecessorAdmission::BlockedBySkippedBranches
            }
        }
        MergeSkipBehavior::AllowSettledBranches => MergePredecessorAdmission::Ready,
    }
}

// r[impl n8nclone.workflow_validation.control_flow]
pub fn validate_merge_config(config: &MergeNodeConfig) -> Result<(), ControlFlowError> {
    let mut seen = BTreeSet::new();
    for input in &config.required_inputs {
        if input.trim().is_empty() {
            return Err(ControlFlowError::EmptyMergeInput);
        }
        if !seen.insert(input.clone()) {
            return Err(ControlFlowError::DuplicateMergeInput(input.clone()));
        }
    }
    Ok(())
}

// r[impl n8nclone.workflow_execution.subworkflows.invocation]
pub fn validate_subworkflow_admission(
    config: &SubworkflowNodeConfig,
    ancestry: &[String],
) -> Result<(), ControlFlowError> {
    validate_subworkflow_config(config)?;
    if ancestry.iter().any(|name| name == &config.workflow_name) {
        return Err(ControlFlowError::RecursiveSubworkflow(config.workflow_name.clone()));
    }
    Ok(())
}

// r[impl n8nclone.workflow_validation.subworkflows]
pub fn validate_subworkflow_reference(
    config: &SubworkflowNodeConfig,
    available_workflows: &[String],
    ancestry: &[String],
) -> Result<(), ControlFlowError> {
    validate_subworkflow_admission(config, ancestry)?;
    if !available_workflows.iter().any(|name| name == &config.workflow_name) {
        return Err(ControlFlowError::MissingSubworkflow(config.workflow_name.clone()));
    }
    Ok(())
}

// r[impl n8nclone.workflow_validation.subworkflows]
pub fn validate_subworkflow_config(config: &SubworkflowNodeConfig) -> Result<(), ControlFlowError> {
    if config.workflow_name.trim().is_empty() {
        return Err(ControlFlowError::EmptySubworkflowName);
    }
    for mapping in &config.input_mappings {
        if mapping.parent_input.trim().is_empty() || mapping.child_input.trim().is_empty() {
            return Err(ControlFlowError::InvalidMapping("input mapping contains an empty endpoint".to_string()));
        }
    }
    for mapping in &config.output_mappings {
        if mapping.parent_output.trim().is_empty() || mapping.child_output.trim().is_empty() {
            return Err(ControlFlowError::InvalidMapping("output mapping contains an empty endpoint".to_string()));
        }
    }
    Ok(())
}

pub fn merge_output_port_label() -> &'static str {
    MERGE_OUTPUT_PORT_LABEL
}

pub fn subworkflow_default_output_port_label() -> &'static str {
    SUBWORKFLOW_DEFAULT_OUTPUT_PORT_LABEL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_predecessors_allow_skipped_conditional_branches_for_first_last_and_collect() {
        for policy in [MergePolicy::First, MergePolicy::Last, MergePolicy::Collect] {
            assert_eq!(policy.skip_behavior(), MergeSkipBehavior::AllowSkippedBranches);
            assert_eq!(
                evaluate_merge_predecessors(policy, &[
                    MergePredecessorState::Completed,
                    MergePredecessorState::BranchSkipped,
                ]),
                MergePredecessorAdmission::Ready
            );
            assert_eq!(
                evaluate_merge_predecessors(policy, &[
                    MergePredecessorState::BranchSkipped,
                    MergePredecessorState::Completed,
                ]),
                MergePredecessorAdmission::Ready
            );
            assert_eq!(
                evaluate_merge_predecessors(policy, &[
                    MergePredecessorState::BranchSkipped,
                    MergePredecessorState::BranchSkipped,
                ]),
                MergePredecessorAdmission::BlockedBySkippedBranches
            );
            assert_eq!(
                evaluate_merge_predecessors(policy, &[
                    MergePredecessorState::Failed,
                    MergePredecessorState::BranchSkipped,
                ]),
                MergePredecessorAdmission::BlockedByFailureOrIncomplete
            );
            assert_eq!(
                evaluate_merge_predecessors(
                    policy,
                    &[MergePredecessorState::Completed, MergePredecessorState::Failed,]
                ),
                MergePredecessorAdmission::BlockedByFailureOrIncomplete
            );
            assert_eq!(
                evaluate_merge_predecessors(policy, &[
                    MergePredecessorState::Completed,
                    MergePredecessorState::Incomplete,
                ]),
                MergePredecessorAdmission::BlockedByFailureOrIncomplete
            );
        }
    }

    #[test]
    fn merge_all_requires_all_upstream_branches_to_complete() {
        assert_eq!(MergePolicy::All.skip_behavior(), MergeSkipBehavior::RequireAllBranches);
        assert_eq!(
            evaluate_merge_predecessors(MergePolicy::All, &[
                MergePredecessorState::Completed,
                MergePredecessorState::Completed,
            ]),
            MergePredecessorAdmission::Ready
        );
        assert_eq!(
            evaluate_merge_predecessors(MergePolicy::All, &[
                MergePredecessorState::Completed,
                MergePredecessorState::BranchSkipped,
            ]),
            MergePredecessorAdmission::BlockedBySkippedBranches
        );
        assert_eq!(
            evaluate_merge_predecessors(MergePolicy::All, &[
                MergePredecessorState::Completed,
                MergePredecessorState::Failed,
            ]),
            MergePredecessorAdmission::BlockedByFailureOrIncomplete
        );
    }

    #[test]
    fn merge_settled_fires_once_all_predecessors_settle_and_blocks_on_incomplete() {
        assert_eq!(MergePolicy::Settled.skip_behavior(), MergeSkipBehavior::AllowSettledBranches);
        for settled_cases in [
            vec![MergePredecessorState::Completed, MergePredecessorState::Completed],
            vec![MergePredecessorState::Completed, MergePredecessorState::Failed],
            vec![MergePredecessorState::Failed, MergePredecessorState::BranchSkipped],
            vec![MergePredecessorState::Failed, MergePredecessorState::Failed],
            vec![
                MergePredecessorState::BranchSkipped,
                MergePredecessorState::BranchSkipped,
            ],
            vec![MergePredecessorState::Failed],
        ] {
            assert_eq!(
                evaluate_merge_predecessors(MergePolicy::Settled, &settled_cases),
                MergePredecessorAdmission::Ready,
                "expected MergePolicy::Settled ready for {settled_cases:?}"
            );
        }
        for incomplete_cases in [
            vec![MergePredecessorState::Completed, MergePredecessorState::Incomplete],
            vec![MergePredecessorState::Failed, MergePredecessorState::Incomplete],
            vec![MergePredecessorState::BranchSkipped, MergePredecessorState::Incomplete],
            vec![MergePredecessorState::Incomplete],
        ] {
            assert_eq!(
                evaluate_merge_predecessors(MergePolicy::Settled, &incomplete_cases),
                MergePredecessorAdmission::BlockedByFailureOrIncomplete,
                "expected MergePolicy::Settled blocked for {incomplete_cases:?}"
            );
        }

        let cfg = MergeNodeConfig {
            policy: MergePolicy::Settled,
            required_inputs: vec!["left".to_string(), "right".to_string()],
        };
        let empty = merge_decision(&cfg, Vec::new()).expect("settled empty decision");
        assert!(empty.ready);
        assert!(empty.selected.is_empty());

        let one = merge_decision(&cfg, vec![MergeInputValue {
            label: "right".to_string(),
            sequence: 1,
            value: Value::from_string("ACTIVE".to_string()),
        }])
        .expect("settled single active decision");
        assert!(one.ready);
        assert_eq!(one.selected.len(), 1);
        assert_eq!(one.selected[0].label, "right");

        let serialized = serde_json::to_string(&MergePolicy::Settled).expect("serialize settled");
        assert_eq!(serialized, "\"settled\"");
        let parsed: MergePolicy = serde_json::from_str(&serialized).expect("deserialize settled");
        assert_eq!(parsed, MergePolicy::Settled);
    }

    #[test]
    fn condition_predicate_parse_and_canonical_text_round_trip() {
        let cases = [
            ("always", ConditionPredicate::Always, "always"),
            ("else", ConditionPredicate::Else, "else"),
            ("exists", ConditionPredicate::Exists, "exists"),
            ("eq:PASS", ConditionPredicate::StringEquals("PASS".to_string()), "eq:PASS"),
            ("ne:PASS", ConditionPredicate::StringNotEquals("PASS".to_string()), "ne:PASS"),
            ("contains:err", ConditionPredicate::StringContains("err".to_string()), "contains:err"),
            (
                "in:PASS,RETRY,WARN",
                ConditionPredicate::StringIn(vec!["PASS".to_string(), "RETRY".to_string(), "WARN".to_string()]),
                "in:PASS,RETRY,WARN",
            ),
            (
                " in: alpha , beta ",
                ConditionPredicate::StringIn(vec!["alpha".to_string(), "beta".to_string()]),
                "in:alpha,beta",
            ),
            ("gt:3.5", ConditionPredicate::NumberGreaterThan(3.5), "gt:3.5"),
            (
                "json_exists:/status/code",
                ConditionPredicate::JsonPointerExists("/status/code".to_string()),
                "json_exists:/status/code",
            ),
            (
                "json_eq:/bugs_found=true",
                ConditionPredicate::JsonEquals {
                    pointer: "/bugs_found".to_string(),
                    expected: serde_json::json!(true),
                },
                "json_eq:/bugs_found=true",
            ),
            (
                "json_eq:/status/code=200",
                ConditionPredicate::JsonEquals {
                    pointer: "/status/code".to_string(),
                    expected: serde_json::json!(200),
                },
                "json_eq:/status/code=200",
            ),
            (
                "json_eq:/expr=\"a=b\"",
                ConditionPredicate::JsonEquals {
                    pointer: "/expr".to_string(),
                    expected: serde_json::json!("a=b"),
                },
                "json_eq:/expr=\"a=b\"",
            ),
            (
                "json_eq:=null",
                ConditionPredicate::JsonEquals {
                    pointer: String::new(),
                    expected: serde_json::Value::Null,
                },
                "json_eq:=null",
            ),
            (
                "json_eq:/a~1b/c~0d={\"k\":1}",
                ConditionPredicate::JsonEquals {
                    pointer: "/a~1b/c~0d".to_string(),
                    expected: serde_json::json!({"k": 1}),
                },
                "json_eq:/a~1b/c~0d={\"k\":1}",
            ),
            ("bool:true", ConditionPredicate::BoolEquals(true), "bool:true"),
            ("bool:false", ConditionPredicate::BoolEquals(false), "bool:false"),
        ];

        for (raw, expected, canonical) in cases {
            let parsed = parse_condition_predicate(raw).expect("valid predicate parses");
            assert_eq!(parsed, expected);
            assert_eq!(parsed.canonical_text(), canonical);
            assert_eq!(parsed.to_string(), canonical);
            assert_eq!(parse_condition_predicate(&parsed.canonical_text()), Ok(expected.clone()));
            let serialized = serde_json::to_string(&parsed).expect("predicate serializes");
            let deserialized: ConditionPredicate = serde_json::from_str(&serialized).expect("predicate deserializes");
            assert_eq!(deserialized, expected);
        }
    }

    #[test]
    fn string_not_equals_and_string_in_match_only_matching_strings() {
        let config = ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "not_ok".to_string(),
                    predicate: parse_condition_predicate("ne:OK").expect("ne parses"),
                },
                ConditionBranch {
                    label: "terminal".to_string(),
                    predicate: parse_condition_predicate("in:FAIL,ABORT,HOLD").expect("in parses"),
                },
            ],
        };
        assert_eq!(validate_condition_config(&config), Ok(()));

        let ok_str = Value::from_string("OK".to_string());
        let fail_str = Value::from_string("FAIL".to_string());
        let retry_str = Value::from_string("RETRY".to_string());
        let json_str = Value::from_json(serde_json::json!("HOLD"));
        let json_num = Value::from_json(serde_json::json!(42));
        let json_bool = Value::from_json(serde_json::json!(false));

        assert_eq!(evaluate_condition(&config, Some(&ok_str)), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, Some(&fail_str)), vec!["not_ok", "terminal"]);
        assert_eq!(evaluate_condition(&config, Some(&retry_str)), vec!["not_ok"]);
        assert_eq!(evaluate_condition(&config, Some(&json_str)), vec!["not_ok", "terminal"]);
        assert_eq!(evaluate_condition(&config, None), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, Some(&json_num)), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, Some(&json_bool)), Vec::<String>::new());
    }

    #[test]
    fn string_in_rejects_empty_list_or_empty_items_on_parse_and_validation() {
        for invalid in ["in:", "in:   ", "in:,", "in:a,", "in:,b", "in:a,,b", "in:a, ,b"] {
            assert_eq!(
                parse_condition_predicate(invalid),
                Err(ControlFlowError::InvalidPredicate(invalid.to_string())),
                "expected invalid predicate for {invalid:?}"
            );
        }

        for invalid_items in [
            Vec::new(),
            vec![String::new()],
            vec!["  ".to_string()],
            vec!["ok".to_string(), String::new()],
            vec!["a,b".to_string()],
        ] {
            let config = ConditionNodeConfig {
                branches: vec![ConditionBranch {
                    label: "bad".to_string(),
                    predicate: ConditionPredicate::StringIn(invalid_items),
                }],
            };
            assert!(matches!(validate_condition_config(&config), Err(ControlFlowError::InvalidPredicate(_))));
        }
    }

    #[test]
    fn json_equals_matches_json_and_json_strings_and_resists_string_forgery() {
        let config = ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "has_bugs".to_string(),
                    predicate: parse_condition_predicate("json_eq:/bugs_found=true").expect("json_eq true parses"),
                },
                ConditionBranch {
                    label: "clean".to_string(),
                    predicate: parse_condition_predicate("json_eq:/bugs_found=false").expect("json_eq false parses"),
                },
                ConditionBranch {
                    label: "ok_code".to_string(),
                    predicate: parse_condition_predicate("json_eq:/status/code=200").expect("json_eq nested parses"),
                },
                ConditionBranch {
                    label: "verdict_pass".to_string(),
                    predicate: parse_condition_predicate("json_eq:/verdict=\"PASS\"").expect("json_eq string parses"),
                },
            ],
        };
        assert_eq!(validate_condition_config(&config), Ok(()));

        // Forgery resistance: a JSON string field embeds `"bugs_found":true`, while `/bugs_found`
        // is actually `false`. Substring predicates would be fooled; `json_eq:` must route only to
        // `clean`.
        let forged_stdout = Value::from_string(
            "{\"bugs_found\":false,\"path\":\"/tmp/\\\"bugs_found\\\":true/report.json\",\"note\":\"\\\"bugs_found\\\":true\"}\n"
                .to_string(),
        );
        assert_eq!(evaluate_condition(&config, Some(&forged_stdout)), vec!["clean"]);

        // Positive matches on both ValueData::Json and ValueData::String.
        let json_val = Value::from_json(serde_json::json!({
            "bugs_found": true,
            "status": { "code": 200 },
            "verdict": "PASS"
        }));
        assert_eq!(evaluate_condition(&config, Some(&json_val)), vec!["has_bugs", "ok_code", "verdict_pass"]);

        let string_val = Value::from_string(
            r#"  { "bugs_found": true, "status": { "code": 200 }, "verdict": "PASS" }  "#.to_string(),
        );
        assert_eq!(evaluate_condition(&config, Some(&string_val)), vec!["has_bugs", "ok_code", "verdict_pass"]);

        // Type strictness: string "true" != bool true, string "200" != number 200.
        let wrong_types = Value::from_json(serde_json::json!({
            "bugs_found": "true",
            "status": { "code": "200" },
            "verdict": 1
        }));
        assert_eq!(evaluate_condition(&config, Some(&wrong_types)), Vec::<String>::new());

        // Negative cases: missing pointer, non-JSON string, non-JSON ValueData, None.
        let missing_field = Value::from_json(serde_json::json!({"other": true}));
        let plain_string = Value::from_string("\"bugs_found\":true".to_string());
        let exit_code = Value::from_exit_code(0);
        let raw_bytes = Value::from_bytes(b"{\"bugs_found\":true}".to_vec());
        assert_eq!(evaluate_condition(&config, Some(&missing_field)), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, Some(&plain_string)), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, Some(&exit_code)), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, Some(&raw_bytes)), Vec::<String>::new());
        assert_eq!(evaluate_condition(&config, None), Vec::<String>::new());
    }

    #[test]
    fn json_equals_rejects_malformed_pointer_or_json_literal() {
        for invalid in [
            "json_eq:",
            "json_eq:/bugs_found",
            "json_eq:/bugs_found=",
            "json_eq:/bugs_found=not_json",
            "json_eq:/bugs_found=PASS",
            "json_eq:relative=true",
            "json_eq:/bad~2=true",
            "json_eq:/bad~=true",
            "json_eq: /bugs_found=true",
        ] {
            assert_eq!(
                parse_condition_predicate(invalid),
                Err(ControlFlowError::InvalidPredicate(invalid.to_string())),
                "expected invalid predicate for {invalid:?}"
            );
        }

        for invalid_pointer in ["relative", "/bad~2", "/bad~", "/a=b", "/foo/bar=1"] {
            let config = ConditionNodeConfig {
                branches: vec![ConditionBranch {
                    label: "bad".to_string(),
                    predicate: ConditionPredicate::JsonEquals {
                        pointer: invalid_pointer.to_string(),
                        expected: serde_json::json!(true),
                    },
                }],
            };
            assert!(matches!(validate_condition_config(&config), Err(ControlFlowError::InvalidPredicate(_))));
        }

        // `JsonPointerExists` does not use `=` as a delimiter, so `/a=b` stays valid there.
        let exists_config = ConditionNodeConfig {
            branches: vec![ConditionBranch {
                label: "exists_eq_key".to_string(),
                predicate: ConditionPredicate::JsonPointerExists("/a=b".to_string()),
            }],
        };
        assert_eq!(validate_condition_config(&exists_config), Ok(()));

        // Valid `JsonEquals` pointers guarantee exact `canonical_text` -> `parse_condition_predicate`
        // roundtrip.
        for valid in [
            ConditionPredicate::JsonEquals {
                pointer: "/bugs_found".to_string(),
                expected: serde_json::json!(false),
            },
            ConditionPredicate::JsonEquals {
                pointer: "/status/msg".to_string(),
                expected: serde_json::json!("a=b"),
            },
            ConditionPredicate::JsonEquals {
                pointer: String::new(),
                expected: serde_json::json!({"ok": true}),
            },
        ] {
            let config = ConditionNodeConfig {
                branches: vec![ConditionBranch {
                    label: "ok".to_string(),
                    predicate: valid.clone(),
                }],
            };
            assert_eq!(validate_condition_config(&config), Ok(()));
            assert_eq!(parse_condition_predicate(&valid.canonical_text()), Ok(valid));
        }
    }

    #[test]
    fn else_predicate_matches_fail_closed_iff_no_earlier_branch_matched() {
        let config = ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "pass".to_string(),
                    predicate: parse_condition_predicate("json_eq:/passed=true").expect("json_eq parses"),
                },
                ConditionBranch {
                    label: "fail".to_string(),
                    predicate: parse_condition_predicate("else").expect("else parses"),
                },
            ],
        };
        assert_eq!(validate_condition_config(&config), Ok(()));

        // Explicit pass routes ONLY to `pass`, never `fail`.
        let passed_true = Value::from_string("{\"passed\":true}\n".to_string());
        assert_eq!(evaluate_condition(&config, Some(&passed_true)), vec!["pass"]);
        let passed_true_json = Value::from_json(serde_json::json!({"passed": true}));
        assert_eq!(evaluate_condition(&config, Some(&passed_true_json)), vec!["pass"]);

        // Explicit false routes to `fail`.
        let passed_false = Value::from_string("{\"passed\":false}\n".to_string());
        assert_eq!(evaluate_condition(&config, Some(&passed_false)), vec!["fail"]);

        // Malformed / non-JSON noise / empty / missing / None ALL fail closed to `fail`.
        let noise = Value::from_string("WARNING: noise\n".to_string());
        let empty = Value::from_string(String::new());
        let missing_field = Value::from_json(serde_json::json!({"other": true}));
        let wrong_type = Value::from_json(serde_json::json!({"passed": "true"}));
        assert_eq!(evaluate_condition(&config, Some(&noise)), vec!["fail"]);
        assert_eq!(evaluate_condition(&config, Some(&empty)), vec!["fail"]);
        assert_eq!(evaluate_condition(&config, Some(&missing_field)), vec!["fail"]);
        assert_eq!(evaluate_condition(&config, Some(&wrong_type)), vec!["fail"]);
        assert_eq!(evaluate_condition(&config, None), vec!["fail"]);

        // Non-final `else` must fail validation.
        let non_final = ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "fallback".to_string(),
                    predicate: ConditionPredicate::Else,
                },
                ConditionBranch {
                    label: "pass".to_string(),
                    predicate: ConditionPredicate::BoolEquals(true),
                },
            ],
        };
        assert!(matches!(validate_condition_config(&non_final), Err(ControlFlowError::InvalidPredicate(_))));

        // Duplicate `else` must fail validation.
        let duplicate_else = ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "pass".to_string(),
                    predicate: ConditionPredicate::BoolEquals(true),
                },
                ConditionBranch {
                    label: "fail_a".to_string(),
                    predicate: ConditionPredicate::Else,
                },
                ConditionBranch {
                    label: "fail_b".to_string(),
                    predicate: ConditionPredicate::Else,
                },
            ],
        };
        assert!(matches!(validate_condition_config(&duplicate_else), Err(ControlFlowError::InvalidPredicate(_))));
    }
}
