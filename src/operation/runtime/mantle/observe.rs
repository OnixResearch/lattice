//! Pure output parser and contract-enforcing observer for `mantle.workspace`.

const SUCCESS_EXIT_CODE: i32 = 0;
const VERIFY_FAILURE_EXIT_CODE: i32 = 1;
const DOCTOR_FAILED_CHECKS_EXIT_CODE: i32 = 3;
const CYCLONEDX_FORMAT_MARKER: &str = "CycloneDX";
const SPDX_VERSION_PREFIX: &str = "SPDX-";

struct NormalizedOutcome {
    class: super::super::ObservationClass,
    value: serde_json::Value,
    identity: String,
    diagnostic: &'static str,
}

/// Classify one completed `mantle.workspace` process observation fail-closed.
pub fn observe(
    plan: &crate::operation::model::InvocationPlan,
    output: &crate::agent_node::ProcessOutput,
) -> super::super::Observation {
    let output_bytes = output.stdout.len();
    let stderr_bytes = output.stderr.len();
    match normalize_observation(plan, output) {
        Ok(outcome) => super::super::Observation {
            class: outcome.class,
            output: Some(outcome.value),
            output_identity: Some(outcome.identity),
            output_bytes,
            stderr_bytes,
            diagnostic: outcome.diagnostic.to_string(),
            redacted: true,
        },
        Err(error) => super::super::deterministic_with_sizes(&error.to_string(), output_bytes, stderr_bytes),
    }
}

fn normalize_observation(
    plan: &crate::operation::model::InvocationPlan,
    output: &crate::agent_node::ProcessOutput,
) -> Result<NormalizedOutcome, super::types::MantleError> {
    let (method, target) = super::profile::validate_plan_profile(plan, false)?;
    let invocation = super::args::MantleInvocation::decode(method, &plan.arguments, &target)?;
    let (class, normalized, diagnostic) = normalize_invocation_output(&invocation, output)?;
    if !matches!(invocation, super::args::MantleInvocation::Eval { .. })
        && super::super::output_contains_prohibited_field(&normalized)
    {
        return Err(super::types::MantleError::ProhibitedOutputField);
    }
    let canonical_contract = super::contracts::output_contract(method);
    let diagnostics = crate::operation::schema::validate_value(
        &canonical_contract,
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
    Ok(NormalizedOutcome {
        class,
        value: normalized,
        identity,
        diagnostic,
    })
}

fn normalize_invocation_output(
    invocation: &super::args::MantleInvocation,
    output: &crate::agent_node::ProcessOutput,
) -> Result<(super::super::ObservationClass, serde_json::Value, &'static str), super::types::MantleError> {
    match invocation {
        super::args::MantleInvocation::Eval { .. } => {
            require_exit_zero(output.status_code)?;
            Ok((
                super::super::ObservationClass::Completed,
                super::eval_observe::normalize_eval(&output.stdout)?,
                "operation Mantle eval output passed its declared contract",
            ))
        }
        super::args::MantleInvocation::Search { limit, .. } => {
            require_exit_zero(output.status_code)?;
            Ok((
                super::super::ObservationClass::Completed,
                normalize_search(&output.stdout, *limit)?,
                "operation Mantle search output passed its declared contract",
            ))
        }
        super::args::MantleInvocation::Doctor { .. } => normalize_doctor_with_status(output),
        super::args::MantleInvocation::Sbom { format, .. } => {
            require_exit_zero(output.status_code)?;
            Ok((
                super::super::ObservationClass::Completed,
                normalize_sbom(&output.stdout, *format)?,
                "operation Mantle sbom output passed its declared contract",
            ))
        }
        super::args::MantleInvocation::Verify { target_kind, .. } => normalize_verify_with_status(output, *target_kind),
        super::args::MantleInvocation::Build { .. } => {
            require_exit_zero(output.status_code)?;
            Ok((
                super::super::ObservationClass::Completed,
                super::build_receipt::normalize_build(&output.stdout)?,
                "operation Mantle build output passed its declared contract",
            ))
        }
    }
}

fn require_exit_zero(status_code: Option<i32>) -> Result<(), super::types::MantleError> {
    if status_code != Some(SUCCESS_EXIT_CODE) {
        return Err(super::types::MantleError::NonZeroExit(status_code));
    }
    Ok(())
}

fn normalize_doctor_with_status(
    output: &crate::agent_node::ProcessOutput,
) -> Result<(super::super::ObservationClass, serde_json::Value, &'static str), super::types::MantleError> {
    if !matches!(output.status_code, Some(SUCCESS_EXIT_CODE | DOCTOR_FAILED_CHECKS_EXIT_CODE)) {
        return Err(super::types::MantleError::NonZeroExit(output.status_code));
    }
    let (is_ok, normalized) = normalize_doctor(&output.stdout)?;
    if output.status_code == Some(DOCTOR_FAILED_CHECKS_EXIT_CODE) && is_ok {
        return Err(super::types::MantleError::NonZeroExit(output.status_code));
    }
    if is_ok {
        Ok((
            super::super::ObservationClass::Completed,
            normalized,
            "operation Mantle doctor preflight checks passed",
        ))
    } else {
        Ok((
            super::super::ObservationClass::DeterministicFailure,
            normalized,
            "operation Mantle doctor preflight reported failing checks",
        ))
    }
}

fn normalize_verify_with_status(
    output: &crate::agent_node::ProcessOutput,
    target_kind: super::types::VerifyTargetKind,
) -> Result<(super::super::ObservationClass, serde_json::Value, &'static str), super::types::MantleError> {
    if !matches!(output.status_code, Some(SUCCESS_EXIT_CODE | VERIFY_FAILURE_EXIT_CODE)) {
        return Err(super::types::MantleError::NonZeroExit(output.status_code));
    }
    let outcome = super::receipt::normalize_verify(output, target_kind)?;
    if outcome.is_verified {
        require_exit_zero(output.status_code)?;
        Ok((super::super::ObservationClass::Completed, outcome.value, "operation Mantle verification succeeded"))
    } else {
        Ok((
            super::super::ObservationClass::DeterministicFailure,
            outcome.value,
            "operation Mantle verification failed closed (unverified, mismatched, or zero entries checked)",
        ))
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

fn normalize_doctor(stdout: &[u8]) -> Result<(bool, serde_json::Value), super::types::MantleError> {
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
    Ok((
        is_ok,
        serde_json::json!({
            "checks": checks,
            "checks_count": checks_count,
            "method": "doctor",
            "ok": is_ok,
            "profile": profile,
            "receipt_blake3": receipt_blake3,
            "schema": schema,
        }),
    ))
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
