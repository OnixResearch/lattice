//! Pillar #4: Compile-time typed edge contracts and physical quantity-unit checking.
//!
//! Extracts optional `@output_schema:<id>`, `@input_schema:<id>`,
//! `@output_unit:<dim:unit>`, `@input_unit:<dim:unit>`, and
//! `@convert_unit:<src_dim:src_unit>-><dst_dim:dst_unit>` annotations (as well as
//! explicit JSON metadata / environment bindings) from nodes and validates every
//! directed edge in the workflow graph.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use super::WorkflowTopology;
use super::lint::ShiftLeftDiagnostic;
use super::lint::ShiftLeftDiagnosticCode;
use super::lint::ShiftLeftSeverity;
use crate::engine::workflow::Node;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;

const OUTPUT_SCHEMA_TAG: &str = "@output_schema";
const INPUT_SCHEMA_TAG: &str = "@input_schema";
const OUTPUT_UNIT_TAG: &str = "@output_unit";
const INPUT_UNIT_TAG: &str = "@input_unit";
const CONVERT_UNIT_TAG: &str = "@convert_unit";
const UNIT_CONVERSION_TAG: &str = "@unit_conversion";

/// Physical dimension + unit pair (e.g., `length:meter`, `time:ms`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QuantitySpec {
    pub dimension: String,
    pub unit: String,
}

impl QuantitySpec {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (dimension, unit) = match trimmed.split_once(':') {
            Some((dim, unit)) => (dim.trim().to_ascii_lowercase(), unit.trim().to_ascii_lowercase()),
            None => (String::new(), trimmed.to_ascii_lowercase()),
        };
        if unit.is_empty() {
            return None;
        }
        Some(Self { dimension, unit })
    }

    #[must_use]
    pub fn canonical_text(&self) -> String {
        if self.dimension.is_empty() {
            self.unit.clone()
        } else {
            format!("{}:{}", self.dimension, self.unit)
        }
    }
}

/// Explicit declared conversion between two physical quantity units.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnitConversionSpec {
    pub from: QuantitySpec,
    pub to: QuantitySpec,
}

impl UnitConversionSpec {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (from_raw, to_raw) = trimmed.split_once("->")?;
        let from = QuantitySpec::parse(from_raw)?;
        let to = QuantitySpec::parse(to_raw)?;
        Some(Self { from, to })
    }
}

/// Parsed edge contract declarations for one node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeContractSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_unit: Option<QuantitySpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_unit: Option<QuantitySpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub port_output_schemas: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub port_input_schemas: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub port_output_units: BTreeMap<String, QuantitySpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub port_input_units: BTreeMap<String, QuantitySpec>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unit_conversions: BTreeSet<UnitConversionSpec>,
}

impl EdgeContractSpec {
    #[must_use]
    pub fn output_schema_for_port(&self, port_label: &str) -> Option<&str> {
        self.port_output_schemas.get(port_label).or(self.output_schema.as_ref()).map(String::as_str)
    }

    #[must_use]
    pub fn input_schema_for_port(&self, port_label: &str) -> Option<&str> {
        self.port_input_schemas.get(port_label).or(self.input_schema.as_ref()).map(String::as_str)
    }

    #[must_use]
    pub fn output_unit_for_port(&self, port_label: &str) -> Option<&QuantitySpec> {
        self.port_output_units.get(port_label).or(self.output_unit.as_ref())
    }

    #[must_use]
    pub fn input_unit_for_port(&self, port_label: &str) -> Option<&QuantitySpec> {
        self.port_input_units.get(port_label).or(self.input_unit.as_ref())
    }

    #[must_use]
    pub fn has_conversion(&self, from: &QuantitySpec, to: &QuantitySpec) -> bool {
        self.unit_conversions.iter().any(|conversion| &conversion.from == from && &conversion.to == to)
    }
}

/// Extract typed schema and physical-unit annotations declared on a workflow node.
#[must_use]
pub fn extract_node_edge_contract(workflow: &Workflow, node: &Node) -> EdgeContractSpec {
    let mut spec = EdgeContractSpec::default();
    parse_annotations_from_text(&node.label, &mut spec);

    for port in &node.output_ports {
        parse_annotations_from_text(&port.label, &mut spec);
        parse_annotations_from_text(&port.type_tag, &mut spec);
    }
    for port in &node.input_ports {
        parse_annotations_from_text(&port.label, &mut spec);
        parse_annotations_from_text(&port.type_tag, &mut spec);
    }

    if let Some(runner) = workflow.node_runner_settings(node.id) {
        parse_text_or_json(&runner.artifact_policy, &mut spec);
        parse_text_or_json(&runner.effect_policy, &mut spec);
        parse_text_or_json(&runner.cache_policy, &mut spec);
    }

    if let Some(config) = workflow.node_config(node.id) {
        extract_from_node_config(config, &mut spec);
    }

    spec
}

