//! Pure export conversion from runtime `Workflow` to `PortableWorkflow`.

use std::collections::HashMap;

use super::triggers::trigger_to_portable;
use super::types::PortableConditionBranch;
use super::types::PortableEdge;
use super::types::PortableEnvVar;
use super::types::PortableNode;
use super::types::PortableNodeConfig;
use super::types::PortablePort;
use super::types::PortableSecretEnvVar;
use super::types::PortableSubworkflowInputMapping;
use super::types::PortableSubworkflowOutputMapping;
use super::types::PortableWorkflow;
use super::types::PortableWorkflowMeta;
use crate::agent_node;
use crate::control_flow::ConditionBranch;
use crate::control_flow::ConditionPredicate;
use crate::control_flow::MergePolicy;
use crate::control_flow::SubworkflowInputMapping;
use crate::control_flow::SubworkflowOutputMapping;
use crate::credentials::NodeCredentialRefs;
use crate::engine::runner;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeRunnerSettings;
use crate::engine::workflow::Workflow;
use crate::file_node::FileOperationKind;
use crate::node_kind_provider;

// r[impl n8nclone.workflow_format.nickel.export]
pub fn workflow_to_portable(workflow: &Workflow) -> PortableWorkflow {
    let mut nodes = workflow
        .graph
        .nodes()
        .map(|node| PortableNode {
            id: node.id.0,
            label: node.label.clone(),
            x: node.x,
            y: node.y,
            input_ports: node.input_ports.iter().map(port_to_portable).collect(),
            output_ports: node.output_ports.iter().map(port_to_portable).collect(),
        })
        .collect::<Vec<_>>();
    nodes.sort_by_key(|node| node.id);

    let mut edges = workflow
        .graph
        .edges()
        .iter()
        .map(|edge| PortableEdge {
            source: edge.source.0,
            target: edge.target.0,
        })
        .collect::<Vec<_>>();
    edges.sort_by_key(|edge| (edge.source, edge.target));

    let mut configs = workflow
        .configs
        .iter()
        .map(|(node_id, config)| {
            node_config_to_portable(*node_id, config, workflow.credentials.get(node_id), workflow.runner.get(node_id))
        })
        .collect::<Vec<_>>();
    configs.sort_by_key(|config| config.node_id);

    let mut triggers = workflow.triggers.iter().map(trigger_to_portable).collect::<Vec<_>>();
    triggers.sort_by(|left, right| left.id.cmp(&right.id));

    PortableWorkflow {
        meta: PortableWorkflowMeta {
            name: workflow.meta.name.clone(),
            description: workflow.meta.description.clone(),
            created: workflow.meta.created.to_rfc3339(),
            modified: workflow.meta.modified.to_rfc3339(),
        },
        nodes,
        edges,
        control_dependencies: workflow
            .control_dependencies
            .iter()
            .map(|&(source, target)| PortableEdge { source, target })
            .collect(),
        construction_profile: workflow.construction_profile,
        construction_runtime: workflow.construction_runtime.clone(),
        configs,
        triggers,
        hooks: Vec::new(),
        signals: workflow.signals.clone(),
        continue_as_new: workflow.continue_as_new.clone(),
        matrix_fanouts: Vec::new(),
    }
}

fn port_to_portable(port: &crate::engine::workflow::Port) -> PortablePort {
    PortablePort {
        id: port.id.0,
        label: port.label.clone(),
        type_tag: port.type_tag.clone(),
    }
}

struct PortableRunnerFields {
    runtime_kind: String,
    runtime_key: String,
    effect_policy: String,
    cache_policy: String,
    retry_policy: String,
    artifact_policy: String,
}

fn portable_runner_fields(config: &NodeConfig, settings: Option<&NodeRunnerSettings>) -> PortableRunnerFields {
    let default_binding = runner::runtime_binding_for_config(config);
    PortableRunnerFields {
        runtime_kind: settings.map(|settings| settings.runtime_kind.clone()).unwrap_or(default_binding.kind),
        runtime_key: settings.map(|settings| settings.runtime_key.clone()).unwrap_or(default_binding.key),
        effect_policy: settings.map(|settings| settings.effect_policy.clone()).unwrap_or_default(),
        cache_policy: settings.map(|settings| settings.cache_policy.clone()).unwrap_or_default(),
        retry_policy: settings.map(|settings| settings.retry_policy.clone()).unwrap_or_default(),
        artifact_policy: settings.map(|settings| settings.artifact_policy.clone()).unwrap_or_default(),
    }
}

