use std::collections::BTreeMap;
use std::collections::HashMap;

use super::AGENT_ARTIFACT_OUTPUT_INDEX;
use super::AGENT_IMAGE_OUTPUT_INDEX;
use super::AGENT_JSON_OUTPUT_INDEX;
use super::AGENT_METADATA_OUTPUT_INDEX;
use super::AGENT_TEXT_OUTPUT_INDEX;
use super::AUTHORIZED_FILE_READ_MAX_BYTES;
use super::AUTHORIZED_FILE_READ_UTF8_ERROR;
use super::AUTHORIZED_FILE_ROOT_COUNT;
use super::AUTHORIZED_FILE_ROOT_MISMATCH;
use super::CHOREGRAPH_EXECUTION_FAILURE;
use super::CHOREGRAPH_NODE_PREFIX;
use super::EFFECT_ABILITY_AGENT;
use super::EFFECT_ABILITY_FILE_APPEND;
use super::EFFECT_ABILITY_FILE_READ;
use super::EFFECT_ABILITY_FILE_WRITE;
use super::EFFECT_ABILITY_NETWORK;
use super::EFFECT_ABILITY_PROCESS;
use super::EFFECT_ABILITY_PROCESS_MUTATE;
use super::EFFECT_OPERATION_AGENT;
use super::EFFECT_OPERATION_FILE;
use super::EFFECT_OPERATION_HTTP;
use super::EFFECT_OPERATION_PACK;
use super::EFFECT_OPERATION_SHELL;
use super::EFFECT_OPERATION_TYPED;
use super::EFFECT_RESOURCE_AGENT_PREFIX;
use super::EFFECT_RESOURCE_FILE_PREFIX;
use super::EFFECT_RESOURCE_NETWORK_PREFIX;
use super::EFFECT_RESOURCE_PROCESS_PREFIX;
use super::EFFECT_TRANSITION;
use super::FILE_BYTES_OUTPUT_INDEX;
use super::FILE_CONTENT_INPUT_LABEL;
use super::FILE_CONTENT_OUTPUT_INDEX;
use super::FILE_METADATA_OUTPUT_INDEX;
use super::HTTP_BODY_INPUT_LABEL;
use super::HTTP_BODY_OUTPUT_INDEX;
use super::HTTP_HEADERS_OUTPUT_INDEX;
use super::HTTP_STATUS_OUTPUT_INDEX;
use super::IMAGE_METADATA_OUTPUT_INDEX;
use super::IMAGE_VALUE_OUTPUT_INDEX;
use super::NodeStatus;
use super::SHELL_EXIT_OUTPUT_INDEX;
use super::SHELL_STDERR_OUTPUT_INDEX;
use super::SHELL_STDIN_INPUT_LABEL;
use super::SHELL_STDOUT_OUTPUT_INDEX;
use super::StepResult;
use crate::agent_node;
use crate::control_flow;
use crate::engine::runner;
use crate::engine::value::ContentHash;
use crate::engine::workflow::Node;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::PortId;
use crate::expressions;
use crate::expressions::ExpressionContext;
use crate::file_node::FileOperationKind;
use crate::file_node::FileOperationPlan;
use crate::file_node::FileOperationResult;
use crate::http;
use crate::http::HttpRequestPlan;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ShellOutputPortIds {
    pub(super) stdout: PortId,
    pub(super) stderr: PortId,
    pub(super) exit: PortId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ShellOutputValues {
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) exit_code: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedString {
    pub(super) value: String,
    pub(super) sensitive_fragments: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HttpOutputPortIds {
    pub(super) status: PortId,
    pub(super) headers: PortId,
    pub(super) body: PortId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileOutputPortIds {
    pub(super) content: PortId,
    pub(super) metadata: PortId,
    pub(super) bytes_written: PortId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ImageOutputPortIds {
    pub(super) image: PortId,
    pub(super) metadata: PortId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AgentOutputPortIds {
    pub(super) text: PortId,
    pub(super) json: PortId,
    pub(super) image: PortId,
    pub(super) artifact: PortId,
    pub(super) metadata: PortId,
}

pub(super) fn resolve_config_string(input: &str, context: &ExpressionContext) -> Result<ResolvedString, String> {
    expressions::resolve_expression_string(input, context)
        .map(|value| ResolvedString {
            value: value.text,
            sensitive_fragments: value.sensitive_fragments,
        })
        .map_err(|error| error.to_string())
}

pub(super) fn resolve_optional_config_string(
    input: &Option<String>,
    context: &ExpressionContext,
) -> Result<Option<ResolvedString>, String> {
    input.as_ref().map(|value| resolve_config_string(value, context)).transpose()
}

pub(super) fn resolve_config_map(
    input: &HashMap<String, String>,
    context: &ExpressionContext,
) -> Result<(HashMap<String, String>, Vec<String>), String> {
    let mut resolved = HashMap::with_capacity(input.len());
    let mut sensitive_fragments = Vec::with_capacity(input.len());
    for (key, value) in input {
        let resolved_value = resolve_config_string(value, context)?;
        sensitive_fragments.extend(resolved_value.sensitive_fragments);
        resolved.insert(key.clone(), resolved_value.value);
    }
    Ok((resolved, sensitive_fragments))
}

pub(super) fn resolve_config_list(input: &[String], context: &ExpressionContext) -> Result<Vec<String>, String> {
    let mut resolved = Vec::with_capacity(input.len());
    for value in input {
        resolved.push(resolve_config_string(value, context)?.value);
    }
    Ok(resolved)
}

pub(super) fn collect_input_sensitive_fragments(inputs: &HashMap<PortId, crate::engine::value::Value>) -> Vec<String> {
    inputs.values().flat_map(|value| value.sensitive_fragments.clone()).collect()
}

// r[impl lattice.workflow_validation.explicit_dependencies.context]
pub(in crate::engine) fn expression_values_for_consumer(
    plan: &runner::RunnerWorkflow,
    consumer_node: crate::engine::workflow::NodeId,
    port_values: &HashMap<PortId, crate::engine::value::Value>,
) -> Result<BTreeMap<(u64, expressions::ExpressionPortId), crate::engine::value::Value>, String> {
    plan.expression_dependencies
        .iter()
        .filter(|dependency| dependency.consumer_node == consumer_node.0)
        .map(|dependency| {
            let port_id = PortId(dependency.producer_output_port.0);
            let value = port_values.get(&port_id).ok_or_else(|| {
                format!(
                    "{}: expression reference node:{}:port:{} is unavailable",
                    dependency.config_field_path, dependency.producer_node, dependency.producer_output_port.0
                )
            })?;
            Ok(((dependency.producer_node, dependency.producer_output_port), value.clone()))
        })
        .collect()
}

pub(in crate::engine) fn expression_context_from_admitted_values(
    values: &BTreeMap<(u64, expressions::ExpressionPortId), crate::engine::value::Value>,
) -> ExpressionContext {
    ExpressionContext::new(values.iter().map(|(key, value)| (*key, value.clone())).collect())
}

pub(super) fn shell_stdin_value<'a>(
    node: &Node,
    inputs: &'a HashMap<PortId, crate::engine::value::Value>,
) -> Option<&'a crate::engine::value::Value> {
    let labeled_stdin = node
        .input_ports
        .iter()
        .find(|port| port.label == SHELL_STDIN_INPUT_LABEL)
        .and_then(|port| inputs.get(&port.id));
    if labeled_stdin.is_some() {
        return labeled_stdin;
    }

    node.input_ports.iter().find_map(|port| inputs.get(&port.id))
}

pub(super) fn http_body_value<'a>(
    node: &Node,
    inputs: &'a HashMap<PortId, crate::engine::value::Value>,
) -> Option<&'a crate::engine::value::Value> {
    let labeled_body = node
        .input_ports
        .iter()
        .find(|port| port.label == HTTP_BODY_INPUT_LABEL)
        .and_then(|port| inputs.get(&port.id));
    if labeled_body.is_some() {
        return labeled_body;
    }

    node.input_ports.iter().find_map(|port| inputs.get(&port.id))
}

pub(super) fn http_request_plan(
    node: &Node,
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: &Option<String>,
    timeout_secs: u64,
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> HttpRequestPlan {
    let resolved_body = body
        .clone()
        .or_else(|| http_body_value(node, inputs).map(crate::engine::value::Value::as_display_string));
    HttpRequestPlan {
        method: http::normalized_method(method),
        url: url.to_string(),
        headers: headers.clone(),
        body: resolved_body,
        timeout_secs,
    }
}

pub(super) fn file_content_value<'a>(
    node: &Node,
    inputs: &'a HashMap<PortId, crate::engine::value::Value>,
) -> Option<&'a crate::engine::value::Value> {
    let labeled_content = node
        .input_ports
        .iter()
        .find(|port| port.label == FILE_CONTENT_INPUT_LABEL)
        .and_then(|port| inputs.get(&port.id));
    if labeled_content.is_some() {
        return labeled_content;
    }

    node.input_ports.iter().find_map(|port| inputs.get(&port.id))
}

