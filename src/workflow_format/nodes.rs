//! Pure conversion from `PortableNodeConfig` into runtime `NodeConfig`, runner settings, and
//! credentials.

use std::collections::HashMap;

use super::types::MAX_OPTIONAL_AGENT_VALUES;
use super::types::MAX_OPTIONAL_BODY_VALUES;
use super::types::MAX_OPTIONAL_CWD_VALUES;
use super::types::PortableNodeConfig;
use super::types::WorkflowFormatError;
use crate::agent_node;
use crate::control_flow;
use crate::control_flow::ConditionBranch;
use crate::control_flow::ConditionNodeConfig;
use crate::control_flow::MergeNodeConfig;
use crate::control_flow::MergePolicy;
use crate::control_flow::SubworkflowInputMapping;
use crate::control_flow::SubworkflowNodeConfig;
use crate::control_flow::SubworkflowOutputMapping;
use crate::credentials::NodeCredentialRefs;
use crate::credentials::SecretRef;
use crate::engine::runner;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeRunnerSettings;
use crate::file_node::FileOperationKind;
use crate::node_kind_provider;

// r[impl n8nclone.workflow_format.node_kind_provider.import]
// r[impl n8nclone.workflow_format.node_kind_provider.handlers]
pub(super) fn portable_config_to_node_config(
    config: &PortableNodeConfig,
    resolved_agent_prompt: Option<&str>,
) -> Result<NodeConfig, WorkflowFormatError> {
    let Some(provider) = node_kind_provider::provider_for_portable_kind(&config.kind) else {
        return Err(WorkflowFormatError::UnsupportedNodeKind(config.kind.clone()));
    };
    if provider.portable_kind() != "approval" && !config.approval.is_empty() {
        return Err(WorkflowFormatError::InvalidApprovalConfig {
            node_id: config.node_id,
            message: "approval configuration is present on another node kind".to_string(),
        });
    }
    if provider.portable_kind() != "operation" && !config.operation_plan.is_empty() {
        return Err(WorkflowFormatError::InvalidOperationConfig {
            node_id: config.node_id,
            message: "operation plan is present on another node kind".to_string(),
        });
    }
    if provider.portable_kind() != "operation_pack" && config.operation_pack.is_some() {
        return Err(WorkflowFormatError::InvalidOperationConfig {
            node_id: config.node_id,
            message: "operation_pack configuration is present on another node kind".to_string(),
        });
    }
    if config.mantle_operation.is_some() {
        return Err(WorkflowFormatError::InvalidOperationConfig {
            node_id: config.node_id,
            message: "unadmitted mantle_operation requires file-context admission before decoding".to_string(),
        });
    }
    debug_assert_eq!(provider.portable_kind(), config.kind);
    debug_assert!(!provider.display_label().is_empty());
    match provider.portable_kind() {
        "shell" => portable_shell_config_to_node_config(config),
        "http" => portable_http_config_to_node_config(config),
        "file" => portable_file_config_to_node_config(config),
        "image_input" => Ok(portable_image_input_config_to_node_config(config)),
        "agent" => portable_agent_config_to_node_config(config, resolved_agent_prompt),
        "operation" => portable_operation_config_to_node_config(config),
        "operation_pack" => portable_operation_pack_config_to_node_config(config),
        "condition" => portable_condition_config_to_node_config(config),
        "merge" => portable_merge_config_to_node_config(config),
        "subworkflow" => portable_subworkflow_config_to_node_config(config),
        "approval" => portable_approval_config_to_node_config(config),
        _ => Err(WorkflowFormatError::UnsupportedNodeKind(config.kind.clone())),
    }
}

fn portable_operation_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    let [plan] = config.operation_plan.as_slice() else {
        return Err(WorkflowFormatError::InvalidOperationConfig {
            node_id: config.node_id,
            message: "operation node requires exactly one invocation plan".to_string(),
        });
    };
    if crate::operation::runtime::mantle::uses_runtime(plan)
        || plan.type_id == crate::operation::runtime::mantle::MANTLE_TYPE_ID
    {
        crate::operation::runtime::mantle::validate_plan_profile(plan, true).map_err(|error| {
            WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: error.to_string(),
            }
        })?;
    } else {
        crate::operation::planning::validate_plan_identity(plan).map_err(|error| {
            WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: error.to_string(),
            }
        })?;
        if crate::operation::runtime::pack::uses_runtime(plan) {
            return Err(WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: "unadmitted generic operation-pack plan is not permitted in workflow nodes".to_string(),
            });
        }
    }
    Ok(NodeConfig::operation(plan.clone()))
}

