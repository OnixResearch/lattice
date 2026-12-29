//! Pure deterministic matrix fan-out expansion for portable Lattice workflows.
//!
//! Lowers declarative `matrix_fanouts` specs into static parallel DAG nodes
//! with content-addressed IDs and an explicit `Merge(All)` join barrier edge so
//! identical inputs always produce bit-for-bit identical `workflow_revision`
//! digests.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use super::PortableEdge;
use super::PortableEnvVar;
use super::PortableNode;
use super::PortableNodeConfig;
use super::PortablePort;
use super::PortableSecretEnvVar;
use super::PortableWorkflow;
use super::WorkflowFormatError;

pub const MAX_MATRIX_FANOUTS: usize = 64;
pub const MAX_MATRIX_ITEMS: usize = 256;

const DEFAULT_ITEM_ENV_VAR: &str = "MATRIX_ITEM";
const DEFAULT_ITEM_KEY_ENV_VAR: &str = "MATRIX_KEY";
const MATRIX_ITEM_NODE_DOMAIN: &[u8] = b"lattice.matrix-fanout.item-node.v1";
const MATRIX_JOIN_NODE_DOMAIN: &[u8] = b"lattice.matrix-fanout.join-node.v1";
const MATRIX_JOIN_PORT_DOMAIN: &[u8] = b"lattice.matrix-fanout.join-port.v1";

// Keep content-addressed IDs inside IEEE-754 safe integer space (< 2^53) and
// well above hand-authored small integer IDs (1..N), with disjoint high bands
// and low 4 bits reserved for per-node port offsets.
const ITEM_ID_BAND: u64 = 0x0001_0000_0000_0000;
const JOIN_NODE_ID_BAND: u64 = 0x0002_0000_0000_0000;
const JOIN_PORT_ID_BAND: u64 = 0x0003_0000_0000_0000;
const PAYLOAD_MASK_ALIGNED_16: u64 = 0x0000_FFFF_FFFF_FFF0;

const STDIN_PORT_OFFSET: u64 = 1;
const STDOUT_PORT_OFFSET: u64 = 2;
const STDERR_PORT_OFFSET: u64 = 3;
const EXIT_PORT_OFFSET: u64 = 4;
const JOIN_OUTPUT_PORT_OFFSET: u64 = 1;

const LAYOUT_BASE_X: i32 = 260;
const LAYOUT_STEP_Y: i32 = 140;
const LAYOUT_JOIN_OFFSET_X: i32 = 320;

/// One target item in a declarative matrix fan-out specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableMatrixItem {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub env: Vec<PortableEnvVar>,
}

/// Declarative matrix fan-out lowered into parallel shell nodes + `Merge(All)` join barrier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableMatrixFanout {
    pub name: String,
    pub items: Vec<PortableMatrixItem>,
    pub command: String,
    #[serde(default = "default_item_env_var")]
    pub item_env_var: String,
    #[serde(default = "default_item_key_env_var")]
    pub item_key_env_var: String,
    #[serde(default)]
    pub cwd: Vec<String>,
    #[serde(default)]
    pub env: Vec<PortableEnvVar>,
    #[serde(default)]
    pub secret_env: Vec<PortableSecretEnvVar>,
    #[serde(default = "super::default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub pipe_stdin: bool,
    #[serde(default)]
    pub cache_policy: String,
    #[serde(default)]
    pub upstream_source_port: Option<u64>,
    #[serde(default)]
    pub downstream_target_port: Option<u64>,
    #[serde(default)]
    pub join_label: Option<String>,
}

fn default_item_env_var() -> String {
    DEFAULT_ITEM_ENV_VAR.to_string()
}

fn default_item_key_env_var() -> String {
    DEFAULT_ITEM_KEY_ENV_VAR.to_string()
}

