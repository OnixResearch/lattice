//! Typed workflow node configuration and pure binding resolution for admitted
//! operation packs (`NodeConfig::OperationPack`).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use crate::engine::value::Value;
use crate::engine::value::ValueData;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;
use crate::expressions::ExpressionContext;
use crate::expressions::ExpressionPortId;
use crate::operation::model::SideEffectClass;

pub const DEFAULT_SOURCE_PORT: &str = "result";
pub const NODE_OUTPUT_REF_PREFIX: &str = "$ref:node_output:";
pub const DEFAULT_SEQUENCE: u64 = 1;
pub const DEFAULT_ESTIMATED_TIMEOUT_MS: u64 = 30_000;

fn default_source_port() -> String {
    DEFAULT_SOURCE_PORT.to_string()
}

fn default_arguments_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

const fn default_sequence() -> u64 {
    DEFAULT_SEQUENCE
}

/// Typed binding from an upstream workflow node's structured output port (and
/// optional RFC 6901 JSON pointer) into an operation-pack argument or approval
/// digest without string interpolation or shell-escaping injection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationPackInputBinding {
    pub source_node_id: u64,
    #[serde(default = "default_source_port")]
    pub source_port: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_pointer: Option<String>,
}

/// Configuration for a first-class admitted Operation Pack workflow node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationPackNodeConfig {
    pub pack_path: String,
    pub lock_path: String,
    pub instances_path: String,
    pub instance_id: String,
    pub method: String,
    #[serde(default = "default_arguments_object")]
    pub arguments: serde_json::Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_bindings: BTreeMap<String, OperationPackInputBinding>,
    #[serde(default)]
    pub allow_licenses: Vec<String>,
    #[serde(default)]
    pub confirm_trust_local: bool,
    #[serde(default)]
    pub confirm_read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_approval_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_approval_binding: Option<OperationPackInputBinding>,
    #[serde(default)]
    pub side_effect: SideEffectClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default = "default_sequence")]
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackInputs {
    pub arguments_json: String,
    pub mutation_approval_digest: Option<String>,
    pub prohibited_fragments: Vec<String>,
}

pub type FieldBinding = (String, OperationPackInputBinding);
pub type FieldBindingError = (String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTargetKind {
    Directory,
    RegularFile,
}

#[must_use]
pub fn is_clean_relative_path(raw: &str) -> bool {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.bytes().any(|byte| byte == 0 || byte.is_ascii_control())
    {
        return false;
    }
    raw.split('/').all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

#[must_use]
pub fn is_clean_workflow_path(raw: &str) -> bool {
    crate::operation::runtime::is_clean_absolute_path(raw) || is_clean_relative_path(raw)
}

pub fn validate_observed_file_no_symlinks(raw: &str) -> Result<(), &'static str> {
    if !crate::operation::runtime::is_clean_absolute_path(raw) {
        return Err("operation pack file path must be a clean absolute path without traversal");
    }
    let path = Path::new(raw);
    let mut prefix = std::path::PathBuf::new();
    let components: Vec<_> = path.components().collect();
    for (index, component) in components.iter().enumerate() {
        prefix.push(component.as_os_str());
        let metadata = std::fs::symlink_metadata(&prefix).map_err(|_| "operation pack file is unavailable")?;
        if metadata.file_type().is_symlink() {
            return Err("operation pack path must not contain symlinks");
        }
        let is_last = index + 1 == components.len();
        if is_last {
            if !metadata.is_file() {
                return Err("operation pack path must reference a regular file");
            }
        } else if !metadata.is_dir() {
            return Err("operation pack ancestor path must be a directory");
        }
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| "operation pack file is unavailable")?;
    if canonical != path {
        return Err("operation pack file path is not canonical");
    }
    Ok(())
}

/// Resolve a workflow-relative path against `workflow_root`, failing closed on
/// traversal or symlink components. Clean absolute paths pass through unchanged
/// and are re-verified for symlinks before admission.
pub fn resolve_relative_path_against_root(
    workflow_root: &Path,
    raw: &str,
    target_kind: PathTargetKind,
) -> Result<String, String> {
    if !is_clean_workflow_path(raw) {
        return Err(format!("invalid operation pack path '{raw}': must be clean relative or absolute without traversal"));
    }
    if Path::new(raw).is_absolute() {
        return Ok(raw.to_string());
    }
    let canonical_root = std::fs::canonicalize(workflow_root)
        .map_err(|_| "workflow root directory could not be canonicalized for operation pack path".to_string())?;
    let mut cursor = canonical_root;
    let segments: Vec<&str> = raw.split('/').collect();
    for (index, segment) in segments.iter().enumerate() {
        cursor.push(segment);
        match std::fs::symlink_metadata(&cursor) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(format!("operation pack path '{raw}' traverses a symlink"));
                }
                let is_last = index + 1 == segments.len();
                if is_last {
                    if target_kind == PathTargetKind::Directory && !metadata.is_dir() {
                        return Err(format!("operation pack path '{raw}' is not a directory"));
                    }
                    if target_kind == PathTargetKind::RegularFile && !metadata.is_file() {
                        return Err(format!("operation pack path '{raw}' is not a regular file"));
                    }
                } else if !metadata.is_dir() {
                    return Err(format!("operation pack path '{raw}' has a non-directory ancestor"));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(format!("operation pack path '{raw}' could not be inspected"));
            }
        }
    }
    cursor
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("operation pack path '{raw}' is not valid UTF-8"))
}

