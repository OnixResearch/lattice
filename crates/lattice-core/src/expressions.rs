//! Pure expression parsing and evaluation for workflow data mapping.

use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;
use serde::Serialize;

use crate::value::Value;
use crate::value::ValueData;

const OPEN_DELIMITER: &str = "{{";
const CLOSE_DELIMITER: &str = "}}";
const ESCAPED_OPEN_DELIMITER: &str = "\\{{";
const ESCAPED_CLOSE_DELIMITER: &str = "\\}}";
const NODE_PREFIX: &str = "node:";
const PORT_SEPARATOR: &str = ":port:";
const TRANSFORM_SEPARATOR: char = '|';
const TRANSFORM_JSON_PREFIX: &str = "json:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpressionTemplate {
    pub segments: Vec<ExpressionSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpressionSegment {
    Literal(String),
    Reference(ExpressionReference),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ExpressionPortId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpressionReference {
    pub node_id: u64,
    pub port_id: ExpressionPortId,
    pub transforms: Vec<ExpressionTransform>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpressionTransform {
    Trim,
    Upper,
    Lower,
    JsonField(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpressionError {
    InvalidSyntax(String),
    MissingReference { node_id: u64, port_id: ExpressionPortId },
    TypeMismatch { transform: String, actual: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExpressionValue {
    pub text: String,
    pub sensitive_fragments: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ExpressionContext {
    values: HashMap<(u64, ExpressionPortId), Value>,
}

impl ExpressionContext {
    pub fn new(values: HashMap<(u64, ExpressionPortId), Value>) -> Self {
        Self { values }
    }

    pub fn insert(&mut self, node_id: u64, port_id: ExpressionPortId, value: Value) {
        self.values.insert((node_id, port_id), value);
    }

    pub fn contains(&self, node_id: u64, port_id: ExpressionPortId) -> bool {
        self.values.contains_key(&(node_id, port_id))
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn get_value(&self, node_id: u64, port_id: ExpressionPortId) -> Option<&Value> {
        self.values.get(&(node_id, port_id))
    }

    fn get(&self, reference: &ExpressionReference) -> Option<&Value> {
        self.values.get(&(reference.node_id, reference.port_id))
    }
}

impl fmt::Display for ExpressionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExpressionError::InvalidSyntax(message) => write!(f, "invalid expression syntax: {message}"),
            ExpressionError::MissingReference { node_id, port_id } => {
                write!(f, "expression reference node:{node_id}:port:{} is unavailable", port_id.0)
            }
            ExpressionError::TypeMismatch { transform, actual } => {
                write!(f, "expression transform '{transform}' cannot be applied to {actual}")
            }
        }
    }
}

pub fn contains_expression(input: &str) -> bool {
    let mut rest = input;
    while !rest.is_empty() {
        if rest.starts_with(ESCAPED_OPEN_DELIMITER) {
            rest = &rest[ESCAPED_OPEN_DELIMITER.len()..];
        } else if rest.starts_with(ESCAPED_CLOSE_DELIMITER) {
            rest = &rest[ESCAPED_CLOSE_DELIMITER.len()..];
        } else if rest.starts_with(OPEN_DELIMITER) || rest.starts_with(CLOSE_DELIMITER) {
            return true;
        } else if let Some(ch) = rest.chars().next() {
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    false
}

fn advance_escaped_delimiter<'a>(rest: &'a str, output: &mut String, keep_escaped: bool) -> Option<&'a str> {
    if let Some(after) = rest.strip_prefix(ESCAPED_OPEN_DELIMITER) {
        output.push_str(if keep_escaped {
            ESCAPED_OPEN_DELIMITER
        } else {
            OPEN_DELIMITER
        });
        Some(after)
    } else if let Some(after) = rest.strip_prefix(ESCAPED_CLOSE_DELIMITER) {
        output.push_str(if keep_escaped {
            ESCAPED_CLOSE_DELIMITER
        } else {
            CLOSE_DELIMITER
        });
        Some(after)
    } else {
        None
    }
}

fn advance_one_char<'a>(rest: &'a str, output: &mut String) -> Option<&'a str> {
    let ch = rest.chars().next()?;
    output.push(ch);
    Some(&rest[ch.len_utf8()..])
}

fn unescape_literal_delimiters(input: &str) -> String {
    if !input.contains(ESCAPED_OPEN_DELIMITER) && !input.contains(ESCAPED_CLOSE_DELIMITER) {
        return input.to_string();
    }
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = advance_escaped_delimiter(rest, &mut output, false) {
            rest = after;
        } else if let Some(after) = advance_one_char(rest, &mut output) {
            rest = after;
        } else {
            break;
        }
    }
    output
}

// r[impl n8nclone.workflow_execution.expression_mapping.syntax]
pub fn parse_expression_template(input: &str) -> Result<ExpressionTemplate, ExpressionError> {
    debug_assert!(!OPEN_DELIMITER.is_empty());
    debug_assert!(!CLOSE_DELIMITER.is_empty());
    let mut segments = Vec::new();
    let mut literal = String::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = advance_escaped_delimiter(rest, &mut literal, false) {
            rest = after;
        } else if let Some(after_open) = rest.strip_prefix(OPEN_DELIMITER) {
            if !literal.is_empty() {
                segments.push(ExpressionSegment::Literal(std::mem::take(&mut literal)));
            }
            let Some(close_index) = after_open.find(CLOSE_DELIMITER) else {
                return Err(ExpressionError::InvalidSyntax("missing closing delimiter".to_string()));
            };
            let body = after_open[..close_index].trim();
            if body.is_empty() {
                return Err(ExpressionError::InvalidSyntax("empty expression body".to_string()));
            }
            segments.push(ExpressionSegment::Reference(parse_reference(body)?));
            rest = &after_open[close_index + CLOSE_DELIMITER.len()..];
        } else if rest.starts_with(CLOSE_DELIMITER) {
            return Err(ExpressionError::InvalidSyntax("unexpected closing delimiter".to_string()));
        } else if let Some(after) = advance_one_char(rest, &mut literal) {
            rest = after;
        } else {
            break;
        }
    }
    if !literal.is_empty() {
        segments.push(ExpressionSegment::Literal(literal));
    }
    Ok(ExpressionTemplate { segments })
}

pub fn rewrite_expression_references<F>(input: &str, mut remap: F) -> String
where F: FnMut(u64, ExpressionPortId) -> (u64, ExpressionPortId) {
    if !contains_expression(input) {
        return input.to_string();
    }
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = advance_escaped_delimiter(rest, &mut output, true) {
            rest = after;
        } else if let Some(after_open) = rest.strip_prefix(OPEN_DELIMITER) {
            let Some(close_index) = after_open.find(CLOSE_DELIMITER) else {
                output.push_str(rest);
                break;
            };
            let body = after_open[..close_index].trim();
            if let Ok(reference) = parse_reference(body) {
                let (new_node_id, new_port_id) = remap(reference.node_id, reference.port_id);
                if new_node_id == reference.node_id && new_port_id == reference.port_id {
                    output.push_str(OPEN_DELIMITER);
                    output.push_str(&after_open[..close_index]);
                    output.push_str(CLOSE_DELIMITER);
                } else {
                    output.push_str(OPEN_DELIMITER);
                    output.push(' ');
                    output.push_str(NODE_PREFIX);
                    output.push_str(&new_node_id.to_string());
                    output.push_str(PORT_SEPARATOR);
                    output.push_str(&new_port_id.0.to_string());
                    for transform in &reference.transforms {
                        output.push(TRANSFORM_SEPARATOR);
                        match transform {
                            ExpressionTransform::Trim => output.push_str("trim"),
                            ExpressionTransform::Upper => output.push_str("upper"),
                            ExpressionTransform::Lower => output.push_str("lower"),
                            ExpressionTransform::JsonField(field) => {
                                output.push_str(TRANSFORM_JSON_PREFIX);
                                output.push_str(field);
                            }
                        }
                    }
                    output.push(' ');
                    output.push_str(CLOSE_DELIMITER);
                }
            } else {
                let consumed = OPEN_DELIMITER.len() + close_index + CLOSE_DELIMITER.len();
                output.push_str(&rest[..consumed]);
            }
            rest = &after_open[close_index + CLOSE_DELIMITER.len()..];
        } else if let Some(after) = advance_one_char(rest, &mut output) {
            rest = after;
        } else {
            break;
        }
    }
    output
}