/// Deterministically expands all declarative `matrix_fanouts` in a portable
/// workflow into static DAG nodes, `Merge(All)` join barriers, and edges.
pub fn expand_matrix_fanouts(mut portable: PortableWorkflow) -> Result<PortableWorkflow, WorkflowFormatError> {
    if portable.matrix_fanouts.is_empty() {
        return Ok(portable);
    }
    if portable.matrix_fanouts.len() > MAX_MATRIX_FANOUTS {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: String::new(),
            message: format!(
                "workflow declares {} matrix fan-outs, exceeding maximum {}",
                portable.matrix_fanouts.len(),
                MAX_MATRIX_FANOUTS
            ),
        });
    }

    let mut used_node_ids: BTreeSet<u64> = portable.nodes.iter().map(|node| node.id).collect();
    let mut used_port_ids: BTreeSet<u64> = portable
        .nodes
        .iter()
        .flat_map(|node| node.input_ports.iter().chain(&node.output_ports).map(|port| port.id))
        .collect();

    let mut fanouts = std::mem::take(&mut portable.matrix_fanouts);
    let mut seen_names = BTreeSet::new();
    for fanout in &fanouts {
        if fanout.name.trim().is_empty() {
            return Err(WorkflowFormatError::InvalidMatrixFanout {
                name: fanout.name.clone(),
                message: "matrix fan-out name must not be empty".to_string(),
            });
        }
        if !seen_names.insert(fanout.name.clone()) {
            return Err(WorkflowFormatError::InvalidMatrixFanout {
                name: fanout.name.clone(),
                message: "duplicate matrix fan-out name".to_string(),
            });
        }
    }
    fanouts.sort_by(|left, right| left.name.cmp(&right.name));

    for (fanout_index, fanout) in fanouts.into_iter().enumerate() {
        expand_one_fanout(&mut portable, fanout, fanout_index, &mut used_node_ids, &mut used_port_ids)?;
    }

    Ok(portable)
}

