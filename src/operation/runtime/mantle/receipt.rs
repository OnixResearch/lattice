//! Pure receipt parsers for `mantle verify` / `mantle store verify` and `mantle build`.

const MAX_STORE_VERIFY_LINES: usize = 4_096;
const STORE_VERIFY_OK_PREFIX: &str = "OK ";
const STORE_VERIFY_CHECKED_SEP: &str = " checked, ";
const STORE_VERIFY_MISMATCH_SUFFIX: &str = " mismatches";
const BINARY_CHECK_COUNT: u64 = 1;
const MIN_FAILURE_MISMATCHES: u64 = 1;
const ZERO_COUNT: u64 = 0;

pub(super) fn normalize_verify(
    output: &crate::agent_node::ProcessOutput,
    target_kind: super::types::VerifyTargetKind,
) -> Result<serde_json::Value, super::types::MantleError> {
    let (is_verified, checked, mismatches, receipt_blake3) = match target_kind {
        super::types::VerifyTargetKind::Binary => parse_binary_verify(&output.stdout)?,
        super::types::VerifyTargetKind::Store => parse_store_verify(output)?,
    };
    debug_assert!(crate::operation::identity::validate(&receipt_blake3));
    debug_assert!(!is_verified || mismatches == ZERO_COUNT);
    Ok(serde_json::json!({
        "checked": checked,
        "method": "verify",
        "mismatches": mismatches,
        "receipt_blake3": receipt_blake3,
        "target_kind": target_kind.as_str(),
        "verified": is_verified,
    }))
}

fn parse_binary_verify(stdout: &[u8]) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    let raw = super::observe::parse_safe_json(stdout)?;
    let receipt_blake3 = super::observe::receipt_digest(&raw)?;
    let verification = raw
        .get("verification")
        .and_then(serde_json::Value::as_object)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let is_verified = verification
        .get("verified")
        .and_then(serde_json::Value::as_bool)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let failure_count = match verification.get("failure_reasons") {
        Some(value) => {
            let items = value.as_array().ok_or(super::types::MantleError::InvalidOutputShape)?;
            u64::try_from(items.len()).map_err(|_| super::types::MantleError::InvalidOutputShape)?
        }
        None => ZERO_COUNT,
    };
    let mismatches = if is_verified {
        ZERO_COUNT
    } else {
        failure_count.max(MIN_FAILURE_MISMATCHES)
    };
    Ok((is_verified, BINARY_CHECK_COUNT, mismatches, receipt_blake3))
}

fn parse_store_verify(
    output: &crate::agent_node::ProcessOutput,
) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    if !output.stdout.is_empty() {
        if let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
            if super::super::output_contains_prohibited_field(&raw) {
                return Err(super::types::MantleError::ProhibitedOutputField);
            }
            let object = raw.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
            let is_verified = object
                .get("verified")
                .and_then(serde_json::Value::as_bool)
                .ok_or(super::types::MantleError::InvalidOutputShape)?;
            let checked = object
                .get("checked")
                .and_then(serde_json::Value::as_u64)
                .ok_or(super::types::MantleError::InvalidOutputShape)?;
            let mismatches = object
                .get("mismatches")
                .and_then(serde_json::Value::as_u64)
                .ok_or(super::types::MantleError::InvalidOutputShape)?;
            if is_verified && mismatches != ZERO_COUNT {
                return Err(super::types::MantleError::InvalidOutputShape);
            }
            return Ok((is_verified, checked, mismatches, super::observe::receipt_digest(&raw)?));
        }
        return parse_store_verify_summary_lines(&output.stdout);
    }
    parse_store_verify_summary_lines(&output.stderr)
}