fn parse_reference(body: &str) -> Result<ExpressionReference, ExpressionError> {
    let mut parts = body.split(TRANSFORM_SEPARATOR);
    let reference = parts
        .next()
        .map(str::trim)
        .ok_or_else(|| ExpressionError::InvalidSyntax("missing reference".to_string()))?;
    let Some(after_node) = reference.strip_prefix(NODE_PREFIX) else {
        return Err(ExpressionError::InvalidSyntax("reference must start with node:".to_string()));
    };
    let Some((node, port)) = after_node.split_once(PORT_SEPARATOR) else {
        return Err(ExpressionError::InvalidSyntax("reference must contain :port:".to_string()));
    };
    let node_id = parse_identifier(node.trim(), "node id")?;
    let port_id = parse_identifier(port.trim(), "port id")?;
    let transforms = parts.map(parse_transform).collect::<Result<Vec<_>, _>>()?;
    Ok(ExpressionReference {
        node_id,
        port_id: ExpressionPortId(port_id),
        transforms,
    })
}

fn parse_identifier(value: &str, label: &str) -> Result<u64, ExpressionError> {
    value
        .parse::<u64>()
        .map_err(|_| ExpressionError::InvalidSyntax(format!("{label} must be an unsigned integer")))
}

fn parse_transform(value: &str) -> Result<ExpressionTransform, ExpressionError> {
    let value = value.trim();
    match value {
        "trim" => Ok(ExpressionTransform::Trim),
        "upper" => Ok(ExpressionTransform::Upper),
        "lower" => Ok(ExpressionTransform::Lower),
        _ => match value.strip_prefix(TRANSFORM_JSON_PREFIX) {
            Some(field) if !field.trim().is_empty() => Ok(ExpressionTransform::JsonField(field.trim().to_string())),
            _ => Err(ExpressionError::InvalidSyntax(format!("unsupported transform '{value}'"))),
        },
    }
}

