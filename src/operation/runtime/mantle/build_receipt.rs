//! Deterministic multi-output build receipt normalizer for `mantle.workspace:build`.

const ZERO_COUNT: u64 = 0;
const MAX_BUILD_OUTCOMES: usize = 256;
const MAX_BUILD_OUTPUTS_TOTAL: usize = 1_024;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CanonicalBuildOutput {
    drv_key: String,
    label: String,
    name: String,
    logical_path: String,
    path: String,
}

pub(super) fn normalize_build(stdout: &[u8]) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = super::observe::parse_safe_json(stdout)?;
    let object = raw.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
    let (schema, mut outputs) = if let Some(outcomes) = object.get("outcomes").and_then(serde_json::Value::as_array) {
        extract_crunch_build_outputs(object, outcomes)?
    } else {
        extract_single_build_output(object)?
    };
    if outputs.is_empty() {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    outputs.sort();
    let derivation_digest = outputs[0].drv_key.clone();
    let store_path = outputs[0].path.clone();
    let mut store_paths = Vec::with_capacity(outputs.len());
    for entry in &outputs {
        if !store_paths.contains(&entry.path) {
            store_paths.push(entry.path.clone());
        }
    }
    let outputs_json = outputs
        .iter()
        .map(|entry| {
            serde_json::json!({
                "drv_key": entry.drv_key,
                "label": entry.label,
                "logical_path": entry.logical_path,
                "name": entry.name,
                "path": entry.path,
            })
        })
        .collect::<Vec<_>>();
    // Canonical deterministic receipt excluding wall-clock timing, cached flags, and log paths.
    let receipt = serde_json::json!({
        "derivation_digest": derivation_digest,
        "outputs": outputs_json,
        "schema": schema,
        "store_paths": store_paths,
    });
    let receipt_blake3 = super::observe::receipt_digest(&receipt)?;
    debug_assert!(!store_path.is_empty());
    debug_assert!(!derivation_digest.is_empty());
    debug_assert!(crate::operation::identity::validate(&receipt_blake3));
    Ok(serde_json::json!({
        "derivation_digest": derivation_digest,
        "method": "build",
        "outputs": outputs_json,
        "receipt": receipt,
        "receipt_blake3": receipt_blake3,
        "store_path": store_path,
        "store_paths": store_paths,
    }))
}

fn extract_single_build_output(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<(String, Vec<CanonicalBuildOutput>), super::types::MantleError> {
    let store_path = require_non_empty_str(object, "store_path")?;
    let derivation_digest = require_non_empty_str(object, "derivation_digest")?;
    let schema = object
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("mantle-build-report-v1");
    Ok((schema.to_string(), vec![CanonicalBuildOutput {
        drv_key: derivation_digest.to_string(),
        label: "default".to_string(),
        name: "out".to_string(),
        logical_path: store_path.to_string(),
        path: store_path.to_string(),
    }]))
}

fn extract_crunch_build_outputs(
    object: &serde_json::Map<String, serde_json::Value>,
    outcomes: &[serde_json::Value],
) -> Result<(String, Vec<CanonicalBuildOutput>), super::types::MantleError> {
    let failed_list = object
        .get("failed")
        .and_then(serde_json::Value::as_array)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let counts = object
        .get("counts")
        .and_then(serde_json::Value::as_object)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let counts_failed = counts
        .get("failed_total")
        .and_then(serde_json::Value::as_u64)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    if !failed_list.is_empty()
        || counts_failed != ZERO_COUNT
        || outcomes.is_empty()
        || outcomes.len() > MAX_BUILD_OUTCOMES
    {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    let schema = require_non_empty_str(object, "schema")?;
    let mut collected = Vec::new();
    for outcome_val in outcomes.iter().take(MAX_BUILD_OUTCOMES) {
        let outcome = outcome_val.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
        let drv_key = require_non_empty_str(outcome, "drv_key")?;
        let label = require_non_empty_str(outcome, "label")?;
        let outputs = outcome
            .get("outputs")
            .and_then(serde_json::Value::as_array)
            .filter(|items| !items.is_empty())
            .ok_or(super::types::MantleError::InvalidOutputShape)?;
        for output_val in outputs {
            if collected.len() >= MAX_BUILD_OUTPUTS_TOTAL {
                return Err(super::types::MantleError::InvalidOutputShape);
            }
            let output_obj = output_val.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
            let name = require_non_empty_str(output_obj, "name")?;
            let path = require_non_empty_str(output_obj, "path")?;
            let logical_path = output_obj
                .get("artifact_attestation")
                .and_then(|attest| attest.get("logical_path"))
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .map_or(path, |value| value);
            collected.push(CanonicalBuildOutput {
                drv_key: drv_key.to_string(),
                label: label.to_string(),
                name: name.to_string(),
                logical_path: logical_path.to_string(),
                path: path.to_string(),
            });
        }
    }
    Ok((schema.to_string(), collected))
}

fn require_non_empty_str<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<&'a str, super::types::MantleError> {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(super::types::MantleError::InvalidOutputShape)
}
