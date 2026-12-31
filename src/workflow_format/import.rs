//! Pure import admission, validation, expression remapping, and runtime graph construction.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use super::loader::load_markdown_agent_prompts;
use super::loader::workflow_root_dir;
use super::matrix;
use super::nodes::portable_config_to_node_config;
use super::nodes::portable_config_to_node_credentials;
use super::nodes::portable_config_to_runner_settings;
use super::triggers::portable_trigger_to_trigger;
use super::types::PortableEdge;
use super::types::PortableWorkflow;
use super::types::WorkflowFormatError;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::PortSpec;
use crate::engine::workflow::Workflow;

// r[impl n8nclone.workflow_format.nickel.import]
pub fn portable_to_workflow(portable: PortableWorkflow) -> Result<Workflow, WorkflowFormatError> {
    let portable = admit_portable_workflow_shape(portable)?;
    reject_relative_operation_pack_paths(&portable)?;
    portable_to_runtime_admitted(portable, &HashMap::new())
}

/// Decode a `PortableWorkflow` while resolving Markdown agent prompt files relative to
/// `workflow_path`'s parent directory, without running Choregraph admission.
///
/// Used by shift-left static analysis (`lattice lint`, `lattice plan`, `lattice sim`) so
/// workflows with external Markdown prompt files load cleanly and still surface static
/// diagnostics.
pub fn portable_to_workflow_from_file(
    workflow_path: &Path,
    portable: PortableWorkflow,
) -> Result<Workflow, WorkflowFormatError> {
    portable_to_runtime_from_file_with_operation_pack_root(workflow_path, workflow_root_dir(workflow_path), portable)
}

/// Decode a `PortableWorkflow` while resolving Markdown agent prompt files relative to
/// `workflow_path`'s parent directory and relative operation-pack paths against
/// `operation_pack_root`.
pub fn portable_to_runtime_from_file_with_operation_pack_root(
    workflow_path: &Path,
    operation_pack_root: &Path,
    portable: PortableWorkflow,
) -> Result<Workflow, WorkflowFormatError> {
    let mut portable = admit_portable_workflow_shape(portable)?;
    resolve_portable_operation_pack_paths_against_root(operation_pack_root, &mut portable)?;
    let resolved_agent_prompts = load_markdown_agent_prompts(workflow_path, &portable)?;
    portable_to_runtime_admitted(portable, &resolved_agent_prompts)
}

pub(super) fn admit_portable_workflow_shape(
    portable: PortableWorkflow,
) -> Result<PortableWorkflow, WorkflowFormatError> {
    let portable = matrix::expand_matrix_fanouts(portable)?;
    let portable = admit_portable_mantle_operations(portable)?;
    validate_portable_identity(&portable)?;
    Ok(portable)
}

fn admit_portable_mantle_operations(mut portable: PortableWorkflow) -> Result<PortableWorkflow, WorkflowFormatError> {
    for config in &mut portable.configs {
        let Some(spec) = config.mantle_operation.take() else {
            continue;
        };
        if config.kind != "operation" {
            return Err(WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: "mantle_operation is only valid on operation nodes".to_string(),
            });
        }
        if !config.operation_plan.is_empty() {
            return Err(WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: "operation node cannot specify both operation_plan and mantle_operation".to_string(),
            });
        }
        let plan = crate::operation::runtime::mantle::admit_portable_spec(&spec).map_err(|error| {
            WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: error.to_string(),
            }
        })?;
        config.runtime_kind = crate::operation::runtime::mantle::MANTLE_RUNTIME_KIND.to_string();
        config.runtime_key = crate::operation::runtime::mantle::MANTLE_RUNTIME_KEY.to_string();
        if config.effect_policy.is_empty() {
            config.effect_policy = "process".to_string();
        }
        if config.cache_policy.is_empty() {
            config.cache_policy = "disabled".to_string();
        }
        config.operation_plan.push(plan);
    }
    Ok(portable)
}

pub(crate) fn prepare_portable_workflow_from_value(
    value: serde_json::Value,
) -> Result<PortableWorkflow, WorkflowFormatError> {
    let portable: PortableWorkflow =
        serde_json::from_value(value).map_err(|error| WorkflowFormatError::Json(error.to_string()))?;
    admit_portable_workflow_shape(portable)
}