/// Validate all directed edges in `workflow` for schema and quantity-unit compatibility.
#[must_use]
pub fn check_edge_contracts(workflow: &Workflow) -> Vec<ShiftLeftDiagnostic> {
    let topology = WorkflowTopology::from_workflow(workflow);
    check_edge_contracts_with_topology(workflow, &topology)
}

#[derive(Default)]
struct ReportedEdgeMismatches {
    schemas: BTreeSet<(NodeId, NodeId, String, String)>,
    units: BTreeSet<(NodeId, NodeId, QuantitySpec, QuantitySpec)>,
}

pub(crate) fn check_edge_contracts_with_topology(
    workflow: &Workflow,
    topology: &WorkflowTopology,
) -> Vec<ShiftLeftDiagnostic> {
    let mut contracts: BTreeMap<NodeId, EdgeContractSpec> = BTreeMap::new();
    for node in workflow.graph.nodes() {
        contracts.insert(node.id, extract_node_edge_contract(workflow, node));
    }

    let mut diagnostics = Vec::new();
    let mut reported = ReportedEdgeMismatches::default();
    for edge in &topology.data_edges {
        check_data_edge_contract(topology, &contracts, edge, &mut reported, &mut diagnostics);
    }
    for binding in &topology.implicit_binding_edges {
        check_implicit_binding_contract(topology, &contracts, binding, &mut reported, &mut diagnostics);
    }

    diagnostics
}

struct EdgeEndpointPair<'a> {
    source_node: NodeId,
    target_node: NodeId,
    src_name: &'a str,
    src_port: &'a str,
    dst_name: &'a str,
    dst_port: &'a str,
}

fn check_data_edge_contract(
    topology: &WorkflowTopology,
    contracts: &BTreeMap<NodeId, EdgeContractSpec>,
    edge: &super::ResolvedEdge,
    reported: &mut ReportedEdgeMismatches,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) {
    let (Some(src_contract), Some(dst_contract)) = (contracts.get(&edge.source_node), contracts.get(&edge.target_node))
    else {
        return;
    };
    let src_name = topology.display_name(edge.source_node);
    let dst_name = topology.display_name(edge.target_node);
    let pair = EdgeEndpointPair {
        source_node: edge.source_node,
        target_node: edge.target_node,
        src_name: &src_name,
        src_port: &edge.source_port_label,
        dst_name: &dst_name,
        dst_port: &edge.target_port_label,
    };
    if let (Some(src_schema), Some(dst_schema)) = (
        src_contract.output_schema_for_port(&edge.source_port_label),
        dst_contract.input_schema_for_port(&edge.target_port_label),
    ) && src_schema != dst_schema
    {
        reported.schemas.insert((
            edge.source_node,
            edge.target_node,
            src_schema.to_string(),
            dst_schema.to_string(),
        ));
        diagnostics.push(schema_mismatch_diagnostic(&pair, src_schema, dst_schema));
    }
    if let (Some(src_unit), Some(dst_unit)) = (
        src_contract.output_unit_for_port(&edge.source_port_label),
        dst_contract.input_unit_for_port(&edge.target_port_label),
    ) && src_unit != dst_unit
        && !src_contract.has_conversion(src_unit, dst_unit)
        && !dst_contract.has_conversion(src_unit, dst_unit)
    {
        reported.units.insert((
            edge.source_node,
            edge.target_node,
            src_unit.clone(),
            dst_unit.clone(),
        ));
        diagnostics.push(unit_mismatch_diagnostic(&pair, src_unit, dst_unit));
    }
}