fn portable_operation_pack_config_to_node_config(
    config: &PortableNodeConfig,
) -> Result<NodeConfig, WorkflowFormatError> {
    let Some(pack_config) = &config.operation_pack else {
        return Err(WorkflowFormatError::InvalidOperationConfig {
            node_id: config.node_id,
            message: "operation_pack node requires an operation_pack configuration block".to_string(),
        });
    };
    Ok(NodeConfig::operation_pack(pack_config.clone()))
}

fn portable_shell_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    if config.cwd.len() > MAX_OPTIONAL_CWD_VALUES {
        return Err(WorkflowFormatError::InvalidCwd {
            node_id: config.node_id,
            count: config.cwd.len(),
        });
    }

    let mut env = HashMap::with_capacity(config.env.len());
    for env_var in &config.env {
        if env.insert(env_var.key.clone(), env_var.value.clone()).is_some() {
            return Err(WorkflowFormatError::DuplicateEnvKey {
                node_id: config.node_id,
                key: env_var.key.clone(),
            });
        }
    }

    Ok(NodeConfig::Shell {
        command: config.command.clone(),
        cwd: config.cwd.first().cloned(),
        env,
        timeout_secs: config.timeout_secs,
        pipe_stdin: config.pipe_stdin,
    })
}

fn portable_http_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    if config.body.len() > MAX_OPTIONAL_BODY_VALUES {
        return Err(WorkflowFormatError::InvalidHttpBody {
            node_id: config.node_id,
            count: config.body.len(),
        });
    }

    let mut headers = HashMap::with_capacity(config.headers.len());
    for header in &config.headers {
        if headers.insert(header.key.clone(), header.value.clone()).is_some() {
            return Err(WorkflowFormatError::DuplicateEnvKey {
                node_id: config.node_id,
                key: header.key.clone(),
            });
        }
    }

    Ok(NodeConfig::Http {
        method: config.http_method.clone(),
        url: config.url.clone(),
        headers,
        body: config.body.first().cloned(),
        timeout_secs: config.timeout_secs,
    })
}

fn portable_file_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    if config.file_content.len() > MAX_OPTIONAL_BODY_VALUES {
        return Err(WorkflowFormatError::InvalidFileContent {
            node_id: config.node_id,
            count: config.file_content.len(),
        });
    }
    Ok(NodeConfig::File {
        operation: parse_file_operation(config.node_id, &config.file_operation)?,
        path: config.file_path.clone(),
        content: config.file_content.first().cloned(),
        overwrite: config.overwrite,
        allowed_roots: config.allowed_roots.clone(),
    })
}

fn portable_image_input_config_to_node_config(config: &PortableNodeConfig) -> NodeConfig {
    NodeConfig::ImageInput {
        path: config.image_path.clone(),
        allowed_roots: config.image_allowed_roots.clone(),
        max_bytes: config.image_max_bytes,
    }
}

fn portable_agent_config_to_node_config(
    config: &PortableNodeConfig,
    resolved_agent_prompt: Option<&str>,
) -> Result<NodeConfig, WorkflowFormatError> {
    if config.agent_model_hint.len() > MAX_OPTIONAL_AGENT_VALUES {
        return Err(WorkflowFormatError::InvalidAgentModelHint {
            node_id: config.node_id,
            count: config.agent_model_hint.len(),
        });
    }
    if config.agent_cwd.len() > MAX_OPTIONAL_AGENT_VALUES {
        return Err(WorkflowFormatError::InvalidAgentCwd {
            node_id: config.node_id,
            count: config.agent_cwd.len(),
        });
    }
    if config.agent_session.len() > MAX_OPTIONAL_AGENT_VALUES {
        return Err(WorkflowFormatError::InvalidAgentSession {
            node_id: config.node_id,
            count: config.agent_session.len(),
        });
    }
    debug_assert!(config.agent_model_hint.len() <= MAX_OPTIONAL_AGENT_VALUES);
    debug_assert!(config.agent_cwd.len() <= MAX_OPTIONAL_AGENT_VALUES);
    debug_assert!(config.agent_session.len() <= MAX_OPTIONAL_AGENT_VALUES);

    let (prompt, prompt_file) = portable_agent_prompt(config, resolved_agent_prompt)?;
    Ok(NodeConfig::Agent(crate::agent_node::Settings {
        target: parse_agent_target(config.node_id, &config.agent_target)?,
        prompt,
        prompt_file,
        output_mode: parse_agent_output_mode(config.node_id, &config.agent_output_mode)?,
        model_hint: config.agent_model_hint.first().cloned(),
        tool_policy: config.agent_tool_policy.clone(),
        context_refs: config.agent_context_refs.clone(),
        cwd: config.agent_cwd.first().cloned(),
        session: config.agent_session.first().cloned(),
    }))
}