pub(crate) fn admit_portable_workflow_from_file(
    workflow_path: &Path,
    portable: PortableWorkflow,
) -> Result<Workflow, WorkflowFormatError> {
    let mut portable = admit_portable_workflow_shape(portable)?;
    resolve_portable_operation_pack_paths(workflow_path, &mut portable)?;
    let resolved_agent_prompts = load_markdown_agent_prompts(workflow_path, &portable)?;
    let mut workflow = portable_to_runtime_admitted(portable, &resolved_agent_prompts)?;
    super::loader::admit_imported(&mut workflow)?;
    Ok(workflow)
}

pub(super) fn reject_relative_operation_pack_paths(portable: &PortableWorkflow) -> Result<(), WorkflowFormatError> {
    for config in &portable.configs {
        let Some(pack_config) = &config.operation_pack else {
            continue;
        };
        if config.kind != "operation_pack" {
            return Err(WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: "operation_pack configuration is only valid on operation_pack nodes".to_string(),
            });
        }
        for (field, raw) in [
            ("pack_path", pack_config.pack_path.as_str()),
            ("lock_path", pack_config.lock_path.as_str()),
            ("instances_path", pack_config.instances_path.as_str()),
        ] {
            if !crate::operation::runtime::is_clean_absolute_path(raw) {
                return Err(WorkflowFormatError::InvalidOperationConfig {
                    node_id: config.node_id,
                    message: format!(
                        "operation_pack {field} '{raw}' must be a clean absolute path when admitting without a workflow file root"
                    ),
                });
            }
        }
        if let Some(ca_store_path) = pack_config.ca_store_path.as_deref()
            && !crate::operation::runtime::is_clean_absolute_path(ca_store_path)
        {
            return Err(WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: format!(
                    "operation_pack ca_store_path '{ca_store_path}' must be a clean absolute path when admitting without a workflow file root"
                ),
            });
        }
    }
    Ok(())
}

pub(super) fn resolve_portable_operation_pack_paths(
    workflow_path: &Path,
    portable: &mut PortableWorkflow,
) -> Result<(), WorkflowFormatError> {
    resolve_portable_operation_pack_paths_against_root(workflow_root_dir(workflow_path), portable)
}

fn resolve_portable_operation_pack_paths_against_root(
    operation_pack_root: &Path,
    portable: &mut PortableWorkflow,
) -> Result<(), WorkflowFormatError> {
    debug_assert!(!operation_pack_root.as_os_str().is_empty());
    debug_assert!(
        portable
            .configs
            .iter()
            .all(|config| config.operation_pack.is_none() || config.kind == "operation_pack")
    );
    for config in &mut portable.configs {
        let Some(pack_config) = config.operation_pack.as_mut() else {
            continue;
        };
        if config.kind != "operation_pack" {
            return Err(WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message: "operation_pack configuration is only valid on operation_pack nodes".to_string(),
            });
        }
        crate::operation_pack::node::resolve_config_paths_against_root(operation_pack_root, pack_config).map_err(
            |message| WorkflowFormatError::InvalidOperationConfig {
                node_id: config.node_id,
                message,
            },
        )?;
    }
    Ok(())
}

pub(super) fn portable_to_runtime_admitted(
    portable: PortableWorkflow,
    resolved_agent_prompts: &HashMap<u64, String>,
) -> Result<Workflow, WorkflowFormatError> {
    debug_assert!(resolved_agent_prompts.len() <= portable.configs.len());
    debug_assert!(
        resolved_agent_prompts
            .keys()
            .all(|node_id| portable.configs.iter().any(|config| config.node_id == *node_id && config.kind == "agent"))
    );

    let created = parse_timestamp(&portable.meta.created)?;
    let modified = parse_timestamp(&portable.meta.modified)?;
    let timestamp = crate::engine::workflow::WorkflowTimestamp::from_datetime(created);
    let mut workflow = Workflow::new(portable.meta.name.clone(), timestamp);
    workflow.construction_profile = portable.construction_profile;
    workflow.construction_runtime = portable.construction_runtime.clone();
    workflow.meta.description = portable.meta.description.clone();
    workflow.meta.created = created;
    workflow.meta.modified = modified;
    workflow.triggers = portable.triggers.iter().map(portable_trigger_to_trigger).collect::<Result<Vec<_>, _>>()?;
    workflow.signals = portable.signals.clone();
    workflow.continue_as_new = portable.continue_as_new.clone();

    reject_unwired_temporal_policies(&portable)?;
    let (node_id_map, port_id_map) = populate_runtime_nodes(&mut workflow, &portable);
    populate_runtime_configs(&mut workflow, &portable, resolved_agent_prompts, &node_id_map, &port_id_map)?;
    populate_runtime_edges(&mut workflow, &portable, &node_id_map, &port_id_map)?;
    Ok(workflow)
}