fn resolve_implicit_schema_pair<'a>(
    src_contract: &'a EdgeContractSpec,
    dst_contract: &'a EdgeContractSpec,
    binding: &super::ImplicitBindingEdge,
    target_arg: &str,
) -> Option<(&'a str, &'a str, bool)> {
    let src_specific = binding
        .json_pointer
        .as_deref()
        .and_then(|ptr| src_contract.port_output_schemas.get(ptr).map(String::as_str))
        .or_else(|| src_contract.port_output_schemas.get(&binding.source_port_label).map(String::as_str));
    let src_schema = src_specific.or(src_contract.output_schema.as_deref())?;
    let dst_specific = dst_contract
        .port_input_schemas
        .get(target_arg)
        .map(String::as_str)
        .or_else(|| dst_contract.port_input_schemas.get(&binding.target_field_path).map(String::as_str));
    let dst_schema = dst_specific.or(dst_contract.input_schema.as_deref())?;
    Some((src_schema, dst_schema, src_specific.is_none() || dst_specific.is_none()))
}

fn resolve_implicit_unit_pair<'a>(
    src_contract: &'a EdgeContractSpec,
    dst_contract: &'a EdgeContractSpec,
    binding: &super::ImplicitBindingEdge,
    target_arg: &str,
) -> Option<(&'a QuantitySpec, &'a QuantitySpec, bool)> {
    let src_specific = binding
        .json_pointer
        .as_deref()
        .and_then(|ptr| src_contract.port_output_units.get(ptr))
        .or_else(|| src_contract.port_output_units.get(&binding.source_port_label));
    let src_unit = src_specific.or(src_contract.output_unit.as_ref())?;
    let dst_specific = dst_contract
        .port_input_units
        .get(target_arg)
        .or_else(|| dst_contract.port_input_units.get(&binding.target_field_path));
    let dst_unit = dst_specific.or(dst_contract.input_unit.as_ref())?;
    Some((src_unit, dst_unit, src_specific.is_none() || dst_specific.is_none()))
}

fn check_implicit_binding_contract(
    topology: &WorkflowTopology,
    contracts: &BTreeMap<NodeId, EdgeContractSpec>,
    binding: &super::ImplicitBindingEdge,
    reported: &mut ReportedEdgeMismatches,
    diagnostics: &mut Vec<ShiftLeftDiagnostic>,
) {
    let (Some(src_contract), Some(dst_contract)) =
        (contracts.get(&binding.source_node), contracts.get(&binding.target_node))
    else {
        return;
    };
    let src_name = topology.display_name(binding.source_node);
    let dst_name = topology.display_name(binding.target_node);
    let target_arg = binding
        .target_field_path
        .strip_prefix("operation_pack.input_bindings.")
        .or_else(|| binding.target_field_path.strip_prefix("operation_pack.arguments."))
        .unwrap_or(&binding.target_field_path);
    let src_label = match binding.json_pointer.as_deref() {
        Some(pointer) if !pointer.is_empty() => format!("{}:{pointer}", binding.source_port_label),
        _ => binding.source_port_label.clone(),
    };
    let pair = EdgeEndpointPair {
        source_node: binding.source_node,
        target_node: binding.target_node,
        src_name: &src_name,
        src_port: &src_label,
        dst_name: &dst_name,
        dst_port: target_arg,
    };
    if let Some((src_schema, dst_schema, used_fallback)) =
        resolve_implicit_schema_pair(src_contract, dst_contract, binding, target_arg)
        && src_schema != dst_schema
    {
        let key = (binding.source_node, binding.target_node, src_schema.to_string(), dst_schema.to_string());
        if !used_fallback || reported.schemas.insert(key) {
            diagnostics.push(schema_mismatch_diagnostic(&pair, src_schema, dst_schema));
        }
    }
    if let Some((src_unit, dst_unit, used_fallback)) =
        resolve_implicit_unit_pair(src_contract, dst_contract, binding, target_arg)
        && src_unit != dst_unit
        && !src_contract.has_conversion(src_unit, dst_unit)
        && !dst_contract.has_conversion(src_unit, dst_unit)
    {
        let key = (binding.source_node, binding.target_node, src_unit.clone(), dst_unit.clone());
        if !used_fallback || reported.units.insert(key) {
            diagnostics.push(unit_mismatch_diagnostic(&pair, src_unit, dst_unit));
        }
    }
}