fn portable_agent_prompt(
    config: &PortableNodeConfig,
    resolved_agent_prompt: Option<&str>,
) -> Result<(String, Option<String>), WorkflowFormatError> {
    if config.agent_prompt_file.len() > MAX_OPTIONAL_AGENT_VALUES {
        return Err(invalid_agent_prompt_source(
            config.node_id,
            format!("{} prompt files declared; expected zero or one", config.agent_prompt_file.len()),
        ));
    }

    let has_inline_prompt = !config.agent_prompt.trim().is_empty();
    let Some(prompt_file) = config.agent_prompt_file.first() else {
        if has_inline_prompt {
            debug_assert!(config.agent_prompt_file.is_empty());
            debug_assert!(resolved_agent_prompt.is_none());
            return Ok((config.agent_prompt.clone(), None));
        }
        return Err(invalid_agent_prompt_source(
            config.node_id,
            "expected one non-empty inline prompt or one Markdown prompt file".to_string(),
        ));
    };

    if has_inline_prompt {
        return Err(invalid_agent_prompt_source(
            config.node_id,
            "inline prompt and prompt file are both declared".to_string(),
        ));
    }
    let Some(resolved_prompt) = resolved_agent_prompt else {
        return Err(invalid_agent_prompt_source(
            config.node_id,
            "Markdown prompt file was not resolved by the workflow-loading shell".to_string(),
        ));
    };
    if resolved_prompt.trim().is_empty() {
        return Err(invalid_agent_prompt_source(config.node_id, "resolved Markdown prompt is empty".to_string()));
    }
    debug_assert!(!resolved_prompt.trim().is_empty());
    debug_assert!(!prompt_file.trim().is_empty());
    Ok((resolved_prompt.to_string(), Some(prompt_file.clone())))
}

pub(super) fn invalid_agent_prompt_source(node_id: u64, message: String) -> WorkflowFormatError {
    WorkflowFormatError::InvalidAgentPromptSource { node_id, message }
}