fn populate_runtime_nodes(
    workflow: &mut Workflow,
    portable: &PortableWorkflow,
) -> (HashMap<u64, NodeId>, HashMap<u64, PortId>) {
    let mut node_id_map = HashMap::with_capacity(portable.nodes.len());
    let total_ports: usize = portable
        .nodes
        .iter()
        .map(|node| node.input_ports.len().saturating_add(node.output_ports.len()))
        .sum();
    let mut port_id_map = HashMap::with_capacity(total_ports);

    for portable_node in &portable.nodes {
        let input_specs = portable_node
            .input_ports
            .iter()
            .map(|port| PortSpec::new(port.label.clone(), port.type_tag.clone()))
            .collect::<Vec<_>>();
        let output_specs = portable_node
            .output_ports
            .iter()
            .map(|port| PortSpec::new(port.label.clone(), port.type_tag.clone()))
            .collect::<Vec<_>>();
        let new_node_id = workflow.graph.add_node(portable_node.label.clone(), &input_specs, &output_specs);
        if let Some(node) = workflow.graph.node_mut(new_node_id) {
            node.x = portable_node.x;
            node.y = portable_node.y;
            for (old_port, new_port) in portable_node.input_ports.iter().zip(&node.input_ports) {
                port_id_map.insert(old_port.id, new_port.id);
            }
            for (old_port, new_port) in portable_node.output_ports.iter().zip(&node.output_ports) {
                port_id_map.insert(old_port.id, new_port.id);
            }
        }
        node_id_map.insert(portable_node.id, new_node_id);
    }
    (node_id_map, port_id_map)
}

fn populate_runtime_configs(
    workflow: &mut Workflow,
    portable: &PortableWorkflow,
    resolved_agent_prompts: &HashMap<u64, String>,
    node_id_map: &HashMap<u64, NodeId>,
    port_id_map: &HashMap<u64, PortId>,
) -> Result<(), WorkflowFormatError> {
    for config in &portable.configs {
        let new_node_id =
            *node_id_map.get(&config.node_id).ok_or(WorkflowFormatError::UnknownConfigNode(config.node_id))?;
        let mut node_config =
            portable_config_to_node_config(config, resolved_agent_prompts.get(&config.node_id).map(String::as_str))?;
        remap_node_config_expressions(&mut node_config, node_id_map, port_id_map);
        let runner_settings = portable_config_to_runner_settings(config, &node_config);
        workflow.set_node_config(new_node_id, node_config);
        workflow.set_node_credentials(new_node_id, portable_config_to_node_credentials(config)?);
        workflow.set_node_runner_settings(new_node_id, runner_settings);
    }

    let has_config = |node_id: u64| portable.configs.iter().any(|config| config.node_id == node_id);
    if let Some(node) = portable.nodes.iter().find(|node| !has_config(node.id)) {
        return Err(WorkflowFormatError::MissingNodeConfig(node.id));
    }
    Ok(())
}

fn populate_runtime_edges(
    workflow: &mut Workflow,
    portable: &PortableWorkflow,
    node_id_map: &HashMap<u64, NodeId>,
    port_id_map: &HashMap<u64, PortId>,
) -> Result<(), WorkflowFormatError> {
    for edge in &portable.edges {
        let source = *port_id_map.get(&edge.source).ok_or(WorkflowFormatError::UnknownEdgePort(edge.source))?;
        let target = *port_id_map.get(&edge.target).ok_or(WorkflowFormatError::UnknownEdgePort(edge.target))?;
        workflow
            .graph
            .add_edge(source, target)
            .map_err(|error| WorkflowFormatError::InvalidGraph(error.to_string()))?;
    }
    workflow.control_dependencies = portable_control_dependencies(&portable.control_dependencies, node_id_map)?;
    Ok(())
}