fn schema_mismatch_diagnostic(pair: &EdgeEndpointPair<'_>, src_schema: &str, dst_schema: &str) -> ShiftLeftDiagnostic {
    ShiftLeftDiagnostic {
        severity: ShiftLeftSeverity::Fatal,
        code: ShiftLeftDiagnosticCode::EdgeContractMismatch,
        node_id: Some(pair.target_node),
        node_label: Some(pair.dst_name.to_string()),
        edge_source: Some(pair.source_node),
        edge_target: Some(pair.target_node),
        message: format!(
            "edge '{}' ({}) -> '{}' ({}) has incompatible schemas: producer emits '{src_schema}' but consumer expects '{dst_schema}'",
            pair.src_name, pair.src_port, pair.dst_name, pair.dst_port
        ),
        remediation: Some(format!(
            "align @output_schema/@input_schema on '{}' -> '{}' or insert a typed adapter node converting '{src_schema}' to '{dst_schema}'",
            pair.src_name, pair.dst_name
        )),
    }
}

fn unit_mismatch_diagnostic(
    pair: &EdgeEndpointPair<'_>,
    src_unit: &QuantitySpec,
    dst_unit: &QuantitySpec,
) -> ShiftLeftDiagnostic {
    let src_text = src_unit.canonical_text();
    let dst_text = dst_unit.canonical_text();
    ShiftLeftDiagnostic {
        severity: ShiftLeftSeverity::Fatal,
        code: ShiftLeftDiagnosticCode::EdgeUnitMismatch,
        node_id: Some(pair.target_node),
        node_label: Some(pair.dst_name.to_string()),
        edge_source: Some(pair.source_node),
        edge_target: Some(pair.target_node),
        message: format!(
            "edge '{}' ({}) -> '{}' ({}) has incompatible quantity units: producer emits '{src_text}' but consumer expects '{dst_text}' without a declared conversion",
            pair.src_name, pair.src_port, pair.dst_name, pair.dst_port
        ),
        remediation: Some(format!(
            "insert a unit-conversion step or declare '@convert_unit:{src_text}->{dst_text}' on an explicit conversion boundary"
        )),
    }
}

fn extract_from_node_config(config: &NodeConfig, spec: &mut EdgeContractSpec) {
    match config {
        NodeConfig::Shell { command, env, .. } => {
            parse_text_or_json(command, spec);
            let mut sorted_env: Vec<(&String, &String)> = env.iter().collect();
            sorted_env.sort_by(|left, right| left.0.cmp(right.0));
            for (key, value) in sorted_env {
                extract_from_kv_binding(key, value, spec);
            }
        }
        NodeConfig::Http { headers, body, .. } => {
            let mut sorted_headers: Vec<(&String, &String)> = headers.iter().collect();
            sorted_headers.sort_by(|left, right| left.0.cmp(right.0));
            for (key, value) in sorted_headers {
                extract_from_kv_binding(key, value, spec);
            }
            if let Some(body) = body {
                parse_text_or_json(body, spec);
            }
        }
        NodeConfig::File { content, .. } => {
            if let Some(content) = content {
                parse_text_or_json(content, spec);
            }
        }
        NodeConfig::Agent(settings) => {
            parse_text_or_json(&settings.prompt, spec);
            for reference in &settings.context_refs {
                parse_annotations_from_text(reference, spec);
            }
        }
        NodeConfig::Operation(plan) => {
            extract_from_json_map(&plan.arguments, spec);
            extract_from_json_map(&plan.target, spec);
        }
        NodeConfig::OperationPack(pack_config) => {
            if let Some(entries) = pack_config.arguments.as_object() {
                let map: std::collections::BTreeMap<String, serde_json::Value> =
                    entries.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
                extract_from_json_map(&map, spec);
                for (key, value) in &map {
                    if let Some(text) = value.as_str()
                        && !text.starts_with(crate::operation_pack::node::NODE_OUTPUT_REF_PREFIX)
                    {
                        extract_from_kv_binding(key, text, spec);
                    }
                }
            }
        }
        NodeConfig::Approval(approval) => {
            parse_text_or_json(&approval.safe_summary, spec);
        }
        NodeConfig::ImageInput { .. }
        | NodeConfig::Condition(_)
        | NodeConfig::Merge(_)
        | NodeConfig::Subworkflow(_) => {}
    }
}