pub(super) fn file_operation_plan(
    node: &Node,
    operation: FileOperationKind,
    path: &str,
    content: &Option<String>,
    overwrite: bool,
    allowed_roots: &[String],
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> FileOperationPlan {
    let resolved_content = content
        .clone()
        .or_else(|| file_content_value(node, inputs).map(crate::engine::value::Value::as_display_string));
    FileOperationPlan {
        kind: operation,
        path: path.to_string(),
        content: resolved_content,
        overwrite,
        allowed_roots: allowed_roots.to_vec(),
    }
}

pub(super) fn authorized_file_request(
    plan: &FileOperationPlan,
) -> Result<crate::engine::effect::runtime::FileAdapterRequest, String> {
    let [root_id] = plan.allowed_roots.as_slice() else {
        return Err(AUTHORIZED_FILE_ROOT_MISMATCH.to_owned());
    };
    debug_assert_eq!(plan.allowed_roots.len(), AUTHORIZED_FILE_ROOT_COUNT);
    Ok(crate::engine::effect::runtime::FileAdapterRequest {
        root_id: root_id.clone(),
        relative_path: plan.path.clone(),
        content: plan.content.as_ref().map(|content| content.as_bytes().to_vec()),
        overwrite: plan.overwrite,
        read_max_bytes: AUTHORIZED_FILE_READ_MAX_BYTES,
    })
}

pub(super) fn authorized_file_output(
    output: crate::engine::effect::runtime::FileAdapterOutput,
) -> Result<FileOperationResult, String> {
    match output {
        crate::engine::effect::runtime::FileAdapterOutput::Read(bytes) => {
            let byte_count = bytes.len();
            let content = String::from_utf8(bytes).map_err(|_| AUTHORIZED_FILE_READ_UTF8_ERROR.to_owned())?;
            Ok(FileOperationResult::Read {
                content,
                bytes: byte_count,
            })
        }
        crate::engine::effect::runtime::FileAdapterOutput::Written { bytes } => {
            Ok(FileOperationResult::Written { bytes })
        }
    }
}

pub(in crate::engine) fn effect_operation(config: &NodeConfig) -> Option<&'static str> {
    match config {
        NodeConfig::Shell { .. } => Some(EFFECT_OPERATION_SHELL),
        NodeConfig::Http { .. } => Some(EFFECT_OPERATION_HTTP),
        NodeConfig::File { .. } => Some(EFFECT_OPERATION_FILE),
        NodeConfig::Operation(_) => Some(EFFECT_OPERATION_TYPED),
        NodeConfig::OperationPack(_) => Some(EFFECT_OPERATION_PACK),
        NodeConfig::Agent(_) => Some(EFFECT_OPERATION_AGENT),
        NodeConfig::ImageInput { .. }
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_)
        | NodeConfig::Approval(_) => None,
    }
}