/// Control dependencies name portable nodes and admit only unique, non-self runtime orderings.
fn portable_control_dependencies(
    edges: &[PortableEdge],
    node_id_map: &HashMap<u64, NodeId>,
) -> Result<Vec<(u64, u64)>, WorkflowFormatError> {
    let mut admitted = Vec::with_capacity(edges.len());
    let mut seen = HashSet::with_capacity(edges.len());
    for edge in edges {
        let source = node_id_map.get(&edge.source).ok_or(WorkflowFormatError::UnknownConfigNode(edge.source))?.0;
        let target = node_id_map.get(&edge.target).ok_or(WorkflowFormatError::UnknownConfigNode(edge.target))?.0;
        if source == target || !seen.insert((source, target)) {
            return Err(WorkflowFormatError::InvalidGraph("invalid control dependency".into()));
        }
        admitted.push((source, target));
    }
    Ok(admitted)
}

struct ExpressionRemapper<'a> {
    node_id_map: &'a HashMap<u64, NodeId>,
    port_id_map: &'a HashMap<u64, PortId>,
    missing_node_id: u64,
    missing_port_id: u64,
}

impl ExpressionRemapper<'_> {
    fn remap_text(&self, value: &mut String) {
        if !lattice_core::expressions::contains_expression(value) {
            return;
        }
        *value = lattice_core::expressions::rewrite_expression_references(value, |old_node, old_port| {
            let new_node = self.node_id_map.get(&old_node).map_or(self.missing_node_id, |id| id.0);
            let new_port = self.port_id_map.get(&old_port.0).map_or(self.missing_port_id, |id| id.0);
            (new_node, lattice_core::expressions::ExpressionPortId(new_port))
        });
    }

    fn remap_opt(&self, value: &mut Option<String>) {
        if let Some(text) = value.as_mut() {
            self.remap_text(text);
        }
    }

    fn remap_slice(&self, values: &mut [String]) {
        for value in values {
            self.remap_text(value);
        }
    }

    fn remap_map_values(&self, map: &mut HashMap<String, String>) {
        for value in map.values_mut() {
            self.remap_text(value);
        }
    }
}

fn remap_node_config_expressions(
    config: &mut NodeConfig,
    node_id_map: &HashMap<u64, NodeId>,
    port_id_map: &HashMap<u64, PortId>,
) {
    let remapper = ExpressionRemapper {
        node_id_map,
        port_id_map,
        missing_node_id: node_id_map.values().map(|id| id.0).max().unwrap_or(0).saturating_add(1),
        missing_port_id: port_id_map.values().map(|id| id.0).max().unwrap_or(0).saturating_add(1),
    };

    match config {
        NodeConfig::Shell { command, cwd, env, .. } => {
            remapper.remap_text(command);
            remapper.remap_opt(cwd);
            remapper.remap_map_values(env);
        }
        NodeConfig::Http {
            method,
            url,
            headers,
            body,
            ..
        } => {
            remapper.remap_text(method);
            remapper.remap_text(url);
            remapper.remap_map_values(headers);
            remapper.remap_opt(body);
        }
        NodeConfig::File {
            path,
            content,
            allowed_roots,
            ..
        } => {
            remapper.remap_text(path);
            remapper.remap_opt(content);
            remapper.remap_slice(allowed_roots);
        }
        NodeConfig::ImageInput {
            path, allowed_roots, ..
        } => {
            remapper.remap_text(path);
            remapper.remap_slice(allowed_roots);
        }
        NodeConfig::Agent(settings) => {
            remapper.remap_text(&mut settings.prompt);
            remapper.remap_opt(&mut settings.model_hint);
            remapper.remap_text(&mut settings.tool_policy);
            remapper.remap_slice(&mut settings.context_refs);
            remapper.remap_opt(&mut settings.cwd);
            remapper.remap_opt(&mut settings.session);
        }
        NodeConfig::OperationPack(pack_config) => {
            crate::operation_pack::node::remap_node_ids(pack_config, node_id_map, remapper.missing_node_id);
        }
        NodeConfig::Operation(_)
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_)
        | NodeConfig::Approval(_) => {}
    }
}

fn validate_portable_identity(portable: &PortableWorkflow) -> Result<(), WorkflowFormatError> {
    let mut node_ids = HashSet::with_capacity(portable.nodes.len());
    let mut port_ids = HashSet::new();
    let mut config_node_ids = HashSet::with_capacity(portable.configs.len());

    for node in &portable.nodes {
        if !node_ids.insert(node.id) {
            return Err(WorkflowFormatError::DuplicateNodeId(node.id));
        }
        for port in node.input_ports.iter().chain(&node.output_ports) {
            if !port_ids.insert(port.id) {
                return Err(WorkflowFormatError::DuplicatePortId(port.id));
            }
        }
    }

    for config in &portable.configs {
        if !config_node_ids.insert(config.node_id) {
            return Err(WorkflowFormatError::DuplicateConfig(config.node_id));
        }
    }

    validate_portable_temporal_config(portable)?;
    Ok(())
}