fn extract_from_kv_binding(key: &str, value: &str, spec: &mut EdgeContractSpec) {
    let normalized = key.trim().to_ascii_lowercase().replace('-', "_");
    let trimmed_val = value.trim();
    match normalized.as_str() {
        "output_schema" | "lattice_output_schema" | "x_lattice_output_schema" => {
            if !trimmed_val.is_empty() && spec.output_schema.is_none() {
                spec.output_schema = Some(trimmed_val.to_string());
            }
        }
        "input_schema" | "lattice_input_schema" | "x_lattice_input_schema" => {
            if !trimmed_val.is_empty() && spec.input_schema.is_none() {
                spec.input_schema = Some(trimmed_val.to_string());
            }
        }
        "output_unit" | "lattice_output_unit" | "x_lattice_output_unit" => {
            if spec.output_unit.is_none() {
                spec.output_unit = QuantitySpec::parse(trimmed_val);
            }
        }
        "input_unit" | "lattice_input_unit" | "x_lattice_input_unit" => {
            if spec.input_unit.is_none() {
                spec.input_unit = QuantitySpec::parse(trimmed_val);
            }
        }
        "unit_conversions" | "lattice_unit_conversions" | "x_lattice_unit_conversions" => {
            for item in trimmed_val.split([',', ';']) {
                if let Some(conversion) = UnitConversionSpec::parse(item) {
                    spec.unit_conversions.insert(conversion);
                }
            }
        }
        "lattice_edge_contract" | "lattice_metadata" | "edge_contract" => {
            parse_text_or_json(trimmed_val, spec);
        }
        _ => {
            parse_annotations_from_text(trimmed_val, spec);
        }
    }
}

fn extract_from_json_map(map: &BTreeMap<String, serde_json::Value>, spec: &mut EdgeContractSpec) {
    if let Some(value) = map.get("output_schema").and_then(serde_json::Value::as_str)
        && !value.trim().is_empty()
        && spec.output_schema.is_none()
    {
        spec.output_schema = Some(value.trim().to_string());
    }
    if let Some(value) = map.get("input_schema").and_then(serde_json::Value::as_str)
        && !value.trim().is_empty()
        && spec.input_schema.is_none()
    {
        spec.input_schema = Some(value.trim().to_string());
    }
    if let Some(value) = map.get("output_unit").and_then(serde_json::Value::as_str)
        && spec.output_unit.is_none()
    {
        spec.output_unit = QuantitySpec::parse(value);
    }
    if let Some(value) = map.get("input_unit").and_then(serde_json::Value::as_str)
        && spec.input_unit.is_none()
    {
        spec.input_unit = QuantitySpec::parse(value);
    }
    if let Some(items) = map.get("unit_conversions").and_then(serde_json::Value::as_array) {
        for item in items {
            if let Some(raw) = item.as_str()
                && let Some(conversion) = UnitConversionSpec::parse(raw)
            {
                spec.unit_conversions.insert(conversion);
            }
        }
    }
}

fn parse_text_or_json(text: &str, spec: &mut EdgeContractSpec) {
    parse_annotations_from_text(text, spec);

    let trimmed = text.trim();
    if trimmed.starts_with('{')
        && trimmed.ends_with('}')
        && let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        let map: BTreeMap<String, serde_json::Value> = obj.into_iter().collect();
        extract_from_json_map(&map, spec);
    }
}

fn parse_annotations_from_text(text: &str, spec: &mut EdgeContractSpec) {
    let mut rest = text;
    while let Some(at_pos) = rest.find('@') {
        let candidate = &rest[at_pos..];
        if let Some((port, value, consumed)) = parse_tag(candidate, OUTPUT_SCHEMA_TAG) {
            assign_schema(&mut spec.output_schema, &mut spec.port_output_schemas, port, value);
            rest = &candidate[consumed..];
        } else if let Some((port, value, consumed)) = parse_tag(candidate, INPUT_SCHEMA_TAG) {
            assign_schema(&mut spec.input_schema, &mut spec.port_input_schemas, port, value);
            rest = &candidate[consumed..];
        } else if let Some((port, value, consumed)) = parse_tag(candidate, OUTPUT_UNIT_TAG) {
            if let Some(unit) = QuantitySpec::parse(&value) {
                assign_unit(&mut spec.output_unit, &mut spec.port_output_units, port, unit);
            }
            rest = &candidate[consumed..];
        } else if let Some((port, value, consumed)) = parse_tag(candidate, INPUT_UNIT_TAG) {
            if let Some(unit) = QuantitySpec::parse(&value) {
                assign_unit(&mut spec.input_unit, &mut spec.port_input_units, port, unit);
            }
            rest = &candidate[consumed..];
        } else if let Some((_, value, consumed)) = parse_tag(candidate, CONVERT_UNIT_TAG) {
            if let Some(conversion) = UnitConversionSpec::parse(&value) {
                spec.unit_conversions.insert(conversion);
            }
            rest = &candidate[consumed..];
        } else if let Some((_, value, consumed)) = parse_tag(candidate, UNIT_CONVERSION_TAG) {
            if let Some(conversion) = UnitConversionSpec::parse(&value) {
                spec.unit_conversions.insert(conversion);
            }
            rest = &candidate[consumed..];
        } else {
            rest = &candidate[1..];
        }
    }
}

