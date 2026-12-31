//! Typed workflow node configuration and pure binding resolution for admitted
//! operation packs (`NodeConfig::OperationPack`).

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use crate::engine::value::ValueData;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;
use crate::expressions::ExpressionContext;
use crate::expressions::ExpressionPortId;
use crate::operation::model::MAXIMUM_OPERATION_BYTES;
use crate::operation::model::SideEffectClass;

pub const DEFAULT_SOURCE_PORT: &str = "result";
pub const NODE_OUTPUT_REF_PREFIX: &str = "$ref:node_output:";
pub const DEFAULT_SEQUENCE: u64 = 1;
pub const DEFAULT_ESTIMATED_TIMEOUT_MS: u64 = 30_000;
pub const MAX_ARGUMENT_RECURSION_DEPTH: usize = 32;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_store_path: Option<String>,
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
        return Err(format!(
            "invalid operation pack path '{raw}': must be clean relative or absolute without traversal"
        ));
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
    if let Some(ca_store_path) = config.ca_store_path.as_deref() {
        config.ca_store_path =
            Some(resolve_relative_path_against_root(workflow_root, ca_store_path, PathTargetKind::Directory)?);
    }
    Ok(())
}

fn validate_source_port_name(port: &str) -> Result<(), &'static str> {
    if port.trim().is_empty()
        || port != port.trim()
        || port.contains('/')
        || port.contains(':')
        || port.bytes().any(|byte| byte == 0 || byte.is_ascii_control())
    {
        return Err("source_port must be a trimmed non-empty port label without '/', ':', or control characters");
    }
    Ok(())
}

