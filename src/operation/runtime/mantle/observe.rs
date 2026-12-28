//! Pure output parser and contract-enforcing observer for `mantle.workspace`.

const SUCCESS_EXIT_CODE: i32 = 0;
const FIELD_MAX_PAYLOAD: usize = 65_536;
const CYCLONEDX_FORMAT_MARKER: &str = "CycloneDX";
const SPDX_VERSION_PREFIX: &str = "SPDX-";

/// Classify one completed `mantle.workspace` process observation fail-closed.
pub fn observe(
    plan: &crate::operation::model::InvocationPlan,
    output: &crate::agent_node::ProcessOutput,
) -> super::super::Observation {
    let output_bytes = output.stdout.len();
    let stderr_bytes = output.stderr.len();
    match normalize_observation(plan, output) {
        Ok((value, identity)) => super::super::Observation {
            class: super::super::ObservationClass::Completed,
            output: Some(value),
            output_identity: Some(identity),
            output_bytes,
            stderr_bytes,
            diagnostic: "operation Mantle output passed its declared contract".to_string(),
            redacted: true,
        },
        Err(error) => super::super::deterministic_with_sizes(&error.to_string(), output_bytes, stderr_bytes),
    }
}

fn normalize_observation(
    plan: &crate::operation::model::InvocationPlan,
    output: &crate::agent_node::ProcessOutput,
) -> Result<(serde_json::Value, String), super::types::MantleError> {
    if output.status_code != Some(SUCCESS_EXIT_CODE) {
        return Err(super::types::MantleError::NonZeroExit(output.status_code));
    }
    let method = super::types::MantleMethod::parse(&plan.method)?;
    let target = super::values::MantleTarget::parse(&plan.target)?;
    let invocation = super::args::MantleInvocation::decode(method, &plan.arguments, &target)?;
    let normalized = normalize_invocation_output(&invocation, output)?;
    if super::super::output_contains_prohibited_field(&normalized) {
        return Err(super::types::MantleError::ProhibitedOutputField);
    }
    let diagnostics = crate::operation::schema::validate_value(
        &plan.output_contract,
        &normalized,
        "output",
        crate::operation::model::DiagnosticCode::OutputRejected,
    );
    if !diagnostics.is_empty() {
        return Err(super::types::MantleError::OutputContractViolation);
    }
    let identity = crate::operation::identity::hash_value(super::super::OUTPUT_IDENTITY_DOMAIN, &normalized)
        .map_err(|_| super::types::MantleError::OutputContractViolation)?;
    debug_assert!(normalized.is_object());
    debug_assert!(crate::operation::identity::validate(&identity));
    Ok((normalized, identity))
}

fn normalize_invocation_output(
    invocation: &super::args::MantleInvocation,
    output: &crate::agent_node::ProcessOutput,
) -> Result<serde_json::Value, super::types::MantleError> {
    match invocation {
        super::args::MantleInvocation::Eval { .. } => normalize_eval(&output.stdout),
        super::args::MantleInvocation::Search { limit, .. } => normalize_search(&output.stdout, *limit),
        super::args::MantleInvocation::Doctor { .. } => normalize_doctor(&output.stdout),
        super::args::MantleInvocation::Sbom { format, .. } => normalize_sbom(&output.stdout, *format),
        super::args::MantleInvocation::Verify { target_kind, .. } => {
            super::receipt::normalize_verify(output, *target_kind)
        }
        super::args::MantleInvocation::Build { .. } => super::receipt::normalize_build(&output.stdout),
    }
}

pub(super) fn parse_safe_json(stdout: &[u8]) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = serde_json::from_slice::<serde_json::Value>(stdout)
        .map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    if super::super::output_contains_prohibited_field(&raw) {
        return Err(super::types::MantleError::ProhibitedOutputField);
    }
    Ok(raw)
}

pub(super) fn receipt_digest(raw: &serde_json::Value) -> Result<String, super::types::MantleError> {
    crate::operation::identity::hash_value(super::types::MANTLE_RECEIPT_DOMAIN, raw)
        .map_err(|_| super::types::MantleError::MalformedJsonOutput)
}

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