pub(super) fn effect_ability(config: &NodeConfig) -> Option<&'static str> {
    match config {
        NodeConfig::Shell { .. } => Some(EFFECT_ABILITY_PROCESS),
        NodeConfig::Http { .. } => Some(EFFECT_ABILITY_NETWORK),
        NodeConfig::File { operation, .. } => Some(match operation {
            FileOperationKind::Read => EFFECT_ABILITY_FILE_READ,
            FileOperationKind::Write => EFFECT_ABILITY_FILE_WRITE,
            FileOperationKind::Append => EFFECT_ABILITY_FILE_APPEND,
        }),
        NodeConfig::Operation(plan) => Some(if crate::operation::runtime::is_mutating_plan(plan) {
            EFFECT_ABILITY_PROCESS_MUTATE
        } else {
            EFFECT_ABILITY_PROCESS
        }),
        NodeConfig::OperationPack(pack_config) => {
            Some(if pack_config.side_effect == crate::operation::model::SideEffectClass::Mutation {
                EFFECT_ABILITY_PROCESS_MUTATE
            } else {
                EFFECT_ABILITY_PROCESS
            })
        }
        NodeConfig::Agent(_) => Some(EFFECT_ABILITY_AGENT),
        NodeConfig::ImageInput { .. }
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_)
        | NodeConfig::Approval(_) => None,
    }
}