fn reject_unwired_temporal_policies(portable: &PortableWorkflow) -> Result<(), WorkflowFormatError> {
    if !portable.hooks.is_empty() {
        return Err(WorkflowFormatError::UnsupportedTemporalConfig(
            "workflow `hooks` are not yet wired into the DAG executor; refusing to silently discard them on import"
                .to_string(),
        ));
    }
    for config in &portable.configs {
        let unwired = [
            (config.retry.is_some(), "retry"),
            (config.heartbeat_timeout_secs.is_some(), "heartbeat_timeout_secs"),
            (config.task_queue.is_some(), "task_queue"),
            (config.compensate_command.is_some(), "compensate_command"),
            (config.scatter.is_some(), "scatter"),
        ];
        for (present, field) in unwired {
            if present {
                return Err(WorkflowFormatError::UnsupportedTemporalConfig(format!(
                    "node {} `{field}` is not yet wired into the DAG executor; refusing to silently discard it on import",
                    config.node_id
                )));
            }
        }
    }
    Ok(())
}

fn validate_portable_temporal_config(portable: &PortableWorkflow) -> Result<(), WorkflowFormatError> {
    for hook in &portable.hooks {
        hook.validate().map_err(|err| WorkflowFormatError::InvalidTemporalConfig(err.to_string()))?;
    }
    let mut seen_signals = std::collections::BTreeSet::new();
    for signal in &portable.signals {
        if signal.name.trim().is_empty() {
            return Err(WorkflowFormatError::InvalidTemporalConfig("signal name must not be empty".to_string()));
        }
        if signal.max_payload_bytes == 0
            || signal.max_payload_bytes > crate::temporal_control::signals::MAX_SIGNAL_PAYLOAD_BYTES
        {
            return Err(WorkflowFormatError::InvalidTemporalConfig(format!(
                "signal `{}` max_payload_bytes must be within 1..={}",
                signal.name,
                crate::temporal_control::signals::MAX_SIGNAL_PAYLOAD_BYTES
            )));
        }
        if !seen_signals.insert(signal.name.clone()) {
            return Err(WorkflowFormatError::InvalidTemporalConfig(format!(
                "duplicate signal declaration `{}`",
                signal.name
            )));
        }
    }
    if let Some(policy) = &portable.continue_as_new {
        policy.validate().map_err(|err| WorkflowFormatError::InvalidTemporalConfig(err.to_string()))?;
    }
    for config in &portable.configs {
        validate_node_temporal_config(config)?;
    }
    Ok(())
}

fn validate_node_temporal_config(config: &super::types::PortableNodeConfig) -> Result<(), WorkflowFormatError> {
    if let Some(retry) = &config.retry {
        retry.validate().map_err(|err| {
            WorkflowFormatError::InvalidTemporalConfig(format!("node {} retry: {err}", config.node_id))
        })?;
    }
    if let Some(timeout) = config.heartbeat_timeout_secs
        && timeout == 0
    {
        return Err(WorkflowFormatError::InvalidTemporalConfig(format!(
            "node {} heartbeat_timeout_secs must be > 0",
            config.node_id
        )));
    }
    if let Some(queue) = &config.task_queue
        && queue.trim().is_empty()
    {
        return Err(WorkflowFormatError::InvalidTemporalConfig(format!(
            "node {} task_queue must not be empty",
            config.node_id
        )));
    }
    if let Some(command) = &config.compensate_command
        && command.trim().is_empty()
    {
        return Err(WorkflowFormatError::InvalidTemporalConfig(format!(
            "node {} compensate_command must not be empty",
            config.node_id
        )));
    }
    if let Some(scatter) = &config.scatter {
        scatter.validate().map_err(|err| {
            WorkflowFormatError::InvalidTemporalConfig(format!("node {} scatter: {err}", config.node_id))
        })?;
    }
    Ok(())
}

fn parse_timestamp(value: &str) -> Result<chrono::DateTime<chrono::Utc>, WorkflowFormatError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&chrono::Utc))
        .map_err(|_| WorkflowFormatError::InvalidTimestamp(value.to_string()))
}
