//! Portable workflow import/export formats.
//!
//! The pure core converts between `Workflow` and a portable data model. Nickel
//! evaluation and filesystem access stay in shell helpers.

pub mod choregraph;
mod export;
mod import;
mod loader;
pub mod matrix;
mod nodes;
mod render;
mod triggers;
mod types;

pub use export::workflow_to_portable;
pub(crate) use import::admit_portable_workflow_from_file;
pub use import::portable_to_runtime_from_file_with_operation_pack_root;
pub use import::portable_to_workflow;
pub use import::portable_to_workflow_from_file;
pub(crate) use import::prepare_portable_workflow_from_value;
pub use loader::from_nickel_value;
pub use loader::load_workflow_nickel_file;
pub use matrix::PortableMatrixFanout;
pub use matrix::PortableMatrixItem;
pub use matrix::expand_matrix_fanouts;
pub use render::portable_to_nickel;
pub use render::try_portable_to_nickel;
pub use render::try_workflow_to_nickel;
pub use render::workflow_to_nickel;
pub use types::MAX_MARKDOWN_AGENT_PROMPT_BYTES;
pub use types::PortableConditionBranch;
pub use types::PortableEdge;
pub use types::PortableEnvVar;
pub use types::PortableNode;
pub use types::PortableNodeConfig;
pub use types::PortablePort;
pub use types::PortableSecretEnvVar;
pub use types::PortableSubworkflowInputMapping;
pub use types::PortableSubworkflowOutputMapping;
pub use types::PortableTrigger;
pub use types::PortableTriggerInputBinding;
pub use types::PortableWorkflow;
pub use types::PortableWorkflowMeta;
pub use types::WorkflowFormatError;
use types::default_timeout_secs;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_flow::ConditionBranch;
    use crate::control_flow::ConditionNodeConfig;
    use crate::control_flow::ConditionPredicate;
    use crate::engine::workflow::Workflow;
    use crate::engine::workflow::WorkflowTimestamp;

    #[test]
    fn condition_ne_and_in_predicates_round_trip_through_portable_json_and_nickel() {
        let mut workflow = Workflow::new("condition-predicates-round-trip", WorkflowTimestamp::epoch());
        let condition_id = workflow.add_condition_node("gate", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "not_pass".to_string(),
                    predicate: ConditionPredicate::StringNotEquals("PASS".to_string()),
                },
                ConditionBranch {
                    label: "retry_or_hold".to_string(),
                    predicate: ConditionPredicate::StringIn(vec!["RETRY".to_string(), "HOLD".to_string()]),
                },
                ConditionBranch {
                    label: "bugs_found".to_string(),
                    predicate: ConditionPredicate::JsonEquals {
                        pointer: "/bugs_found".to_string(),
                        expected: serde_json::json!(true),
                    },
                },
                ConditionBranch {
                    label: "verdict_pass".to_string(),
                    predicate: ConditionPredicate::JsonEquals {
                        pointer: "/verdict".to_string(),
                        expected: serde_json::json!("PASS"),
                    },
                },
                ConditionBranch {
                    label: "fallback".to_string(),
                    predicate: ConditionPredicate::Else,
                },
            ],
        });

        let portable = workflow_to_portable(&workflow);
        let config = portable
            .configs
            .iter()
            .find(|cfg| cfg.node_id == condition_id.0)
            .expect("condition config exported");
        assert_eq!(config.condition_branches[0].predicate, "ne:PASS");
        assert_eq!(config.condition_branches[1].predicate, "in:RETRY,HOLD");
        assert_eq!(config.condition_branches[2].predicate, "json_eq:/bugs_found=true");
        assert_eq!(config.condition_branches[3].predicate, "json_eq:/verdict=\"PASS\"");
        assert_eq!(config.condition_branches[4].predicate, "else");

        let json_round_trip: PortableWorkflow =
            serde_json::from_str(&serde_json::to_string(&portable).expect("portable serializes"))
                .expect("portable deserializes");
        let from_json = portable_to_workflow(json_round_trip).expect("portable JSON restores workflow");
        assert_eq!(from_json.node_config(condition_id), workflow.node_config(condition_id));

        let nickel_source = workflow_to_nickel(&workflow);
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let nickel_path = temp_dir.path().join("workflow.ncl");
        std::fs::write(&nickel_path, nickel_source).expect("write nickel workflow");
        let from_nickel = load_workflow_nickel_file(&nickel_path).expect("nickel workflow reloads");
        assert_eq!(from_nickel.node_config(condition_id), workflow.node_config(condition_id));
    }
}
