//! Bounded output normalizer for `mantle.workspace:eval` (scalars, arrays, and objects).

const MAX_EVAL_OUTPUT_BYTES: usize = 65_536;
const EVAL_TOP_LEVEL_PROHIBITED_CLAIMS: &[&str] = &[
    "lifecycle_complete",
    "production_ready",
    "release_eligible",
    "release_ready",
    "source_correct",
];
const EVAL_BENIGN_SCHEMA_KEYS: &[&str] = &[
    "credential_bindings",
    "credential_references_valid",
    "credentials",
    "secret_env",
    "secret_ref",
    "secret_refs",
];

fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Rejects top-level prohibited Lattice runtime overclaim keys and real plaintext secret
/// string values inside evaluated Nickel JSON while allowing legitimate Nickel schema
/// metadata keys such as `secret_env` and `credential_bindings`.
fn eval_output_is_prohibited(raw: &serde_json::Value) -> bool {
    if let Some(object) = raw.as_object()
        && object.keys().any(|key| EVAL_TOP_LEVEL_PROHIBITED_CLAIMS.contains(&key.as_str()))
    {
        return true;
    }
    eval_contains_secret_string_value(raw)
}

fn eval_contains_secret_string_value(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(eval_contains_secret_string_value),
        serde_json::Value::Object(entries) => entries.iter().any(|(key, entry_val)| {
            let normalized = key.to_ascii_lowercase();
            let is_benign_schema_key = EVAL_BENIGN_SCHEMA_KEYS.contains(&normalized.as_str());
            let is_plaintext_secret = !is_benign_schema_key
                && crate::operation::schema::key_is_secret_bearing(key)
                && entry_val.as_str().is_some_and(|text| !text.trim().is_empty());
            is_plaintext_secret || eval_contains_secret_string_value(entry_val)
        }),
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => false,
    }
}

pub(super) fn normalize_eval(stdout: &[u8]) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = serde_json::from_slice::<serde_json::Value>(stdout)
        .map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    if eval_output_is_prohibited(&raw) {
        return Err(super::types::MantleError::ProhibitedOutputField);
    }
    let receipt_blake3 = super::observe::receipt_digest(&raw)?;
    let value_kind = json_value_kind(&raw);
    let value_json_str = serde_json::to_string(&raw).map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    let value_bytes = value_json_str.len();
    let encoded_json_field_bytes = serde_json::to_vec(&serde_json::Value::String(value_json_str.clone()))
        .map_err(|_| super::types::MantleError::MalformedJsonOutput)?
        .len();
    if value_bytes > MAX_EVAL_OUTPUT_BYTES || encoded_json_field_bytes > MAX_EVAL_OUTPUT_BYTES {
        return Err(super::types::MantleError::EvalOutputTooLarge);
    }
    let mut map = serde_json::Map::new();
    map.insert("method".to_string(), serde_json::Value::String("eval".to_string()));
    map.insert("receipt_blake3".to_string(), serde_json::Value::String(receipt_blake3));
    if raw.is_object() {
        map.insert("value".to_string(), raw);
    }
    map.insert("value_bytes".to_string(), serde_json::json!(value_bytes));
    map.insert("value_json".to_string(), serde_json::Value::String(value_json_str));
    map.insert("value_kind".to_string(), serde_json::Value::String(value_kind.to_string()));
    debug_assert!(map.contains_key("receipt_blake3"));
    debug_assert!(map.contains_key("value_json"));
    Ok(serde_json::Value::Object(map))
}