fn expand_one_fanout(
    portable: &mut PortableWorkflow,
    mut fanout: PortableMatrixFanout,
    fanout_index: usize,
    used_node_ids: &mut BTreeSet<u64>,
    used_port_ids: &mut BTreeSet<u64>,
) -> Result<(), WorkflowFormatError> {
    validate_fanout(&fanout, used_port_ids)?;

    let mut items = std::mem::take(&mut fanout.items);
    items.sort_by(|left, right| left.key.cmp(&right.key));

    let join_node_id = derive_join_node_id(&fanout.name, &items);
    let join_output_port_id = join_node_id + JOIN_OUTPUT_PORT_OFFSET;
    reserve_node_id(used_node_ids, join_node_id, &fanout.name)?;
    reserve_port_id(used_port_ids, join_output_port_id, &fanout.name)?;

    let base_x = LAYOUT_BASE_X.saturating_add(
        i32::try_from(fanout_index).unwrap_or(0).saturating_mul(LAYOUT_JOIN_OFFSET_X.saturating_mul(2)),
    );

    let mut join_input_ports = Vec::with_capacity(items.len());
    let mut join_required_inputs = Vec::with_capacity(items.len());

    for (item_index, item) in items.iter().enumerate() {
        let item_node_id = derive_content_id(MATRIX_ITEM_NODE_DOMAIN, ITEM_ID_BAND, &[
            fanout.name.as_str(),
            item.key.as_str(),
            item.value.as_str(),
        ]);
        let stdin_port_id = item_node_id + STDIN_PORT_OFFSET;
        let stdout_port_id = item_node_id + STDOUT_PORT_OFFSET;
        let stderr_port_id = item_node_id + STDERR_PORT_OFFSET;
        let exit_port_id = item_node_id + EXIT_PORT_OFFSET;

        reserve_node_id(used_node_ids, item_node_id, &fanout.name)?;
        for port_id in [stdin_port_id, stdout_port_id, stderr_port_id, exit_port_id] {
            reserve_port_id(used_port_ids, port_id, &fanout.name)?;
        }

        let join_input_port_id = derive_content_id(MATRIX_JOIN_PORT_DOMAIN, JOIN_PORT_ID_BAND, &[
            fanout.name.as_str(),
            item.key.as_str(),
            item.value.as_str(),
        ]);
        reserve_port_id(used_port_ids, join_input_port_id, &fanout.name)?;

        let y = i32::try_from(item_index).unwrap_or(0).saturating_mul(LAYOUT_STEP_Y);
        portable.nodes.push(PortableNode {
            id: item_node_id,
            label: format!("{}[{}]", fanout.name, item.key),
            x: base_x,
            y,
            input_ports: vec![PortablePort {
                id: stdin_port_id,
                label: "stdin".to_string(),
                type_tag: "string".to_string(),
            }],
            output_ports: vec![
                PortablePort {
                    id: stdout_port_id,
                    label: "stdout".to_string(),
                    type_tag: "string".to_string(),
                },
                PortablePort {
                    id: stderr_port_id,
                    label: "stderr".to_string(),
                    type_tag: "string".to_string(),
                },
                PortablePort {
                    id: exit_port_id,
                    label: "exit".to_string(),
                    type_tag: "exitcode".to_string(),
                },
            ],
        });

        let env = build_item_env(&fanout, item);
        portable.configs.push(PortableNodeConfig {
            node_id: item_node_id,
            kind: "shell".to_string(),
            runtime_kind: String::new(),
            runtime_key: String::new(),
            effect_policy: String::new(),
            cache_policy: fanout.cache_policy.clone(),
            retry_policy: String::new(),
            artifact_policy: String::new(),
            command: fanout.command.clone(),
            cwd: fanout.cwd.clone(),
            env,
            secret_env: fanout.secret_env.clone(),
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
            timeout_secs: fanout.timeout_secs,
            pipe_stdin: fanout.pipe_stdin,
            retry: None,
            heartbeat_timeout_secs: None,
            task_queue: None,
            compensate_command: None,
            scatter: None,
        });

        if let Some(upstream_source_port) = fanout.upstream_source_port {
            portable.edges.push(PortableEdge {
                source: upstream_source_port,
                target: stdin_port_id,
            });
        }

        portable.edges.push(PortableEdge {
            source: stdout_port_id,
            target: join_input_port_id,
        });

        join_input_ports.push(PortablePort {
            id: join_input_port_id,
            label: item.key.clone(),
            type_tag: "any".to_string(),
        });
        join_required_inputs.push(item.key.clone());
    }

    let join_label = fanout
        .join_label
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| format!("{}-join", fanout.name));

    portable.nodes.push(PortableNode {
        id: join_node_id,
        label: join_label,
        x: base_x.saturating_add(LAYOUT_JOIN_OFFSET_X),
        y: 0,
        input_ports: join_input_ports,
        output_ports: vec![PortablePort {
            id: join_output_port_id,
            label: crate::control_flow::merge_output_port_label().to_string(),
            type_tag: "any".to_string(),
        }],
    });

    portable.configs.push(PortableNodeConfig {
        node_id: join_node_id,
        kind: "merge".to_string(),
        runtime_kind: String::new(),
        runtime_key: String::new(),
        effect_policy: String::new(),
        cache_policy: String::new(),
        retry_policy: String::new(),
        artifact_policy: String::new(),
        command: String::new(),
        cwd: Vec::new(),
        env: Vec::new(),
        secret_env: Vec::new(),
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
        merge_policy: "all".to_string(),
        merge_required_inputs: join_required_inputs,
        subworkflow_name: String::new(),
        subworkflow_input_mappings: Vec::new(),
        subworkflow_output_mappings: Vec::new(),
        approval: Vec::new(),
        operation_plan: Vec::new(),
        mantle_operation: None,
        operation_pack: None,
        timeout_secs: super::default_timeout_secs(),
        pipe_stdin: false,
        retry: None,
        heartbeat_timeout_secs: None,
        task_queue: None,
        compensate_command: None,
        scatter: None,
    });

    if let Some(downstream_target_port) = fanout.downstream_target_port {
        portable.edges.push(PortableEdge {
            source: join_output_port_id,
            target: downstream_target_port,
        });
    }

    Ok(())
}