fn empty_portable_node_config(
    node_id: u64,
    kind: String,
    runner: PortableRunnerFields,
    secret_env: Vec<PortableSecretEnvVar>,
) -> PortableNodeConfig {
    PortableNodeConfig {
        node_id,
        kind,
        runtime_kind: runner.runtime_kind,
        runtime_key: runner.runtime_key,
        effect_policy: runner.effect_policy,
        cache_policy: runner.cache_policy,
        retry_policy: runner.retry_policy,
        artifact_policy: runner.artifact_policy,
        command: String::new(),
        cwd: Vec::new(),
        env: Vec::new(),
        secret_env,
        http_method: String::new(),
        url: String::new(),
        headers: Vec::new(),
        body: Vec::new(),
        file_operation: String::new(),
        file_path: String::new(),
        file_content: Vec::new(),
        overwrite: false,
        allowed_roots: Vec::new(),
        image_path: String::new(),
        image_allowed_roots: Vec::new(),
        image_max_bytes: 0,
        agent_target: String::new(),
        agent_prompt: String::new(),
        agent_prompt_file: Vec::new(),
        agent_output_mode: String::new(),
        agent_model_hint: Vec::new(),
        agent_tool_policy: String::new(),
        agent_context_refs: Vec::new(),
        agent_cwd: Vec::new(),
        agent_session: Vec::new(),
        condition_branches: Vec::new(),
        merge_policy: String::new(),
        merge_required_inputs: Vec::new(),
        subworkflow_name: String::new(),
        subworkflow_input_mappings: Vec::new(),
        subworkflow_output_mappings: Vec::new(),
        approval: Vec::new(),
        operation_plan: Vec::new(),
        mantle_operation: None,
        operation_pack: None,
        timeout_secs: 0,
        pipe_stdin: false,
        retry: None,
        heartbeat_timeout_secs: None,
        task_queue: None,
        compensate_command: None,
        scatter: None,
    }
}

fn sorted_env_pairs(entries: &HashMap<String, String>) -> Vec<PortableEnvVar> {
    let mut pairs = entries
        .iter()
        .map(|(key, value)| PortableEnvVar {
            key: key.clone(),
            value: value.clone(),
        })
        .collect::<Vec<_>>();
    pairs.sort_by(|left, right| left.key.cmp(&right.key));
    pairs
}

// r[impl n8nclone.workflow_format.node_kind_provider.export]
// r[impl lattice.credentials.animus_secret_providers.round_trip]
fn node_config_to_portable(
    node_id: u64,
    config: &NodeConfig,
    credentials: Option<&NodeCredentialRefs>,
    runner_settings: Option<&NodeRunnerSettings>,
) -> PortableNodeConfig {
    let portable_runner = portable_runner_fields(config, runner_settings);
    let secret_env = portable_secret_env(credentials);
    let kind = node_kind_provider::portable_kind_for_config(config).to_string();
    let mut portable = empty_portable_node_config(node_id, kind, portable_runner, secret_env);
    populate_portable_node_config(&mut portable, config);
    debug_assert_eq!(portable.node_id, node_id);
    debug_assert_eq!(portable.kind, node_kind_provider::portable_kind_for_config(config));
    portable
}