pub fn resolve_config_paths_against_root(
    workflow_root: &Path,
    config: &mut OperationPackNodeConfig,
) -> Result<(), String> {
    config.pack_path = resolve_relative_path_against_root(workflow_root, &config.pack_path, PathTargetKind::Directory)?;
    config.lock_path =
        resolve_relative_path_against_root(workflow_root, &config.lock_path, PathTargetKind::RegularFile)?;
    config.instances_path =
        resolve_relative_path_against_root(workflow_root, &config.instances_path, PathTargetKind::RegularFile)?;
    Ok(())
}

/// Parse `"$ref:node_output:<node_id>[:<port_or_pointer>]"` into a typed binding.
///
/// Supported forms:
/// - `"$ref:node_output:1"` -> `(node 1, port "result", whole value)`
/// - `"$ref:node_output:1:/worker/id"` -> `(node 1, port "result", pointer "/worker/id")`
/// - `"$ref:node_output:1:approval_digest"` -> `(node 1, port "approval_digest", whole value)`
/// - `"$ref:node_output:1:payload:/approval/digest"` -> `(node 1, port "payload", pointer "/approval/digest")`
pub fn parse_node_output_ref(raw: &str) -> Result<Option<OperationPackInputBinding>, String> {
    let Some(rest) = raw.strip_prefix(NODE_OUTPUT_REF_PREFIX) else {
        return Ok(None);
    };
    if rest.is_empty() || rest.bytes().any(|byte| byte == 0 || byte.is_ascii_control()) {
        return Err("empty or malformed $ref:node_output reference".to_string());
    }
    let (node_str, tail) = match rest.split_once(':') {
        Some((node_part, after)) => (node_part, Some(after)),
        None => (rest, None),
    };
    let source_node_id = node_str
        .parse::<u64>()
        .map_err(|_| format!("invalid upstream node id '{node_str}' in $ref:node_output reference"))?;
    let (source_port, json_pointer) = match tail {
        None | Some("") => (DEFAULT_SOURCE_PORT.to_string(), None),
        Some(after) if after.starts_with('/') => (DEFAULT_SOURCE_PORT.to_string(), Some(after.to_string())),
        Some(after) => match after.split_once(':') {
            Some((port, ptr)) => {
                if port.trim().is_empty() {
                    return Err("empty source port in $ref:node_output reference".to_string());
                }
                let pointer = if ptr.is_empty() {
                    None
                } else if ptr.starts_with('/') {
                    Some(ptr.to_string())
                } else {
                    return Err(format!("json pointer '{ptr}' in $ref:node_output must start with '/'"));
                };
                (port.to_string(), pointer)
            }
            None => (after.to_string(), None),
        },
    };
    Ok(Some(OperationPackInputBinding {
        source_node_id,
        source_port,
        json_pointer,
    }))
}

#[must_use]
pub fn format_node_output_ref(binding: &OperationPackInputBinding) -> String {
    match (binding.source_port.as_str(), binding.json_pointer.as_deref()) {
        (DEFAULT_SOURCE_PORT, None | Some("")) => format!("{NODE_OUTPUT_REF_PREFIX}{}", binding.source_node_id),
        (DEFAULT_SOURCE_PORT, Some(pointer)) => {
            format!("{NODE_OUTPUT_REF_PREFIX}{}:{pointer}", binding.source_node_id)
        }
        (port, None | Some("")) => format!("{NODE_OUTPUT_REF_PREFIX}{}:{port}", binding.source_node_id),
        (port, Some(pointer)) => format!("{NODE_OUTPUT_REF_PREFIX}{}:{port}:{pointer}", binding.source_node_id),
    }
}