// r[impl n8nclone.workflow_execution.expression_mapping.evaluate]
pub fn evaluate_expression_template(
    template: &ExpressionTemplate,
    context: &ExpressionContext,
) -> Result<ExpressionValue, ExpressionError> {
    let mut output = ExpressionValue::default();
    for segment in &template.segments {
        match segment {
            ExpressionSegment::Literal(literal) => output.text.push_str(literal),
            ExpressionSegment::Reference(reference) => {
                let value = evaluate_reference(reference, context)?;
                output.text.push_str(&value.text);
                output.sensitive_fragments.extend(value.sensitive_fragments);
            }
        }
    }
    Ok(output)
}

pub fn resolve_expression_string(input: &str, context: &ExpressionContext) -> Result<ExpressionValue, ExpressionError> {
    if !contains_expression(input) {
        return Ok(ExpressionValue {
            text: unescape_literal_delimiters(input),
            sensitive_fragments: Vec::new(),
        });
    }
    let template = parse_expression_template(input)?;
    evaluate_expression_template(&template, context)
}

fn evaluate_reference(
    reference: &ExpressionReference,
    context: &ExpressionContext,
) -> Result<ExpressionValue, ExpressionError> {
    let value = context.get(reference).ok_or(ExpressionError::MissingReference {
        node_id: reference.node_id,
        port_id: reference.port_id,
    })?;
    let mut expression_value = ExpressionValue {
        text: value.as_display_string(),
        sensitive_fragments: value.sensitive_fragments.clone(),
    };
    for transform in &reference.transforms {
        apply_transform(&mut expression_value, value, transform)?;
    }
    Ok(expression_value)
}

fn apply_transform(
    expression_value: &mut ExpressionValue,
    source: &Value,
    transform: &ExpressionTransform,
) -> Result<(), ExpressionError> {
    match transform {
        ExpressionTransform::Trim => {
            expression_value.text = expression_value.text.trim().to_string();
            Ok(())
        }
        ExpressionTransform::Upper => {
            expression_value.text = expression_value.text.to_uppercase();
            Ok(())
        }
        ExpressionTransform::Lower => {
            expression_value.text = expression_value.text.to_lowercase();
            Ok(())
        }
        ExpressionTransform::JsonField(field) => match &source.data {
            ValueData::Json(json) => match json.get(field) {
                Some(value) => {
                    expression_value.text = json_value_to_field_string(value);
                    Ok(())
                }
                None => Err(ExpressionError::TypeMismatch {
                    transform: format!("json:{field}"),
                    actual: "json without requested field".to_string(),
                }),
            },
            other => Err(ExpressionError::TypeMismatch {
                transform: format!("json:{field}"),
                actual: value_type_name(other).to_string(),
            }),
        },
    }
}

fn json_value_to_field_string(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn value_type_name(value: &ValueData) -> &'static str {
    match value {
        ValueData::String(_) => "string",
        ValueData::Bytes(_) => "bytes",
        ValueData::Json(_) => "json",
        ValueData::Image(_) => "image",
        ValueData::ExitCode(_) => "exit code",
        ValueData::Error { .. } => "error",
    }
}

pub fn expression_error_fragments(input: &str) -> Vec<ExpressionError> {
    if contains_expression(input) {
        parse_expression_template(input).err().into_iter().collect()
    } else {
        Vec::new()
    }
}