fn assign_schema(
    node_slot: &mut Option<String>,
    port_map: &mut BTreeMap<String, String>,
    port: Option<String>,
    value: String,
) {
    match port {
        Some(port_label) => {
            port_map.entry(port_label).or_insert(value);
        }
        None => {
            if node_slot.is_none() {
                *node_slot = Some(value);
            }
        }
    }
}

fn assign_unit(
    node_slot: &mut Option<QuantitySpec>,
    port_map: &mut BTreeMap<String, QuantitySpec>,
    port: Option<String>,
    unit: QuantitySpec,
) {
    match port {
        Some(port_label) => {
            port_map.entry(port_label).or_insert(unit);
        }
        None => {
            if node_slot.is_none() {
                *node_slot = Some(unit);
            }
        }
    }
}

fn parse_tag(input: &str, tag: &str) -> Option<(Option<String>, String, usize)> {
    let after_tag = input.strip_prefix(tag)?;
    let (port, after_colon) = if let Some(after_bracket) = after_tag.strip_prefix('[') {
        let close = after_bracket.find(']')?;
        let port_name = after_bracket[..close].trim();
        if port_name.is_empty() {
            return None;
        }
        let remainder = &after_bracket[close + 1..];
        let after_colon = remainder.strip_prefix(':')?;
        (Some(port_name.to_string()), after_colon)
    } else {
        let after_colon = after_tag.strip_prefix(':')?;
        (None, after_colon)
    };

    let value_len = after_colon
        .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | ']' | ')' | '}' | ',' | ';'))
        .unwrap_or(after_colon.len());
    let value = after_colon[..value_len].trim();
    if value.is_empty() {
        return None;
    }

    let prefix_len = input.len().saturating_sub(after_colon.len());
    let consumed = prefix_len.saturating_add(value_len);
    Some((port, value.to_string(), consumed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::workflow::WorkflowTimestamp;

    #[test]
    fn parses_port_scoped_and_node_wide_annotations() {
        let mut spec = EdgeContractSpec::default();
        parse_annotations_from_text(
            "# @output_schema:default.v1 @output_schema[stdout]:kamacite.quantities-codegen.v1 @output_unit[stdout]:Energy:Joule @convert_unit:energy:joule->energy:kilojoule",
            &mut spec,
        );
        assert_eq!(spec.output_schema_for_port("stdout"), Some("kamacite.quantities-codegen.v1"));
        assert_eq!(spec.output_schema_for_port("stderr"), Some("default.v1"));
        assert_eq!(
            spec.output_unit_for_port("stdout"),
            Some(&QuantitySpec {
                dimension: "energy".to_string(),
                unit: "joule".to_string(),
            })
        );
        assert!(spec.has_conversion(
            &QuantitySpec {
                dimension: "energy".to_string(),
                unit: "joule".to_string(),
            },
            &QuantitySpec {
                dimension: "energy".to_string(),
                unit: "kilojoule".to_string(),
            },
        ));
    }

    #[test]
    fn check_edge_contracts_passes_when_schemas_and_units_match() {
        let mut workflow = Workflow::new("matching-contracts", WorkflowTimestamp::epoch());
        let src = workflow
            .add_shell_node("producer [@output_schema:valence.verification-cache.v1 @output_unit:time:ms]", "echo ok");
        let dst = workflow
            .add_shell_node("consumer [@input_schema:valence.verification-cache.v1 @input_unit:time:ms]", "cat");
        let src_port = workflow.graph.node(src).expect("src").output_ports[0].id;
        let dst_port = workflow.graph.node(dst).expect("dst").input_ports[0].id;
        workflow.graph.add_edge(src_port, dst_port).expect("edge");

        let diagnostics = check_edge_contracts(&workflow);
        assert!(diagnostics.is_empty(), "matching contracts must produce zero diagnostics: {diagnostics:?}");
    }
}