fn populate_portable_node_config(portable: &mut PortableNodeConfig, config: &NodeConfig) {
    match config {
        NodeConfig::Shell {
            command,
            cwd,
            env,
            timeout_secs,
            pipe_stdin,
        } => {
            portable.command = command.clone();
            portable.cwd = cwd.iter().cloned().collect();
            portable.env = sorted_env_pairs(env);
            portable.timeout_secs = *timeout_secs;
            portable.pipe_stdin = *pipe_stdin;
        }
        NodeConfig::Http {
            method,
            url,
            headers,
            body,
            timeout_secs,
        } => {
            portable.http_method = method.clone();
            portable.url = url.clone();
            portable.headers = sorted_env_pairs(headers);
            portable.body = body.iter().cloned().collect();
            portable.timeout_secs = *timeout_secs;
        }
        NodeConfig::File {
            operation,
            path,
            content,
            overwrite,
            allowed_roots,
        } => {
            portable.file_operation = file_operation_label(*operation).to_string();
            portable.file_path = path.clone();
            portable.file_content = content.iter().cloned().collect();
            portable.overwrite = *overwrite;
            portable.allowed_roots = allowed_roots.clone();
        }
        NodeConfig::ImageInput {
            path,
            allowed_roots,
            max_bytes,
        } => {
            portable.image_path = path.clone();
            portable.image_allowed_roots = allowed_roots.clone();
            portable.image_max_bytes = *max_bytes;
        }
        NodeConfig::Agent(settings) => populate_portable_agent_fields(portable, settings),
        NodeConfig::Operation(plan) => portable.operation_plan.push((**plan).clone()),
        NodeConfig::OperationPack(pack_config) => portable.operation_pack = Some(pack_config.clone()),
        NodeConfig::Condition(condition) => {
            portable.condition_branches = condition.branches.iter().map(portable_condition_branch).collect();
        }
        NodeConfig::Merge(merge) => {
            portable.merge_policy = merge_policy_label(merge.policy).to_string();
            portable.merge_required_inputs = merge.required_inputs.clone();
        }
        NodeConfig::Subworkflow(subworkflow) => {
            portable.subworkflow_name = subworkflow.workflow_name.clone();
            portable.subworkflow_input_mappings =
                subworkflow.input_mappings.iter().map(portable_subworkflow_input_mapping).collect();
            portable.subworkflow_output_mappings =
                subworkflow.output_mappings.iter().map(portable_subworkflow_output_mapping).collect();
        }
        NodeConfig::Approval(approval) => portable.approval.push(approval.clone()),
    }
}

fn populate_portable_agent_fields(portable: &mut PortableNodeConfig, settings: &crate::agent_node::Settings) {
    portable.agent_target = agent_node::target_label(settings.target).to_string();
    portable.agent_prompt = inline_agent_prompt(settings);
    portable.agent_prompt_file = settings.prompt_file.iter().cloned().collect();
    portable.agent_output_mode = settings.output_mode.as_str().to_string();
    portable.agent_model_hint = settings.model_hint.iter().cloned().collect();
    portable.agent_tool_policy = settings.tool_policy.clone();
    portable.agent_context_refs = settings.context_refs.clone();
    portable.agent_cwd = settings.cwd.iter().cloned().collect();
    portable.agent_session = settings.session.iter().cloned().collect();
}

// r[impl n8nclone.workflow_format.credentials.providers]
fn portable_secret_env(credentials: Option<&NodeCredentialRefs>) -> Vec<PortableSecretEnvVar> {
    let mut secret_env = credentials
        .map(|credentials| {
            credentials
                .env
                .iter()
                .map(|(name, secret_ref)| PortableSecretEnvVar {
                    name: name.clone(),
                    provider: secret_ref.provider.clone(),
                    key: secret_ref.key.clone(),
                    field: secret_ref.field.iter().cloned().collect(),
                    plaintext_value: None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    secret_env.sort_by(|left, right| left.name.cmp(&right.name));
    secret_env
}

fn inline_agent_prompt(settings: &crate::agent_node::Settings) -> String {
    if settings.prompt_file.is_some() {
        String::new()
    } else {
        settings.prompt.clone()
    }
}

fn portable_condition_branch(branch: &ConditionBranch) -> PortableConditionBranch {
    PortableConditionBranch {
        label: branch.label.clone(),
        predicate: condition_predicate_label(&branch.predicate),
    }
}

fn condition_predicate_label(predicate: &ConditionPredicate) -> String {
    predicate.canonical_text()
}

fn merge_policy_label(policy: MergePolicy) -> &'static str {
    match policy {
        MergePolicy::All => "all",
        MergePolicy::First => "first",
        MergePolicy::Last => "last",
        MergePolicy::Collect => "collect",
        MergePolicy::Settled => "settled",
    }
}

fn portable_subworkflow_input_mapping(mapping: &SubworkflowInputMapping) -> PortableSubworkflowInputMapping {
    PortableSubworkflowInputMapping {
        parent_input: mapping.parent_input.clone(),
        child_input: mapping.child_input.clone(),
    }
}

fn portable_subworkflow_output_mapping(mapping: &SubworkflowOutputMapping) -> PortableSubworkflowOutputMapping {
    PortableSubworkflowOutputMapping {
        child_output: mapping.child_output.clone(),
        parent_output: mapping.parent_output.clone(),
    }
}

fn file_operation_label(operation: FileOperationKind) -> &'static str {
    match operation {
        FileOperationKind::Read => "read",
        FileOperationKind::Write => "write",
        FileOperationKind::Append => "append",
    }
}