pub(super) fn effect_resource(config: &NodeConfig, node_id: crate::engine::workflow::NodeId) -> Option<String> {
    let prefix = match config {
        NodeConfig::Shell { .. } => EFFECT_RESOURCE_PROCESS_PREFIX,
        NodeConfig::Http { .. } => EFFECT_RESOURCE_NETWORK_PREFIX,
        NodeConfig::File { .. } => EFFECT_RESOURCE_FILE_PREFIX,
        NodeConfig::Operation(_) | NodeConfig::OperationPack(_) => EFFECT_RESOURCE_PROCESS_PREFIX,
        NodeConfig::Agent(_) => EFFECT_RESOURCE_AGENT_PREFIX,
        NodeConfig::ImageInput { .. }
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_)
        | NodeConfig::Approval(_) => return None,
    };
    Some(format!("{prefix}{}", node_id.0))
}

pub(super) fn authorized_binding_matches_node(
    binding: &crate::engine::effect::authority::IntentBinding,
    node_id: crate::engine::workflow::NodeId,
    config: &NodeConfig,
) -> bool {
    binding.node.as_str() == format!("{CHOREGRAPH_NODE_PREFIX}{}", node_id.0)
        && binding.transition.as_str() == EFFECT_TRANSITION
        && effect_operation(config).is_some_and(|operation| binding.operation.as_str() == operation)
        && effect_ability(config).is_some_and(|ability| binding.ability.as_str() == ability)
        && effect_resource(config, node_id).is_some_and(|resource| binding.resource.as_str() == resource)
}

pub(super) fn authorized_request_matches_payload(
    binding: &crate::engine::effect::authority::IntentBinding,
    payload_identity: &str,
) -> bool {
    binding.payload.as_str() == payload_identity
        && binding.request.as_str() == crate::engine::effect::runtime::dispatch_request_identity(payload_identity)
}

pub(super) fn dispatch_error(error: crate::engine::effect::dispatch::Error) -> String {
    format!("effect dispatch failed: {error:?}")
}

pub(in crate::engine) fn choregraph_execution_error(error: crate::engine::effect::execution::Error) -> String {
    format!("{CHOREGRAPH_EXECUTION_FAILURE}: {error}")
}