/// Parse `"$ref:node_output:<node_id>[:<port_or_pointer>]"` into a typed binding.
///
/// Supported forms:
/// - `"$ref:node_output:1"` -> `(node 1, port "result", whole value)`
/// - `"$ref:node_output:1:/worker/id"` -> `(node 1, port "result", pointer "/worker/id")`
/// - `"$ref:node_output:1:approval_digest"` -> `(node 1, port "approval_digest", whole value)`
/// - `"$ref:node_output:1:payload:/approval/digest"` -> `(node 1, port "payload", pointer
///   "/approval/digest")`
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
                validate_source_port_name(port).map_err(|msg| format!("{msg} in $ref:node_output reference"))?;
                let pointer = if ptr.is_empty() {
                    None
                } else if ptr.starts_with('/') {
                    Some(ptr.to_string())
                } else {
                    return Err(format!("json pointer '{ptr}' in $ref:node_output must start with '/'"));
                };
                (port.to_string(), pointer)
            }
            None => {
                validate_source_port_name(after).map_err(|msg| format!("{msg} in $ref:node_output reference"))?;
                (after.to_string(), None)
            }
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
    if let Err(message) = validate_source_port_name(&binding.source_port) {
        issues.push(format!("{field_path}: {message}"));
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
    depth: usize,
    out: &mut Vec<FieldBinding>,
    errors: &mut Vec<FieldBindingError>,
) {
    if depth > MAX_ARGUMENT_RECURSION_DEPTH {
        errors.push((
            field_path.to_string(),
            format!("operation pack arguments exceed maximum nesting depth of {MAX_ARGUMENT_RECURSION_DEPTH}"),
        ));
        return;
    }
    match value {
        serde_json::Value::String(text) => match parse_node_output_ref(text) {
            Ok(Some(binding)) => out.push((field_path.to_string(), binding)),
            Ok(None) => {}
            Err(message) => errors.push((field_path.to_string(), message)),
        },
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_json_refs(item, &format!("{field_path}[{index}]"), depth.saturating_add(1), out, errors);
            }
        }
        serde_json::Value::Object(entries) => {
            for (key, item) in entries {
                collect_json_refs(item, &format!("{field_path}.{key}"), depth.saturating_add(1), out, errors);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

/// Extract all syntactically valid upstream node-output bindings alongside any
/// malformed sibling binding diagnostics so topology analysis never drops valid
/// edges due to an unrelated malformed binding.
#[must_use]
pub fn collect_binding_refs_lossy(config: &OperationPackNodeConfig) -> (Vec<FieldBinding>, Vec<FieldBindingError>) {
    let mut bindings = Vec::with_capacity(config.input_bindings.len().saturating_add(2));
    let mut errors = Vec::with_capacity(config.input_bindings.len().saturating_add(2));
    for (arg_name, binding) in &config.input_bindings {
        let path = format!("operation_pack.input_bindings.{arg_name}");
        if let Err(message) = validate_source_port_name(&binding.source_port) {
            errors.push((path.clone(), message.to_string()));
            continue;
        }
        if let Some(pointer) = &binding.json_pointer
            && !pointer.is_empty()
            && !pointer.starts_with('/')
        {
            errors.push((path.clone(), format!("json_pointer '{pointer}' must start with '/'")));
            continue;
        }
        bindings.push((path, binding.clone()));
    }
    collect_json_refs(&config.arguments, "operation_pack.arguments", 0, &mut bindings, &mut errors);
    if let Some(binding) = &config.mutation_approval_binding {
        let path = "operation_pack.mutation_approval_binding".to_string();
        if let Err(message) = validate_source_port_name(&binding.source_port) {
            errors.push((path, message.to_string()));
        } else if let Some(pointer) = &binding.json_pointer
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
    (bindings, errors)
}

/// Extract all upstream node-output bindings declared via `input_bindings`,
/// `mutation_approval_binding`, or `"$ref:node_output:..."` references.
pub fn collect_binding_refs(config: &OperationPackNodeConfig) -> Result<Vec<FieldBinding>, Vec<FieldBindingError>> {
    let (bindings, errors) = collect_binding_refs_lossy(config);
    if errors.is_empty() { Ok(bindings) } else { Err(errors) }
}

/// Validate pure configuration invariants for an `OperationPackNodeConfig`.
#[must_use]
pub fn validate_node_config(config: &OperationPackNodeConfig) -> Vec<String> {
    let mut issues = Vec::with_capacity(config.input_bindings.len().saturating_add(16));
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
    if let Some(ca_store_path) = config.ca_store_path.as_deref()
        && !is_clean_workflow_path(ca_store_path)
    {
        issues.push(
            "operation pack ca_store_path must be a clean relative or absolute path without traversal".to_string(),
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
    let argument_keys = config.arguments.as_object();
    for (arg_name, binding) in &config.input_bindings {
        if arg_name.trim().is_empty() {
            issues.push("operation pack input_bindings contains an empty argument name".to_string());
        }
        if argument_keys.is_some_and(|map| map.contains_key(arg_name)) {
            issues.push(format!(
                "operation pack argument '{arg_name}' cannot be specified in both arguments and input_bindings"
            ));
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
            "operation pack node cannot specify both mutation_approval_digest and mutation_approval_binding"
                .to_string(),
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
                issues.push(
                    "mutating operation pack node mutation_approval_digest must be a valid b3:... digest".to_string(),
                );
            }
        }
    }
}

fn remap_json_refs(
    value: &mut serde_json::Value,
    node_id_map: &HashMap<u64, NodeId>,
    missing_node_id: u64,
    depth: usize,
) {
    if depth > MAX_ARGUMENT_RECURSION_DEPTH {
        return;
    }
    match value {
        serde_json::Value::String(text) => {
            if let Ok(Some(mut binding)) = parse_node_output_ref(text) {
                binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
                *text = format_node_output_ref(&binding);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remap_json_refs(item, node_id_map, missing_node_id, depth.saturating_add(1));
            }
        }
        serde_json::Value::Object(entries) => {
            for item in entries.values_mut() {
                remap_json_refs(item, node_id_map, missing_node_id, depth.saturating_add(1));
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

pub fn remap_node_ids(config: &mut OperationPackNodeConfig, node_id_map: &HashMap<u64, NodeId>, missing_node_id: u64) {
    for binding in config.input_bindings.values_mut() {
        binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
    }
    if let Some(binding) = config.mutation_approval_binding.as_mut() {
        binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
    }
    remap_json_refs(&mut config.arguments, node_id_map, missing_node_id, 0);
    if let Some(raw_digest) = config.mutation_approval_digest.as_mut()
        && let Ok(Some(mut binding)) = parse_node_output_ref(raw_digest)
    {
        binding.source_node_id = node_id_map.get(&binding.source_node_id).map_or(missing_node_id, |id| id.0);
        *raw_digest = format_node_output_ref(&binding);
    }
}

fn consume_budget(remaining_budget: &mut usize, bytes: usize) -> Result<(), String> {
    if bytes > *remaining_budget {
        return Err(format!(
            "resolved operation pack arguments exceed maximum budget of {MAXIMUM_OPERATION_BYTES} bytes"
        ));
    }
    *remaining_budget = remaining_budget.saturating_sub(bytes);
    Ok(())
}

fn estimate_and_bound_json_value(
    value: &serde_json::Value,
    depth: usize,
    remaining_budget: &mut usize,
) -> Result<(), String> {
    if depth > MAX_ARGUMENT_RECURSION_DEPTH {
        return Err(format!(
            "resolved operation pack arguments exceed maximum nesting depth of {MAX_ARGUMENT_RECURSION_DEPTH}"
        ));
    }
    match value {
        serde_json::Value::Null => consume_budget(remaining_budget, 4),
        serde_json::Value::Bool(flag) => consume_budget(remaining_budget, if *flag { 4 } else { 5 }),
        serde_json::Value::Number(number) => consume_budget(remaining_budget, number.to_string().len()),
        serde_json::Value::String(text) => consume_budget(remaining_budget, text.len().saturating_add(2)),
        serde_json::Value::Array(items) => {
            consume_budget(remaining_budget, 2)?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    consume_budget(remaining_budget, 1)?;
                }
                estimate_and_bound_json_value(item, depth.saturating_add(1), remaining_budget)?;
            }
            Ok(())
        }
        serde_json::Value::Object(entries) => {
            consume_budget(remaining_budget, 2)?;
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    consume_budget(remaining_budget, 1)?;
                }
                consume_budget(remaining_budget, key.len().saturating_add(3))?;
                estimate_and_bound_json_value(item, depth.saturating_add(1), remaining_budget)?;
            }
            Ok(())
        }
    }
}

fn extract_bound_json(
    value: &crate::engine::value::Value,
    binding: &OperationPackInputBinding,
    depth: usize,
    remaining_budget: &mut usize,
) -> Result<serde_json::Value, String> {
    match (&value.data, binding.json_pointer.as_deref()) {
        (ValueData::Json(json), None | Some("")) => {
            estimate_and_bound_json_value(json, depth, remaining_budget)?;
            Ok(json.clone())
        }
        (ValueData::Json(json), Some(pointer)) => {
            let target = json.pointer(pointer).ok_or_else(|| {
                format!(
                    "json pointer '{}' not found in output of node {}:{}",
                    pointer, binding.source_node_id, binding.source_port
                )
            })?;
            estimate_and_bound_json_value(target, depth, remaining_budget)?;
            Ok(target.clone())
        }
        (ValueData::String(text), None | Some("")) => {
            consume_budget(remaining_budget, text.len().saturating_add(2))?;
            Ok(serde_json::Value::String(text.clone()))
        }
        (ValueData::ExitCode(code), None | Some("")) => {
            consume_budget(remaining_budget, code.to_string().len())?;
            Ok(serde_json::Value::Number((*code).into()))
        }
        (ValueData::String(_) | ValueData::ExitCode(_), Some(pointer)) => Err(format!(
            "json pointer '{}' not found in output of node {}:{}",
            pointer, binding.source_node_id, binding.source_port
        )),
        (ValueData::Bytes(_), _) => {
            Err("binary bytes output cannot be bound directly into JSON pack arguments".to_string())
        }
        (ValueData::Image(_), _) => Err("image output cannot be bound directly into JSON pack arguments".to_string()),
        (ValueData::Error { message, .. }, _) => Err(format!("upstream error value cannot be bound: {message}")),
    }
}

fn resolve_binding_value(
    workflow: &Workflow,
    binding: &OperationPackInputBinding,
    expression_context: &ExpressionContext,
    prohibited_fragments: &mut BTreeSet<String>,
    depth: usize,
    remaining_budget: &mut usize,
) -> Result<serde_json::Value, String> {
    if depth > MAX_ARGUMENT_RECURSION_DEPTH {
        return Err(format!("operation pack arguments exceed maximum nesting depth of {MAX_ARGUMENT_RECURSION_DEPTH}"));
    }
    validate_source_port_name(&binding.source_port).map_err(str::to_string)?;
    let source_node = workflow.graph.node(NodeId(binding.source_node_id)).ok_or_else(|| {
        format!("upstream node {} referenced by operation pack binding does not exist", binding.source_node_id)
    })?;
    let source_port =
        source_node.output_ports.iter().find(|port| port.label == binding.source_port).ok_or_else(|| {
            format!("upstream node {} has no output port '{}'", binding.source_node_id, binding.source_port)
        })?;
    let value = expression_context
        .get_value(binding.source_node_id, ExpressionPortId(source_port.id.0))
        .ok_or_else(|| {
            format!("upstream output node {}:{} is unavailable at runtime", binding.source_node_id, binding.source_port)
        })?;
    prohibited_fragments.extend(value.sensitive_fragments.iter().cloned());
    extract_bound_json(value, binding, depth, remaining_budget)
}

fn resolve_json_object(
    workflow: &Workflow,
    entries: &serde_json::Map<String, serde_json::Value>,
    expression_context: &ExpressionContext,
    prohibited_fragments: &mut BTreeSet<String>,
    depth: usize,
    remaining_budget: &mut usize,
) -> Result<serde_json::Value, String> {
    consume_budget(remaining_budget, 2)?;
    let mut resolved = serde_json::Map::with_capacity(entries.len());
    for (index, (key, item)) in entries.iter().enumerate() {
        if index > 0 {
            consume_budget(remaining_budget, 1)?;
        }
        consume_budget(remaining_budget, key.len().saturating_add(3))?;
        let value = resolve_json_value(
            workflow,
            item,
            expression_context,
            prohibited_fragments,
            depth.saturating_add(1),
            remaining_budget,
        )?;
        resolved.insert(key.clone(), value);
    }
    Ok(serde_json::Value::Object(resolved))
}

fn resolve_json_value(
    workflow: &Workflow,
    value: &serde_json::Value,
    expression_context: &ExpressionContext,
    prohibited_fragments: &mut BTreeSet<String>,
    depth: usize,
    remaining_budget: &mut usize,
) -> Result<serde_json::Value, String> {
    if depth > MAX_ARGUMENT_RECURSION_DEPTH {
        return Err(format!("operation pack arguments exceed maximum nesting depth of {MAX_ARGUMENT_RECURSION_DEPTH}"));
    }
    match value {
        serde_json::Value::String(text) => match parse_node_output_ref(text)? {
            Some(binding) => resolve_binding_value(
                workflow,
                &binding,
                expression_context,
                prohibited_fragments,
                depth,
                remaining_budget,
            ),
            None => {
                consume_budget(remaining_budget, text.len().saturating_add(2))?;
                Ok(serde_json::Value::String(text.clone()))
            }
        },
        serde_json::Value::Array(items) => {
            consume_budget(remaining_budget, 2)?;
            let mut resolved = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    consume_budget(remaining_budget, 1)?;
                }
                resolved.push(resolve_json_value(
                    workflow,
                    item,
                    expression_context,
                    prohibited_fragments,
                    depth.saturating_add(1),
                    remaining_budget,
                )?);
            }
            Ok(serde_json::Value::Array(resolved))
        }
        serde_json::Value::Object(entries) => {
            resolve_json_object(workflow, entries, expression_context, prohibited_fragments, depth, remaining_budget)
        }
        other => {
            estimate_and_bound_json_value(other, depth, remaining_budget)?;
            Ok(other.clone())
        }
    }
}

fn resolve_mutation_approval_digest(
    workflow: &Workflow,
    config: &OperationPackNodeConfig,
    expression_context: &ExpressionContext,
    prohibited_fragments: &mut BTreeSet<String>,
) -> Result<Option<String>, String> {
    let mut approval_budget = MAXIMUM_OPERATION_BYTES;
    if let Some(binding) = &config.mutation_approval_binding {
        let bound = resolve_binding_value(
            workflow,
            binding,
            expression_context,
            prohibited_fragments,
            0,
            &mut approval_budget,
        )?;
        let digest = bound
            .as_str()
            .ok_or_else(|| "bound mutation_approval_binding value must be a JSON string digest".to_string())?
            .to_string();
        if !crate::operation::identity::validate(&digest) {
            return Err("bound mutation approval digest is not a valid b3:... identity".to_string());
        }
        return Ok(Some(digest));
    }
    let Some(raw_digest) = &config.mutation_approval_digest else {
        return Ok(None);
    };
    match parse_node_output_ref(raw_digest)? {
        Some(binding) => {
            let bound = resolve_binding_value(
                workflow,
                &binding,
                expression_context,
                prohibited_fragments,
                0,
                &mut approval_budget,
            )?;
            let digest = bound
                .as_str()
                .ok_or_else(|| "referenced mutation_approval_digest value must be a JSON string".to_string())?
                .to_string();
            if !crate::operation::identity::validate(&digest) {
                return Err("referenced mutation approval digest is not a valid b3:... identity".to_string());
            }
            Ok(Some(digest))
        }
        None => {
            if !crate::operation::identity::validate(raw_digest) {
                return Err("mutation_approval_digest is not a valid b3:... identity".to_string());
            }
            Ok(Some(raw_digest.clone()))
        }
    }
}

/// Resolve all structured upstream JSON bindings and optional mutation approval
/// digest for an `OperationPackNodeConfig` at execution time.
pub fn resolve_runtime_inputs(
    workflow: &Workflow,
    config: &OperationPackNodeConfig,
    expression_context: &ExpressionContext,
) -> Result<ResolvedPackInputs, String> {
    if config.mutation_approval_digest.is_some() && config.mutation_approval_binding.is_some() {
        return Err("operation pack node cannot specify both mutation_approval_digest and mutation_approval_binding"
            .to_string());
    }
    let mut prohibited_fragments = BTreeSet::new();
    let mut remaining_budget = MAXIMUM_OPERATION_BYTES;
    let resolved_base = resolve_json_value(
        workflow,
        &config.arguments,
        expression_context,
        &mut prohibited_fragments,
        0,
        &mut remaining_budget,
    )?;
    let serde_json::Value::Object(mut arguments_map) = resolved_base else {
        return Err("operation pack arguments must be a JSON object".to_string());
    };
    for (arg_name, binding) in &config.input_bindings {
        if arguments_map.contains_key(arg_name) {
            return Err(format!(
                "operation pack argument '{arg_name}' cannot be specified in both arguments and input_bindings"
            ));
        }
        consume_budget(&mut remaining_budget, arg_name.len().saturating_add(4))?;
        let bound_value = resolve_binding_value(
            workflow,
            binding,
            expression_context,
            &mut prohibited_fragments,
            1,
            &mut remaining_budget,
        )?;
        arguments_map.insert(arg_name.clone(), bound_value);
    }
    let mutation_approval_digest =
        resolve_mutation_approval_digest(workflow, config, expression_context, &mut prohibited_fragments)?;
    let arguments_json = serde_json::to_string(&serde_json::Value::Object(arguments_map))
        .map_err(|_| "failed to serialize resolved operation pack arguments".to_string())?;
    if arguments_json.len() > MAXIMUM_OPERATION_BYTES {
        return Err(format!(
            "resolved operation pack arguments exceed maximum size of {MAXIMUM_OPERATION_BYTES} bytes"
        ));
    }
    Ok(ResolvedPackInputs {
        arguments_json,
        mutation_approval_digest,
        prohibited_fragments: prohibited_fragments.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::value::Value;
    use crate::engine::workflow::PortSpec;
    use crate::engine::workflow::WorkflowTimestamp;

    fn sample_config() -> OperationPackNodeConfig {
        OperationPackNodeConfig {
            pack_path: "/tmp/pack".to_string(),
            lock_path: "/tmp/pack.lock.json".to_string(),
            instances_path: "/tmp/instances.ncl".to_string(),
            instance_id: "acme-ro".to_string(),
            method: "inspect_state".to_string(),
            arguments: serde_json::json!({ "query": "seed" }),
            input_bindings: BTreeMap::new(),
            allow_licenses: vec!["Apache-2.0".to_string()],
            confirm_trust_local: true,
            confirm_read_only: true,
            mutation_approval_digest: None,
            mutation_approval_binding: None,
            side_effect: SideEffectClass::ReadOnly,
            timeout_secs: Some(15),
            sequence: 1,
            ca_store_path: None,
        }
    }

    fn workflow_with_producer(output: Value) -> (Workflow, ExpressionContext) {
        let mut wf = Workflow::new("unit-pack-node", WorkflowTimestamp::epoch());
        let producer_id = wf.graph.add_node("producer", &[], &[PortSpec::new("result", "json")]);
        let port_id = wf.graph.node(producer_id).expect("producer node").output_ports[0].id;
        let mut values = HashMap::new();
        values.insert((producer_id.0, ExpressionPortId(port_id.0)), output);
        (wf, ExpressionContext::new(values))
    }

    #[test]
    fn overlapping_arguments_and_input_bindings_fail_validation_and_resolution() {
        let mut cfg = sample_config();
        let (wf, ctx) = workflow_with_producer(Value::from_json(serde_json::json!({ "next": "override" })));
        let producer_id = wf.graph.nodes().next().expect("producer").id.0;
        cfg.input_bindings.insert("query".to_string(), OperationPackInputBinding {
            source_node_id: producer_id,
            source_port: "result".to_string(),
            json_pointer: Some("/next".to_string()),
        });
        let issues = validate_node_config(&cfg);
        assert!(
            issues.iter().any(|issue| issue.contains("both arguments and input_bindings")),
            "expected overlap issue, got: {issues:?}"
        );
        let err = resolve_runtime_inputs(&wf, &cfg, &ctx).expect_err("overlap must fail closed at runtime");
        assert!(err.contains("both arguments and input_bindings"), "err={err}");
    }

    #[test]
    fn dual_mutation_approval_sources_fail_validation_and_resolution() {
        let digest = crate::operation::identity::hash_bytes("test.m3.v1", b"dual");
        let (wf, ctx) = workflow_with_producer(Value::from_json(serde_json::json!({ "digest": digest })));
        let producer_id = wf.graph.nodes().next().expect("producer").id.0;
        let mut cfg = sample_config();
        cfg.side_effect = SideEffectClass::Mutation;
        cfg.confirm_read_only = false;
        cfg.mutation_approval_digest = Some(digest);
        cfg.mutation_approval_binding = Some(OperationPackInputBinding {
            source_node_id: producer_id,
            source_port: "result".to_string(),
            json_pointer: Some("/digest".to_string()),
        });
        let issues = validate_node_config(&cfg);
        assert!(
            issues
                .iter()
                .any(|issue| issue.contains("both mutation_approval_digest and mutation_approval_binding")),
            "issues={issues:?}"
        );
        let err = resolve_runtime_inputs(&wf, &cfg, &ctx).expect_err("dual approval must fail closed");
        assert!(err.contains("both mutation_approval_digest and mutation_approval_binding"), "err={err}");
    }

    #[test]
    fn resolve_runtime_inputs_bounds_recursion_memory_and_deduplicates_prohibited_fragments() {
        // 1. Deduplicates prohibited_fragments deterministically
        let val = Value::from_json(serde_json::json!({ "x": "ok", "y": "ok2" })).with_sensitive_fragments(vec![
            "secret-b".to_string(),
            "secret-a".to_string(),
            "secret-b".to_string(),
        ]);
        let (wf, ctx) = workflow_with_producer(val);
        let producer_id = wf.graph.nodes().next().expect("producer").id.0;
        let mut cfg = sample_config();
        cfg.arguments = serde_json::json!({
            "a": format!("$ref:node_output:{producer_id}:/x"),
            "b": format!("$ref:node_output:{producer_id}:/y"),
        });
        let resolved = resolve_runtime_inputs(&wf, &cfg, &ctx).expect("resolve");
        assert_eq!(resolved.prohibited_fragments, vec!["secret-a".to_string(), "secret-b".to_string()]);

        // 2. Rejects excessive nesting depth
        let mut deep = serde_json::json!("leaf");
        for _ in 0..=MAX_ARGUMENT_RECURSION_DEPTH {
            deep = serde_json::json!([deep]);
        }
        let mut deep_cfg = sample_config();
        deep_cfg.arguments = serde_json::json!({ "nested": deep });
        let err = resolve_runtime_inputs(&wf, &deep_cfg, &ctx).expect_err("excessive depth must fail");
        assert!(err.contains("nesting depth"), "err={err}");

        // 3. Rejects memory amplification exceeding MAXIMUM_OPERATION_BYTES before cloning
        let chunk = "x".repeat(1_048_576);
        let (wf_big, ctx_big) = workflow_with_producer(Value::from_json(serde_json::json!({ "chunk": chunk })));
        let big_producer_id = wf_big.graph.nodes().next().expect("producer").id.0;
        let refs: Vec<serde_json::Value> =
            (0..17).map(|_| serde_json::json!(format!("$ref:node_output:{big_producer_id}:/chunk"))).collect();
        let mut amp_cfg = sample_config();
        amp_cfg.arguments = serde_json::json!({ "items": refs });
        let err = resolve_runtime_inputs(&wf_big, &amp_cfg, &ctx_big).expect_err("budget overflow must fail");
        assert!(err.contains("maximum budget") || err.contains("maximum size"), "err={err}");
    }

    #[test]
    fn parse_node_output_ref_rejects_whitespace_slash_and_colon_in_source_port() {
        for bad in [
            "$ref:node_output:1:   ",
            "$ref:node_output:1: result",
            "$ref:node_output:1:foo/bar",
            "$ref:node_output:1:foo/bar:/ptr",
            "$ref:node_output:1: : /ptr",
        ] {
            assert!(parse_node_output_ref(bad).is_err(), "expected invalid ref to fail: {bad:?}");
        }
        let ok = parse_node_output_ref("$ref:node_output:1:payload:/a/b").expect("valid ref").expect("some");
        assert_eq!(ok.source_node_id, 1);
        assert_eq!(ok.source_port, "payload");
        assert_eq!(ok.json_pointer.as_deref(), Some("/a/b"));
    }

    #[test]
    fn clean_workflow_path_rejects_ascii_control_characters() {
        assert!(!is_clean_workflow_path("/tmp/pack\nline"));
        assert!(!is_clean_workflow_path("/tmp/pack\x1fdir"));
        assert!(!is_clean_workflow_path("/tmp/pack\tdir"));
        assert!(!is_clean_workflow_path("pack\nrel"));
        assert!(is_clean_workflow_path("/tmp/clean-pack"));
        assert!(is_clean_workflow_path("packs/clean-pack"));
    }
}