fn validate_fanout(fanout: &PortableMatrixFanout, existing_ports: &BTreeSet<u64>) -> Result<(), WorkflowFormatError> {
    if fanout.items.is_empty() {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: "matrix fan-out must contain at least one item".to_string(),
        });
    }
    if fanout.items.len() > MAX_MATRIX_ITEMS {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: format!(
                "matrix fan-out contains {} items, exceeding maximum {}",
                fanout.items.len(),
                MAX_MATRIX_ITEMS
            ),
        });
    }
    if fanout.command.trim().is_empty() {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: "matrix fan-out command must not be empty".to_string(),
        });
    }
    if fanout.item_env_var.trim().is_empty() || fanout.item_key_env_var.trim().is_empty() {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: "matrix fan-out item_env_var and item_key_env_var must not be empty".to_string(),
        });
    }
    if fanout.item_env_var == fanout.item_key_env_var {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: "matrix fan-out item_env_var and item_key_env_var must differ".to_string(),
        });
    }
    if fanout.cwd.len() > 1 {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: "matrix fan-out cwd must contain at most one entry".to_string(),
        });
    }
    if let Some(source_port) = fanout.upstream_source_port
        && !existing_ports.contains(&source_port)
    {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: format!("upstream_source_port {source_port} does not exist"),
        });
    }
    if let Some(target_port) = fanout.downstream_target_port
        && !existing_ports.contains(&target_port)
    {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout.name.clone(),
            message: format!("downstream_target_port {target_port} does not exist"),
        });
    }

    let mut seen_keys = BTreeSet::new();
    for item in &fanout.items {
        if item.key.trim().is_empty() {
            return Err(WorkflowFormatError::InvalidMatrixFanout {
                name: fanout.name.clone(),
                message: "matrix fan-out item key must not be empty".to_string(),
            });
        }
        if !seen_keys.insert(item.key.as_str()) {
            return Err(WorkflowFormatError::InvalidMatrixFanout {
                name: fanout.name.clone(),
                message: format!("duplicate matrix fan-out item key `{}`", item.key),
            });
        }
    }
    Ok(())
}

fn build_item_env(fanout: &PortableMatrixFanout, item: &PortableMatrixItem) -> Vec<PortableEnvVar> {
    let mut merged = BTreeMap::new();
    for entry in &fanout.env {
        merged.insert(entry.key.clone(), entry.value.clone());
    }
    for entry in &item.env {
        merged.insert(entry.key.clone(), entry.value.clone());
    }
    merged.insert(fanout.item_env_var.clone(), item.value.clone());
    merged.insert(fanout.item_key_env_var.clone(), item.key.clone());
    merged.into_iter().map(|(key, value)| PortableEnvVar { key, value }).collect()
}

fn reserve_node_id(used: &mut BTreeSet<u64>, node_id: u64, fanout_name: &str) -> Result<(), WorkflowFormatError> {
    if !used.insert(node_id) {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout_name.to_string(),
            message: format!("content-addressed matrix node id {node_id} collided with an existing node"),
        });
    }
    Ok(())
}

fn reserve_port_id(used: &mut BTreeSet<u64>, port_id: u64, fanout_name: &str) -> Result<(), WorkflowFormatError> {
    if !used.insert(port_id) {
        return Err(WorkflowFormatError::InvalidMatrixFanout {
            name: fanout_name.to_string(),
            message: format!("content-addressed matrix port id {port_id} collided with an existing port"),
        });
    }
    Ok(())
}

fn derive_content_id(domain: &[u8], band: u64, parts: &[&str]) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    for part in parts {
        let len = u64::try_from(part.len()).unwrap_or(u64::MAX);
        hasher.update(&len.to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let raw = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    band | (raw & PAYLOAD_MASK_ALIGNED_16)
}

fn derive_join_node_id(fanout_name: &str, sorted_items: &[PortableMatrixItem]) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(MATRIX_JOIN_NODE_DOMAIN);
    let name_len = u64::try_from(fanout_name.len()).unwrap_or(u64::MAX);
    hasher.update(&name_len.to_le_bytes());
    hasher.update(fanout_name.as_bytes());
    let count = u64::try_from(sorted_items.len()).unwrap_or(u64::MAX);
    hasher.update(&count.to_le_bytes());
    for item in sorted_items {
        let key_len = u64::try_from(item.key.len()).unwrap_or(u64::MAX);
        hasher.update(&key_len.to_le_bytes());
        hasher.update(item.key.as_bytes());
        let value_len = u64::try_from(item.value.len()).unwrap_or(u64::MAX);
        hasher.update(&value_len.to_le_bytes());
        hasher.update(item.value.as_bytes());
    }
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let raw = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    JOIN_NODE_ID_BAND | (raw & PAYLOAD_MASK_ALIGNED_16)
}