fn validate_binding(field_path: &str, binding: &OperationPackInputBinding, issues: &mut Vec<String>) {
    if binding.source_port.trim().is_empty() {
        issues.push(format!("{field_path}: source_port must not be empty"));
    }
    if let Some(pointer) = &binding.json_pointer
        && !pointer.is_empty()
        && !pointer.starts_with('/')
    {
        issues.push(format!("{field_path}: json_pointer '{pointer}' must be empty or start with '/'"));
    }
}

fn collect_json_refs(
    value: &serde_json::Value,
    field_path: &str,
    out: &mut Vec<FieldBinding>,
    errors: &mut Vec<FieldBindingError>,
) {
    match value {
        serde_json::Value::String(text) => match parse_node_output_ref(text) {
            Ok(Some(binding)) => out.push((field_path.to_string(), binding)),
            Ok(None) => {}
            Err(message) => errors.push((field_path.to_string(), message)),
        },
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_json_refs(item, &format!("{field_path}[{index}]"), out, errors);
            }
        }
        serde_json::Value::Object(entries) => {
            for (key, item) in entries {
                collect_json_refs(item, &format!("{field_path}.{key}"), out, errors);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

/// Extract all upstream node-output bindings declared via `input_bindings`,
/// `mutation_approval_binding`, or `"$ref:node_output:..."` references.
pub fn collect_binding_refs(
    config: &OperationPackNodeConfig,
) -> Result<Vec<FieldBinding>, Vec<FieldBindingError>> {
    let mut bindings = Vec::new();
    let mut errors = Vec::new();
    for (arg_name, binding) in &config.input_bindings {
        let path = format!("operation_pack.input_bindings.{arg_name}");
        if let Some(pointer) = &binding.json_pointer
            && !pointer.is_empty()
            && !pointer.starts_with('/')
        {
            errors.push((path.clone(), format!("json_pointer '{pointer}' must start with '/'")));
            continue;
        }
        bindings.push((path, binding.clone()));
    }
    collect_json_refs(&config.arguments, "operation_pack.arguments", &mut bindings, &mut errors);
    if let Some(binding) = &config.mutation_approval_binding {
        let path = "operation_pack.mutation_approval_binding".to_string();
        if let Some(pointer) = &binding.json_pointer
            && !pointer.is_empty()
            && !pointer.starts_with('/')
        {
            errors.push((path, format!("json_pointer '{pointer}' must start with '/'")));
        } else {
            bindings.push((path, binding.clone()));
        }
    }
    if let Some(raw_digest) = &config.mutation_approval_digest {
        match parse_node_output_ref(raw_digest) {
            Ok(Some(binding)) => bindings.push(("operation_pack.mutation_approval_digest".to_string(), binding)),
            Ok(None) => {}
            Err(message) => errors.push(("operation_pack.mutation_approval_digest".to_string(), message)),
        }
    }
    if errors.is_empty() { Ok(bindings) } else { Err(errors) }
}

/// Validate pure configuration invariants for an `OperationPackNodeConfig`.
#[must_use]
pub fn validate_node_config(config: &OperationPackNodeConfig) -> Vec<String> {
    let mut issues = Vec::new();
    if !is_clean_workflow_path(&config.pack_path) {
        issues.push("operation pack pack_path must be a clean relative or absolute path without traversal".to_string());
    }
    if !is_clean_workflow_path(&config.lock_path) {
        issues.push("operation pack lock_path must be a clean relative or absolute path without traversal".to_string());
    }
    if !is_clean_workflow_path(&config.instances_path) {
        issues.push(
            "operation pack instances_path must be a clean relative or absolute path without traversal".to_string(),
        );
    }
    if !crate::operation::identity::valid_identifier(&config.instance_id) {
        issues.push(format!("operation pack instance_id '{}' is not a valid identifier", config.instance_id));
    }
    if !crate::operation::runtime::pack::valid_pack_identifier(&config.method) {
        issues.push(format!("operation pack method '{}' is not a valid pack identifier", config.method));
    }
    if !config.arguments.is_object() {
        issues.push("operation pack arguments must be a JSON object".to_string());
    }
    if config.allow_licenses.is_empty() || config.allow_licenses.iter().any(|license| license.trim().is_empty()) {
        issues.push("operation pack allow_licenses must contain at least one non-empty SPDX license".to_string());
    }
    if !config.confirm_trust_local {
        issues.push("operation pack node requires explicit confirm_trust_local = true".to_string());
    }
    if config.timeout_secs == Some(0) {
        issues.push("operation pack timeout_secs must be greater than zero when set".to_string());
    }
    if config.sequence > crate::operation_data::MAXIMUM_VERSION_SEQUENCE {
        issues.push("operation pack sequence exceeds maximum version sequence".to_string());
    }
    for (arg_name, binding) in &config.input_bindings {
        if arg_name.trim().is_empty() {
            issues.push("operation pack input_bindings contains an empty argument name".to_string());
        }
        validate_binding(&format!("input_bindings.{arg_name}"), binding, &mut issues);
    }
    if let Some(binding) = &config.mutation_approval_binding {
        validate_binding("mutation_approval_binding", binding, &mut issues);
    }
    if let Err(ref_errors) = collect_binding_refs(config) {
        for (path, message) in ref_errors {
            issues.push(format!("{path}: {message}"));
        }
    }
    validate_side_effect_policy(config, &mut issues);
    issues
}

fn validate_side_effect_policy(config: &OperationPackNodeConfig, issues: &mut Vec<String>) {
    if config.mutation_approval_digest.is_some() && config.mutation_approval_binding.is_some() {
        issues.push(
            "operation pack node cannot specify both mutation_approval_digest and mutation_approval_binding".to_string(),
        );
    }
    let has_mutation_approval = config.mutation_approval_digest.is_some() || config.mutation_approval_binding.is_some();
    match config.side_effect {
        SideEffectClass::ReadOnly => {
            if !config.confirm_read_only {
                issues.push("read-only operation pack node requires confirm_read_only = true".to_string());
            }
            if has_mutation_approval {
                issues.push("read-only operation pack node must not specify mutation approval authority".to_string());
            }
        }
        SideEffectClass::Mutation => {
            if config.confirm_read_only {
                issues.push("mutating operation pack node must not set confirm_read_only = true".to_string());
            }
            if !has_mutation_approval {
                issues.push(
                    "mutating operation pack node requires an explicit mutation_approval_digest or mutation_approval_binding"
                        .to_string(),
                );
            } else if let Some(raw_digest) = &config.mutation_approval_digest
                && !raw_digest.starts_with(NODE_OUTPUT_REF_PREFIX)
                && !crate::operation::identity::validate(raw_digest)
            {
                issues.push("mutating operation pack node mutation_approval_digest must be a valid b3:... digest".to_string());
            }
        }
    }
}

fn remap_json_refs(
    value: &mut serde_json::Value,
    node_id_map: &HashMap<u64, NodeId>,
    missing_node_id: u64,
) {
    match value {
        serde_json::Value::String(text) => {
            if let Ok(Some(mut binding)) = parse_node_output_ref(text) {
                binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
                *text = format_node_output_ref(&binding);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remap_json_refs(item, node_id_map, missing_node_id);
            }
        }
        serde_json::Value::Object(entries) => {
            for item in entries.values_mut() {
                remap_json_refs(item, node_id_map, missing_node_id);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

pub fn remap_node_ids(
    config: &mut OperationPackNodeConfig,
    node_id_map: &HashMap<u64, NodeId>,
    missing_node_id: u64,
) {
    for binding in config.input_bindings.values_mut() {
        binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
    }
    if let Some(binding) = config.mutation_approval_binding.as_mut() {
        binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
    }
    remap_json_refs(&mut config.arguments, node_id_map, missing_node_id);
    if let Some(raw_digest) = config.mutation_approval_digest.as_mut()
        && let Ok(Some(mut binding)) = parse_node_output_ref(raw_digest)
    {
        binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
        *raw_digest = format_node_output_ref(&binding);
    }
}

fn value_to_json(value: &Value) -> Result<serde_json::Value, String> {
    match &value.data {
        ValueData::Json(json) => Ok(json.clone()),
        ValueData::String(text) => Ok(serde_json::Value::String(text.clone())),
        ValueData::ExitCode(code) => Ok(serde_json::Value::Number((*code).into())),
        ValueData::Bytes(_) => Err("binary bytes output cannot be bound directly into JSON pack arguments".to_string()),
        ValueData::Image(_) => Err("image output cannot be bound directly into JSON pack arguments".to_string()),
        ValueData::Error { message, .. } => Err(format!("upstream error value cannot be bound: {message}")),
    }
}

fn resolve_binding_value(
    workflow: &Workflow,
    binding: &OperationPackInputBinding,
    expression_context: &ExpressionContext,
    prohibited_fragments: &mut Vec<String>,
) -> Result<serde_json::Value, String> {
    let source_node = workflow
        .graph
        .node(NodeId(binding.source_node_id))
        .ok_or_else(|| format!("upstream node {} referenced by operation pack binding does not exist", binding.source_node_id))?;
    let source_port = source_node
        .output_ports
        .iter()
        .find(|port| port.label == binding.source_port)
        .ok_or_else(|| {
            format!(
                "upstream node {} has no output port '{}'",
                binding.source_node_id, binding.source_port
            )
        })?;
    let value = expression_context
        .get_value(binding.source_node_id, ExpressionPortId(source_port.id.0))
        .ok_or_else(|| {
            format!(
                "upstream output node {}:{} is unavailable at runtime",
                binding.source_node_id, binding.source_port
            )
        })?;
    prohibited_fragments.extend(value.sensitive_fragments.iter().cloned());
    let json_value = value_to_json(value)?;
    match binding.json_pointer.as_deref() {
        None | Some("") => Ok(json_value),
        Some(pointer) => json_value.pointer(pointer).cloned().ok_or_else(|| {
            format!(
                "json pointer '{}' not found in output of node {}:{}",
                pointer, binding.source_node_id, binding.source_port
            )
        }),
    }
}

fn resolve_json_value(
    workflow: &Workflow,
    value: &serde_json::Value,
    expression_context: &ExpressionContext,
    prohibited_fragments: &mut Vec<String>,
) -> Result<serde_json::Value, String> {
    match value {
        serde_json::Value::String(text) => match parse_node_output_ref(text)? {
            Some(binding) => resolve_binding_value(workflow, &binding, expression_context, prohibited_fragments),
            None => Ok(serde_json::Value::String(text.clone())),
        },
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| resolve_json_value(workflow, item, expression_context, prohibited_fragments))
            .collect::<Result<Vec<_>, _>>()
            .map(serde_json::Value::Array),
        serde_json::Value::Object(entries) => {
            let mut resolved = serde_json::Map::with_capacity(entries.len());
            for (key, item) in entries {
                let value = resolve_json_value(workflow, item, expression_context, prohibited_fragments)?;
                resolved.insert(key.clone(), value);
            }
            Ok(serde_json::Value::Object(resolved))
        }
        other => Ok(other.clone()),
    }
}

/// Resolve all structured upstream JSON bindings and optional mutation approval
/// digest for an `OperationPackNodeConfig` at execution time.
pub fn resolve_runtime_inputs(
    workflow: &Workflow,
    config: &OperationPackNodeConfig,
    expression_context: &ExpressionContext,
) -> Result<ResolvedPackInputs, String> {
    let mut prohibited_fragments = Vec::new();
    let resolved_base = resolve_json_value(workflow, &config.arguments, expression_context, &mut prohibited_fragments)?;
    let serde_json::Value::Object(mut arguments_map) = resolved_base else {
        return Err("operation pack arguments must be a JSON object".to_string());
    };
    for (arg_name, binding) in &config.input_bindings {
        let bound_value = resolve_binding_value(workflow, binding, expression_context, &mut prohibited_fragments)?;
        arguments_map.insert(arg_name.clone(), bound_value);
    }
    let mutation_approval_digest = if let Some(binding) = &config.mutation_approval_binding {
        let bound = resolve_binding_value(workflow, binding, expression_context, &mut prohibited_fragments)?;
        let digest = bound
            .as_str()
            .ok_or_else(|| "bound mutation_approval_binding value must be a JSON string digest".to_string())?
            .to_string();
        if !crate::operation::identity::validate(&digest) {
            return Err("bound mutation approval digest is not a valid b3:... identity".to_string());
        }
        Some(digest)
    } else if let Some(raw_digest) = &config.mutation_approval_digest {
        match parse_node_output_ref(raw_digest)? {
            Some(binding) => {
                let bound = resolve_binding_value(workflow, &binding, expression_context, &mut prohibited_fragments)?;
                let digest = bound
                    .as_str()
                    .ok_or_else(|| "referenced mutation_approval_digest value must be a JSON string".to_string())?
                    .to_string();
                if !crate::operation::identity::validate(&digest) {
                    return Err("referenced mutation approval digest is not a valid b3:... identity".to_string());
                }
                Some(digest)
            }
            None => {
                if !crate::operation::identity::validate(raw_digest) {
                    return Err("mutation_approval_digest is not a valid b3:... identity".to_string());
                }
                Some(raw_digest.clone())
            }
        }
    } else {
        None
    };
    let arguments_json = serde_json::to_string(&serde_json::Value::Object(arguments_map))
        .map_err(|_| "failed to serialize resolved operation pack arguments".to_string())?;
    Ok(ResolvedPackInputs {
        arguments_json,
        mutation_approval_digest,
        prohibited_fragments,
    })
}