pub(super) fn ordered_input_values(
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> Vec<crate::engine::value::Value> {
    let mut input_pairs = inputs.iter().collect::<Vec<_>>();
    input_pairs.sort_by_key(|(port_id, _)| port_id.0);
    input_pairs.into_iter().map(|(_, value)| value.clone()).collect()
}

// r[impl n8nclone.workflow_execution.agent_nodes.execute]
pub(super) fn agent_request_from_settings(
    settings: &crate::agent_node::Settings,
    prompt: String,
    model_hint: Option<String>,
    tool_policy: String,
    context_refs: Vec<String>,
    cwd: Option<String>,
    session: Option<String>,
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> agent_node::Request {
    let ordered_values = ordered_input_values(inputs);
    let (text_inputs, image_inputs, json_inputs) = agent_node::request_inputs_from_values(&ordered_values);
    agent_node::Request {
        target: settings.target,
        prompt,
        output_mode: settings.output_mode,
        model_hint,
        tool_policy,
        context_refs,
        cwd,
        session,
        text_inputs,
        image_inputs,
        json_inputs,
    }
}

pub(super) fn shell_output_port_ids(node: &Node) -> Result<ShellOutputPortIds, String> {
    let stdout = node
        .output_ports
        .get(SHELL_STDOUT_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing stdout output port", node.label))?;
    let stderr = node
        .output_ports
        .get(SHELL_STDERR_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing stderr output port", node.label))?;
    let exit = node
        .output_ports
        .get(SHELL_EXIT_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing exit output port", node.label))?;

    Ok(ShellOutputPortIds { stdout, stderr, exit })
}

pub(super) fn shell_outputs_by_real_port(
    ports: ShellOutputPortIds,
    outputs: ShellOutputValues,
) -> HashMap<PortId, crate::engine::value::Value> {
    let mut mapped = HashMap::new();
    mapped.insert(ports.stdout, crate::engine::value::Value::from_string(outputs.stdout));
    mapped.insert(ports.stderr, crate::engine::value::Value::from_string(outputs.stderr));
    mapped.insert(ports.exit, crate::engine::value::Value::from_exit_code(outputs.exit_code));
    mapped
}

pub(super) fn http_output_port_ids(node: &Node) -> Result<HttpOutputPortIds, String> {
    let status = node
        .output_ports
        .get(HTTP_STATUS_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing HTTP status output port", node.label))?;
    let headers = node
        .output_ports
        .get(HTTP_HEADERS_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing HTTP headers output port", node.label))?;
    let body = node
        .output_ports
        .get(HTTP_BODY_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing HTTP body output port", node.label))?;
    Ok(HttpOutputPortIds { status, headers, body })
}

pub(super) fn http_outputs_by_real_port(
    ports: HttpOutputPortIds,
    response: http::HttpResponse,
) -> HashMap<PortId, crate::engine::value::Value> {
    let mut mapped = HashMap::new();
    mapped.insert(ports.status, crate::engine::value::Value::from_string(response.status.to_string()));
    mapped.insert(ports.headers, crate::engine::value::Value::from_json(serde_json::json!(response.headers)));
    mapped.insert(ports.body, crate::engine::value::Value::from_string(response.body));
    mapped
}

pub(super) fn file_output_port_ids(node: &Node) -> Result<FileOutputPortIds, String> {
    let content = node
        .output_ports
        .get(FILE_CONTENT_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing file content output port", node.label))?;
    let metadata = node
        .output_ports
        .get(FILE_METADATA_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing file metadata output port", node.label))?;
    let bytes_written = node
        .output_ports
        .get(FILE_BYTES_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing file bytes output port", node.label))?;
    Ok(FileOutputPortIds {
        content,
        metadata,
        bytes_written,
    })
}

pub(super) fn file_outputs_by_real_port(
    ports: FileOutputPortIds,
    path: &str,
    result: FileOperationResult,
) -> HashMap<PortId, crate::engine::value::Value> {
    let (content, bytes_written, bytes) = match result {
        FileOperationResult::Read { content, bytes } => (content, String::new(), bytes),
        FileOperationResult::Written { bytes } => (String::new(), bytes.to_string(), bytes),
    };
    HashMap::from([
        (ports.content, crate::engine::value::Value::from_string(content)),
        (
            ports.metadata,
            crate::engine::value::Value::from_json(serde_json::json!({ "path": path, "bytes": bytes })),
        ),
        (ports.bytes_written, crate::engine::value::Value::from_string(bytes_written)),
    ])
}

pub(super) fn image_output_port_ids(node: &Node) -> Result<ImageOutputPortIds, String> {
    let image = node
        .output_ports
        .get(IMAGE_VALUE_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing image output port", node.label))?;
    let metadata = node
        .output_ports
        .get(IMAGE_METADATA_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing image metadata output port", node.label))?;
    Ok(ImageOutputPortIds { image, metadata })
}

pub(super) fn image_outputs_by_real_port(
    ports: ImageOutputPortIds,
    image: crate::engine::value::ImageValue,
) -> HashMap<PortId, crate::engine::value::Value> {
    let mut mapped = HashMap::new();
    let metadata = serde_json::json!({
        "media_type": image.media_type.clone(),
        "bytes": image.bytes.len(),
        "width": image.metadata.width,
        "height": image.metadata.height,
        "source_label": image.metadata.source_label.clone(),
    });
    mapped.insert(ports.image, crate::engine::value::Value::from_image(image));
    mapped.insert(ports.metadata, crate::engine::value::Value::from_json(metadata));
    mapped
}

pub(super) fn agent_output_port_ids(node: &Node) -> Result<AgentOutputPortIds, String> {
    let text = node
        .output_ports
        .get(AGENT_TEXT_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing agent text output port", node.label))?;
    let json = node
        .output_ports
        .get(AGENT_JSON_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing agent JSON output port", node.label))?;
    let image = node
        .output_ports
        .get(AGENT_IMAGE_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing agent image output port", node.label))?;
    let artifact = node
        .output_ports
        .get(AGENT_ARTIFACT_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing agent artifact output port", node.label))?;
    let metadata = node
        .output_ports
        .get(AGENT_METADATA_OUTPUT_INDEX)
        .map(|port| port.id)
        .ok_or_else(|| format!("node '{}' is missing agent metadata output port", node.label))?;
    Ok(AgentOutputPortIds {
        text,
        json,
        image,
        artifact,
        metadata,
    })
}

pub(super) fn agent_outputs_by_real_port(
    ports: AgentOutputPortIds,
    response: agent_node::Response,
) -> HashMap<PortId, crate::engine::value::Value> {
    let mut mapped = HashMap::new();
    match response.output {
        agent_node::Output::Text(text) => {
            mapped.insert(ports.text, crate::engine::value::Value::from_string(text));
        }
        agent_node::Output::Json(json) => {
            mapped.insert(ports.json, crate::engine::value::Value::from_json(json));
        }
        agent_node::Output::Image(image) => {
            mapped.insert(ports.image, crate::engine::value::Value::from_image(image));
        }
        agent_node::Output::Artifact(bytes) => {
            mapped.insert(ports.artifact, crate::engine::value::Value::from_bytes(bytes));
        }
    }
    mapped.insert(ports.metadata, crate::engine::value::Value::from_json(response.metadata));
    mapped
}

pub(super) fn first_input_value(
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> Option<&crate::engine::value::Value> {
    inputs.iter().min_by_key(|(port_id, _)| port_id.0).map(|(_, value)| value)
}

// r[impl n8nclone.workflow_execution.control_flow.condition]
pub(super) fn condition_outputs_by_real_port(
    node: &Node,
    matched_labels: &[String],
    value: Option<&crate::engine::value::Value>,
) -> HashMap<PortId, crate::engine::value::Value> {
    let matched = matched_labels.iter().collect::<std::collections::BTreeSet<_>>();
    node.output_ports
        .iter()
        .filter(|port| matched.contains(&port.label))
        .map(|port| {
            let output = value.cloned().unwrap_or_else(|| {
                crate::engine::value::Value::from_json(serde_json::json!({
                    "branch": port.label,
                    "matched": true,
                }))
            });
            (port.id, output)
        })
        .collect()
}

pub(super) fn merge_inputs_by_label(
    node: &Node,
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> Vec<control_flow::MergeInputValue> {
    (0_u64..)
        .zip(&node.input_ports)
        .filter_map(|(sequence, port)| {
            inputs.get(&port.id).cloned().map(|value| control_flow::MergeInputValue {
                label: port.label.clone(),
                sequence,
                value,
            })
        })
        .collect()
}

// r[impl n8nclone.workflow_execution.control_flow.merge]
pub(super) fn merge_outputs_by_real_port(
    node: &Node,
    policy: control_flow::MergePolicy,
    selected: Vec<control_flow::MergeInputValue>,
) -> HashMap<PortId, crate::engine::value::Value> {
    let Some(output_port) = node.output_ports.first() else {
        return HashMap::new();
    };
    let output_value = merge_output_value(policy, selected);
    HashMap::from([(output_port.id, output_value)])
}

pub(super) fn merge_output_value(
    policy: control_flow::MergePolicy,
    selected: Vec<control_flow::MergeInputValue>,
) -> crate::engine::value::Value {
    if policy == control_flow::MergePolicy::Settled && selected.is_empty() {
        return crate::engine::value::Value::from_string(String::new());
    }
    let selected = if policy != control_flow::MergePolicy::Collect {
        match <[control_flow::MergeInputValue; 1]>::try_from(selected) {
            Ok([single]) => return single.value,
            Err(selected) => selected,
        }
    } else {
        selected
    };
    let sensitive_fragments =
        selected.iter().flat_map(|input| input.value.sensitive_fragments.clone()).collect::<Vec<_>>();
    let values = selected
        .into_iter()
        .map(|input| {
            serde_json::json!({
                "label": input.label,
                "sequence": input.sequence,
                "value": value_to_json(&input.value),
            })
        })
        .collect::<Vec<_>>();
    crate::engine::value::Value::from_json(serde_json::json!(values)).with_sensitive_fragments(sensitive_fragments)
}

pub(super) fn value_to_json(value: &crate::engine::value::Value) -> serde_json::Value {
    match &value.data {
        crate::engine::ValueData::String(value) => serde_json::json!(value),
        crate::engine::ValueData::Bytes(value) => serde_json::json!(value),
        crate::engine::ValueData::Json(value) => value.clone(),
        crate::engine::ValueData::Image(image) => serde_json::json!({
            "media_type": image.media_type,
            "summary": image.summary(),
        }),
        crate::engine::ValueData::ExitCode(value) => serde_json::json!(value),
        crate::engine::ValueData::Error { message, stderr } => serde_json::json!({
            "message": message,
            "stderr": stderr,
        }),
    }
}

pub(in crate::engine) fn failed_step_result(
    node_id: crate::engine::workflow::NodeId,
    input_hash: ContentHash,
    error: impl Into<String>,
) -> StepResult {
    StepResult {
        node_id,
        status: NodeStatus::Failed { error: error.into() },
        input_hash,
    }
}

// r[impl n8nclone.workflow_execution.runtime_registry.typed_output_contract]
pub(in crate::engine) fn completed_step_result(
    node_id: crate::engine::workflow::NodeId,
    input_hash: ContentHash,
    node: &Node,
    outputs: HashMap<PortId, crate::engine::value::Value>,
    cached: bool,
) -> StepResult {
    match admit_completed_outputs(node, &outputs) {
        Ok(()) => StepResult {
            node_id,
            status: NodeStatus::Completed { outputs, cached },
            input_hash,
        },
        Err(error) => failed_step_result(node_id, input_hash, error),
    }
}

pub(super) fn admit_completed_outputs(
    node: &Node,
    outputs: &HashMap<PortId, crate::engine::value::Value>,
) -> Result<(), String> {
    let runner_node = runner_node_from_graph_node(node);
    let output_shapes = outputs
        .iter()
        .map(|(port_id, value)| runner::RuntimeOutputShape {
            port_id: port_id.0,
            type_tag: value.type_tag().as_str().to_string(),
        })
        .collect::<Vec<_>>();
    runner::admit_runtime_outputs(&runner_node, &output_shapes).map_err(format_runner_output_diagnostics)
}

pub(super) fn runner_node_from_graph_node(node: &Node) -> runner::RunnerNode {
    runner::RunnerNode {
        id: node.id.0,
        label: node.label.clone(),
        kind: String::new(),
        runtime: runner::RuntimeBinding {
            kind: String::new(),
            key: String::new(),
        },
        policy: runner::RunnerPolicy {
            effect_policy: String::new(),
            cache_policy: String::new(),
            retry_policy: String::new(),
            artifact_policy: String::new(),
        },
        input_ports: Vec::new(),
        output_ports: node
            .output_ports
            .iter()
            .map(|port| runner::RunnerPort {
                id: port.id.0,
                label: port.label.clone(),
                direction: runner::RunnerPortDirection::Output,
                type_tag: port.type_tag.clone(),
            })
            .collect(),
        credential_ref_count: 0,
    }
}

pub(super) fn format_runner_output_diagnostics(diagnostics: Vec<runner::RunnerDiagnostic>) -> String {
    diagnostics.into_iter().map(|diagnostic| diagnostic.message).collect::<Vec<_>>().join("; ")
}