fn parse_store_verify_summary_lines(stdout: &[u8]) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    let text = std::str::from_utf8(stdout).map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(MAX_STORE_VERIFY_LINES)
        .collect::<Vec<_>>();
    let Some((summary, entries)) = lines.split_last() else {
        return Err(super::types::MantleError::MalformedJsonOutput);
    };
    if !entries.iter().all(|line| line.starts_with(STORE_VERIFY_OK_PREFIX)) {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    let Some((checked_str, rest)) = summary.split_once(STORE_VERIFY_CHECKED_SEP) else {
        return Err(super::types::MantleError::MalformedJsonOutput);
    };
    let Some(mismatches_str) = rest.strip_suffix(STORE_VERIFY_MISMATCH_SUFFIX) else {
        return Err(super::types::MantleError::MalformedJsonOutput);
    };
    let checked = checked_str.parse::<u64>().map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    let mismatches = mismatches_str.parse::<u64>().map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    let is_verified = mismatches == ZERO_COUNT;
    let canonical = serde_json::json!({
        "checked": checked,
        "mismatches": mismatches,
        "verified": is_verified,
    });
    Ok((is_verified, checked, mismatches, super::observe::receipt_digest(&canonical)?))
}

pub(super) fn normalize_build(stdout: &[u8]) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = super::observe::parse_safe_json(stdout)?;
    let receipt_blake3 = super::observe::receipt_digest(&raw)?;
    let object = raw.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
    let (store_path, derivation_digest, blake3, receipt) = extract_build_receipt(object, &receipt_blake3)?;
    debug_assert!(!store_path.is_empty());
    debug_assert!(!derivation_digest.is_empty());
    Ok(serde_json::json!({
        "blake3": blake3,
        "derivation_digest": derivation_digest,
        "method": "build",
        "receipt": receipt,
        "receipt_blake3": receipt_blake3,
        "store_path": store_path,
    }))
}

fn extract_build_receipt(
    object: &serde_json::Map<String, serde_json::Value>,
    receipt_blake3: &str,
) -> Result<(String, String, String, serde_json::Value), super::types::MantleError> {
    if let Some(outcomes) = object.get("outcomes").and_then(serde_json::Value::as_array) {
        return extract_crunch_build_report(object, outcomes, receipt_blake3);
    }
    let store_path = require_non_empty_str(object, "store_path")?;
    let derivation_digest = require_non_empty_str(object, "derivation_digest")?;
    let blake3 = match object.get("blake3") {
        Some(value) => value
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or(super::types::MantleError::InvalidOutputShape)?,
        None => receipt_blake3,
    };
    let receipt = match object.get("receipt") {
        Some(value) if value.is_object() => value.clone(),
        Some(_) => return Err(super::types::MantleError::InvalidOutputShape),
        None => serde_json::json!({
            "blake3": blake3,
            "derivation_digest": derivation_digest,
            "store_path": store_path,
        }),
    };
    Ok((store_path.to_string(), derivation_digest.to_string(), blake3.to_string(), receipt))
}

fn extract_crunch_build_report(
    object: &serde_json::Map<String, serde_json::Value>,
    outcomes: &[serde_json::Value],
    receipt_blake3: &str,
) -> Result<(String, String, String, serde_json::Value), super::types::MantleError> {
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
    if !failed_list.is_empty() || counts_failed != ZERO_COUNT {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    let first = outcomes
        .first()
        .and_then(serde_json::Value::as_object)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let drv_key = require_non_empty_str(first, "drv_key")?;
    let label = require_non_empty_str(first, "label")?;
    let is_cached = first
        .get("cached")
        .and_then(serde_json::Value::as_bool)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let schema = require_non_empty_str(object, "schema")?;
    let first_output = first
        .get("outputs")
        .and_then(serde_json::Value::as_array)
        .and_then(|outputs| outputs.first())
        .and_then(serde_json::Value::as_object)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let store_path = require_non_empty_str(first_output, "path")?;
    let logical_store_path = first_output
        .get("artifact_attestation")
        .and_then(|attest| attest.get("logical_path"))
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map_or(store_path, |value| value);
    let receipt = serde_json::json!({
        "blake3": receipt_blake3,
        "cached": is_cached,
        "counts": counts,
        "derivation_digest": drv_key,
        "label": label,
        "logical_store_path": logical_store_path,
        "schema": schema,
        "store_path": store_path,
    });
    Ok((store_path.to_string(), drv_key.to_string(), receipt_blake3.to_string(), receipt))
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