fn portable_condition_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    let branches = config
        .condition_branches
        .iter()
        .map(|branch| {
            control_flow::parse_condition_predicate(&branch.predicate)
                .map(|predicate| ConditionBranch {
                    label: branch.label.clone(),
                    predicate,
                })
                .map_err(|error| WorkflowFormatError::InvalidControlFlowConfig {
                    node_id: config.node_id,
                    message: error.to_string(),
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let condition = ConditionNodeConfig { branches };
    control_flow::validate_condition_config(&condition).map_err(|error| {
        WorkflowFormatError::InvalidControlFlowConfig {
            node_id: config.node_id,
            message: error.to_string(),
        }
    })?;
    Ok(NodeConfig::Condition(condition))
}

fn portable_merge_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    let merge = MergeNodeConfig {
        policy: parse_merge_policy(config.node_id, &config.merge_policy)?,
        required_inputs: config.merge_required_inputs.clone(),
    };
    control_flow::validate_merge_config(&merge).map_err(|error| WorkflowFormatError::InvalidControlFlowConfig {
        node_id: config.node_id,
        message: error.to_string(),
    })?;
    Ok(NodeConfig::Merge(merge))
}

fn portable_subworkflow_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    let subworkflow = SubworkflowNodeConfig {
        workflow_name: config.subworkflow_name.clone(),
        input_mappings: config
            .subworkflow_input_mappings
            .iter()
            .map(|mapping| SubworkflowInputMapping {
                parent_input: mapping.parent_input.clone(),
                child_input: mapping.child_input.clone(),
            })
            .collect(),
        output_mappings: config
            .subworkflow_output_mappings
            .iter()
            .map(|mapping| SubworkflowOutputMapping {
                child_output: mapping.child_output.clone(),
                parent_output: mapping.parent_output.clone(),
            })
            .collect(),
    };
    control_flow::validate_subworkflow_config(&subworkflow).map_err(|error| {
        WorkflowFormatError::InvalidControlFlowConfig {
            node_id: config.node_id,
            message: error.to_string(),
        }
    })?;
    Ok(NodeConfig::Subworkflow(subworkflow))
}

fn portable_approval_config_to_node_config(config: &PortableNodeConfig) -> Result<NodeConfig, WorkflowFormatError> {
    const EXPECTED_APPROVAL_CONFIG_COUNT: usize = 1;
    let [approval] = config.approval.as_slice() else {
        return Err(WorkflowFormatError::InvalidApprovalConfig {
            node_id: config.node_id,
            message: format!(
                "approval node has {} configurations; expected {EXPECTED_APPROVAL_CONFIG_COUNT}",
                config.approval.len()
            ),
        });
    };
    let has_foreign_fields = [
        !config.command.is_empty(),
        !config.cwd.is_empty(),
        !config.env.is_empty(),
        !config.secret_env.is_empty(),
        !config.url.is_empty(),
        !config.file_path.is_empty(),
        !config.image_path.is_empty(),
        !config.agent_prompt.is_empty(),
        !config.condition_branches.is_empty(),
        !config.merge_policy.is_empty(),
        !config.subworkflow_name.is_empty(),
    ]
    .into_iter()
    .any(std::convert::identity);
    if has_foreign_fields {
        return Err(WorkflowFormatError::InvalidApprovalConfig {
            node_id: config.node_id,
            message: "approval node contains fields owned by another node kind".to_string(),
        });
    }
    let issues = crate::workflow::gate::core::validate_node_config(approval);
    if let Some(issue) = issues.first() {
        return Err(WorkflowFormatError::InvalidApprovalConfig {
            node_id: config.node_id,
            message: issue.message.clone(),
        });
    }
    debug_assert_eq!(config.approval.len(), EXPECTED_APPROVAL_CONFIG_COUNT);
    debug_assert!(issues.is_empty());
    Ok(NodeConfig::Approval(approval.clone()))
}

fn parse_merge_policy(node_id: u64, policy: &str) -> Result<MergePolicy, WorkflowFormatError> {
    match policy {
        "all" => Ok(MergePolicy::All),
        "first" => Ok(MergePolicy::First),
        "last" => Ok(MergePolicy::Last),
        "collect" => Ok(MergePolicy::Collect),
        "settled" => Ok(MergePolicy::Settled),
        _ => Err(WorkflowFormatError::InvalidControlFlowConfig {
            node_id,
            message: format!("invalid merge policy: {policy}"),
        }),
    }
}

fn parse_file_operation(node_id: u64, operation: &str) -> Result<FileOperationKind, WorkflowFormatError> {
    match operation {
        "read" => Ok(FileOperationKind::Read),
        "write" => Ok(FileOperationKind::Write),
        "append" => Ok(FileOperationKind::Append),
        _ => Err(WorkflowFormatError::InvalidFileOperation {
            node_id,
            operation: operation.to_string(),
        }),
    }
}

fn parse_agent_target(node_id: u64, target: &str) -> Result<crate::agent_node::Target, WorkflowFormatError> {
    agent_node::parse_target(target).map_err(|_| WorkflowFormatError::InvalidAgentTarget {
        node_id,
        target: target.to_string(),
    })
}

fn parse_agent_output_mode(
    node_id: u64,
    output_mode: &str,
) -> Result<crate::agent_node::OutputMode, WorkflowFormatError> {
    agent_node::parse_output_mode(output_mode).map_err(|_| WorkflowFormatError::InvalidAgentOutputMode {
        node_id,
        output_mode: output_mode.to_string(),
    })
}

pub(super) fn portable_config_to_runner_settings(
    config: &PortableNodeConfig,
    node_config: &NodeConfig,
) -> NodeRunnerSettings {
    let default_binding = runner::runtime_binding_for_config(node_config);

    NodeRunnerSettings {
        runtime_kind: non_empty_or_default(&config.runtime_kind, default_binding.kind),
        runtime_key: non_empty_or_default(&config.runtime_key, default_binding.key),
        effect_policy: config.effect_policy.clone(),
        cache_policy: config.cache_policy.clone(),
        retry_policy: config.retry_policy.clone(),
        artifact_policy: config.artifact_policy.clone(),
    }
}

fn non_empty_or_default(value: &str, default_value: String) -> String {
    if value.trim().is_empty() {
        default_value
    } else {
        value.to_string()
    }
}

// r[impl n8nclone.workflow_format.credentials.providers]
pub(super) fn portable_config_to_node_credentials(
    config: &PortableNodeConfig,
) -> Result<NodeCredentialRefs, WorkflowFormatError> {
    let mut env = HashMap::with_capacity(config.secret_env.len());
    for secret_env in &config.secret_env {
        if secret_env.plaintext_value.is_some() {
            return Err(WorkflowFormatError::PlaintextCredentialMaterial {
                node_id: config.node_id,
            });
        }
        if secret_env.field.len() > MAX_OPTIONAL_CWD_VALUES {
            return Err(WorkflowFormatError::InvalidSecretField {
                node_id: config.node_id,
                count: secret_env.field.len(),
            });
        }
        if env
            .insert(
                secret_env.name.clone(),
                SecretRef::new(secret_env.provider.clone(), secret_env.key.clone(), secret_env.field.first().cloned()),
            )
            .is_some()
        {
            return Err(WorkflowFormatError::DuplicateSecretEnvName {
                node_id: config.node_id,
                name: secret_env.name.clone(),
            });
        }
    }
    debug_assert!(config.secret_env.iter().all(|secret_env| secret_env.plaintext_value.is_none()));
    debug_assert_eq!(env.len(), config.secret_env.len());
    Ok(NodeCredentialRefs { env })
}