fn normalize_eval(stdout: &[u8]) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = parse_safe_json(stdout)?;
    let receipt_blake3 = receipt_digest(&raw)?;
    let value_kind = json_value_kind(&raw);
    let encoded = serde_json::to_vec(&raw).map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    let value_bytes = encoded.len();
    let mut map = serde_json::Map::new();
    map.insert("method".to_string(), serde_json::Value::String("eval".to_string()));
    map.insert("receipt_blake3".to_string(), serde_json::Value::String(receipt_blake3));
    if raw.is_object() && value_bytes <= FIELD_MAX_PAYLOAD {
        map.insert("value".to_string(), raw);
    }
    map.insert("value_bytes".to_string(), serde_json::json!(value_bytes));
    map.insert("value_kind".to_string(), serde_json::Value::String(value_kind.to_string()));
    debug_assert!(map.contains_key("receipt_blake3"));
    debug_assert!(map.contains_key("value_kind"));
    Ok(serde_json::Value::Object(map))
}

fn normalize_search(
    stdout: &[u8],
    limit: super::values::BoundedLimit,
) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = parse_safe_json(stdout)?;
    let receipt_blake3 = receipt_digest(&raw)?;
    let serde_json::Value::Array(hits) = raw else {
        return Err(super::types::MantleError::InvalidOutputShape);
    };
    let max_hits = usize::try_from(limit.value()).map_err(|_| super::types::MantleError::InvalidSearchLimit)?;
    if hits.len() > max_hits {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    let hit_count = hits.len();
    debug_assert!(hit_count <= max_hits);
    debug_assert!(crate::operation::identity::validate(&receipt_blake3));
    Ok(serde_json::json!({
        "hit_count": hit_count,
        "hits": hits,
        "method": "search",
        "receipt_blake3": receipt_blake3,
    }))
}

fn normalize_doctor(stdout: &[u8]) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = parse_safe_json(stdout)?;
    let receipt_blake3 = receipt_digest(&raw)?;
    let object = raw.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
    let schema = object
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let profile = object
        .get("profile")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let is_ok = object
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let checks = object
        .get("checks")
        .and_then(serde_json::Value::as_array)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let checks_count = checks.len();
    debug_assert!(!schema.is_empty());
    debug_assert!(!profile.is_empty());
    Ok(serde_json::json!({
        "checks": checks,
        "checks_count": checks_count,
        "method": "doctor",
        "ok": is_ok,
        "profile": profile,
        "receipt_blake3": receipt_blake3,
        "schema": schema,
    }))
}

fn normalize_sbom(
    stdout: &[u8],
    format: super::types::SbomFormat,
) -> Result<serde_json::Value, super::types::MantleError> {
    let raw = parse_safe_json(stdout)?;
    let receipt_blake3 = receipt_digest(&raw)?;
    let object = raw.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
    let (spec_version, component_count) = match format {
        super::types::SbomFormat::CycloneDx => parse_cyclonedx_summary(object)?,
        super::types::SbomFormat::Spdx => parse_spdx_summary(object)?,
    };
    debug_assert!(!spec_version.is_empty());
    debug_assert!(crate::operation::identity::validate(&receipt_blake3));
    Ok(serde_json::json!({
        "component_count": component_count,
        "format": format.as_str(),
        "method": "sbom",
        "receipt_blake3": receipt_blake3,
        "spec_version": spec_version,
    }))
}

fn parse_cyclonedx_summary(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<(String, usize), super::types::MantleError> {
    let bom_format = object
        .get("bomFormat")
        .and_then(serde_json::Value::as_str)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    if bom_format != CYCLONEDX_FORMAT_MARKER {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    let version = object
        .get("specVersion")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let components = object
        .get("components")
        .and_then(serde_json::Value::as_array)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    Ok((version.to_string(), components.len()))
}

fn parse_spdx_summary(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<(String, usize), super::types::MantleError> {
    let version = object
        .get("spdxVersion")
        .and_then(serde_json::Value::as_str)
        .filter(|value| value.starts_with(SPDX_VERSION_PREFIX))
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    let packages = object
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .ok_or(super::types::MantleError::InvalidOutputShape)?;
    Ok((version.to_string(), packages.len()))
}
