//! Pillar #5b: Noble `.nssa`/`.npkg` Gate Adapter.
//!
//! Invokes `noble guard-nssa <file.nssa> --json` (and optionally
//! `noble valence-export --nssa ... --spec-id ... --contract-id ... [--npkg ...] --json`)
//! via direct `Command::new` argv forwarding (never `sh -c`).
//!
//! Strict TCB rule:
//! - NEVER fabricates `verdict: "verified"`.
//! - Passes through Noble's exact verdict (`verified` ONLY when a real `.npkg` v3 or
//!   evidence verification succeeded and returned a canonical 64-hex `proof_artifact_hash`;
//!   `unknown` for `.nssa`-only checks; `refuted` on tamper/guard error).

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;
use serde::Serialize;

use super::valence_cache::ValenceVerdict;
use super::valence_cache::ValenceVerificationCache;
use super::valence_cache::validate_blake3_hex;

/// Schema identifier for Lattice's Noble gate report.
pub const NOBLE_GATE_SCHEMA: &str = "lattice.noble-gate.v1";

/// Expected schema identifier emitted by `noble guard-nssa --json`.
pub const GUARD_NSSA_SCHEMA: &str = "noble.guard-nssa.v1";

const DEFAULT_NOBLE_BIN: &str = "noble";

/// Request configuring a Noble `.nssa`/`.npkg` gate evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NobleGateRequest {
    pub nssa_path: PathBuf,
    pub noble_bin: Option<PathBuf>,
    pub spec_id: Option<String>,
    pub contract_id: Option<String>,
    pub npkg_path: Option<PathBuf>,
    pub evidence_path: Option<PathBuf>,
    pub repo: Option<String>,
}

impl NobleGateRequest {
    /// Creates a minimal `.nssa`-only shift-left guard request using `noble` on `PATH`.
    #[must_use]
    pub fn for_nssa(nssa_path: impl Into<PathBuf>) -> Self {
        Self {
            nssa_path: nssa_path.into(),
            noble_bin: None,
            spec_id: None,
            contract_id: None,
            npkg_path: None,
            evidence_path: None,
            repo: None,
        }
    }
}

/// Function entry emitted by `noble guard-nssa --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NobleGuardedFunction {
    pub name: String,
    pub canonical_fn_blake3: String,
    pub has_precondition: bool,
    pub param_count: usize,
}

/// Diagnostic entry emitted by `noble guard-nssa --json` or the gate adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NobleGuardDiagnostic {
    pub code: String,
    pub severity: String,
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RawGuardNssaReport {
    schema: String,
    ok: bool,
    file: String,
    functions: Vec<NobleGuardedFunction>,
    diagnostics: Vec<NobleGuardDiagnostic>,
}

/// Deterministic Noble gate evaluation report (`lattice.noble-gate.v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NobleGateReport {
    pub schema: String,
    pub ok: bool,
    pub nssa_path: String,
    pub verdict: ValenceVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_fn_blake3: Option<String>,
    pub functions: Vec<NobleGuardedFunction>,
    pub diagnostics: Vec<NobleGuardDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valence_cache: Option<ValenceVerificationCache>,
}

/// Evaluates a Noble `.nssa` kernel (and optionally exports/verifies a Valence cache
/// entry via `noble valence-export`) under strict TCB non-fabrication rules.
pub fn evaluate_noble_gate(req: &NobleGateRequest) -> Result<NobleGateReport, String> {
    if req.nssa_path.as_os_str().is_empty() {
        return Err("field `nssa_path` must not be empty".to_owned());
    }

    let export_ids = match (&req.spec_id, &req.contract_id) {
        (Some(spec), Some(contract)) => {
            validate_blake3_hex("spec_id", spec)?;
            validate_blake3_hex("contract_id", contract)?;
            Some((spec.as_str(), contract.as_str()))
        }
        (None, None) => {
            if req.npkg_path.is_some() || req.evidence_path.is_some() {
                return Err(
                    "`npkg_path` or `evidence_path` requires both `spec_id` and `contract_id`".to_owned(),
                );
            }
            None
        }
        _ => {
            return Err("`spec_id` and `contract_id` must either both be provided or both omitted".to_owned());
        }
    };

    if let Some(repo) = &req.repo
        && repo.trim().is_empty()
    {
        return Err("field `repo` must not be blank".to_owned());
    }

    let noble_bin = req
        .noble_bin
        .as_deref()
        .unwrap_or_else(|| Path::new(DEFAULT_NOBLE_BIN));

    let guard_output = Command::new(noble_bin)
        .arg("guard-nssa")
        .arg(&req.nssa_path)
        .arg("--json")
        .output()
        .map_err(|error| {
            format!(
                "failed invoking `{}` guard-nssa: {error}",
                noble_bin.display()
            )
        })?;

    let guard_stdout = String::from_utf8(guard_output.stdout).map_err(|error| {
        format!("`noble guard-nssa` produced non-UTF-8 stdout: {error}")
    })?;
    let guard_stderr = String::from_utf8_lossy(&guard_output.stderr).trim().to_owned();

    if guard_stdout.trim().is_empty() {
        return Err(format!(
            "`noble guard-nssa` exited with status {} and empty stdout{}",
            guard_output.status,
            if guard_stderr.is_empty() {
                String::new()
            } else {
                format!(": {guard_stderr}")
            }
        ));
    }

    let guard_report = parse_guard_nssa_json(&guard_stdout)?;
    let has_verification_evidence = req.npkg_path.is_some() || req.evidence_path.is_some();

    if !guard_report.ok || !guard_output.status.success() {
        return build_noble_gate_report(
            &req.nssa_path,
            guard_report,
            None,
            has_verification_evidence,
            None,
        );
    }

    let Some((spec_id, contract_id)) = export_ids else {
        return build_noble_gate_report(
            &req.nssa_path,
            guard_report,
            None,
            false,
            None,
        );
    };

    let mut export_cmd = Command::new(noble_bin);
    export_cmd
        .arg("valence-export")
        .arg("--nssa")
        .arg(&req.nssa_path)
        .arg("--spec-id")
        .arg(spec_id)
        .arg("--contract-id")
        .arg(contract_id);
    if let Some(npkg) = &req.npkg_path {
        export_cmd.arg("--npkg").arg(npkg);
    }
    if let Some(evidence) = &req.evidence_path {
        export_cmd.arg("--evidence").arg(evidence);
    }
    if let Some(repo) = &req.repo {
        export_cmd.arg("--repo").arg(repo.trim());
    }
    export_cmd.arg("--json");

    let export_output = export_cmd.output().map_err(|error| {
        format!(
            "failed invoking `{}` valence-export: {error}",
            noble_bin.display()
        )
    })?;

    let export_stdout = String::from_utf8(export_output.stdout).map_err(|error| {
        format!("`noble valence-export` produced non-UTF-8 stdout: {error}")
    })?;
    let export_stderr = String::from_utf8_lossy(&export_output.stderr).trim().to_owned();

    if !export_output.status.success() {
        let reason = if !export_stderr.is_empty() {
            export_stderr
        } else if !export_stdout.trim().is_empty() {
            export_stdout.trim().to_owned()
        } else {
            format!(
                "`noble valence-export` exited with status {}",
                export_output.status
            )
        };
        return build_noble_gate_report(
            &req.nssa_path,
            guard_report,
            None,
            has_verification_evidence,
            Some(reason),
        );
    }

    let cache = parse_valence_export_json(&export_stdout)?;
    build_noble_gate_report(
        &req.nssa_path,
        guard_report,
        Some(cache),
        has_verification_evidence,
        None,
    )
}

fn parse_guard_nssa_json(raw_json: &str) -> Result<RawGuardNssaReport, String> {
    let report: RawGuardNssaReport = serde_json::from_str(raw_json)
        .map_err(|error| format!("invalid `noble guard-nssa --json` payload: {error}"))?;
    if report.schema != GUARD_NSSA_SCHEMA {
        return Err(format!(
            "unexpected `noble guard-nssa` schema `{}`; expected `{GUARD_NSSA_SCHEMA}`",
            report.schema
        ));
    }
    for function in &report.functions {
        validate_blake3_hex("functions.canonical_fn_blake3", &function.canonical_fn_blake3)?;
    }
    Ok(report)
}

fn parse_valence_export_json(raw_json: &str) -> Result<ValenceVerificationCache, String> {
    let cache: ValenceVerificationCache = serde_json::from_str(raw_json)
        .map_err(|error| format!("invalid `noble valence-export --json` payload: {error}"))?;
    cache.validate()?;
    Ok(cache)
}

fn build_noble_gate_report(
    nssa_path: &Path,
    guard: RawGuardNssaReport,
    valence_cache: Option<ValenceVerificationCache>,
    has_verification_evidence: bool,
    export_failure: Option<String>,
) -> Result<NobleGateReport, String> {
    let canonical_fn_blake3 = guard
        .functions
        .first()
        .map(|function| function.canonical_fn_blake3.clone());
    let mut diagnostics = guard.diagnostics;

    if let Some(failure_msg) = export_failure {
        diagnostics.push(NobleGuardDiagnostic {
            code: "E_NOBLE_VALENCE_EXPORT".to_owned(),
            severity: "error".to_owned(),
            line: 0,
            message: failure_msg,
        });
        return Ok(NobleGateReport {
            schema: NOBLE_GATE_SCHEMA.to_owned(),
            ok: false,
            nssa_path: nssa_path.display().to_string(),
            verdict: ValenceVerdict::Refuted,
            canonical_fn_blake3,
            functions: guard.functions,
            diagnostics,
            valence_cache: None,
        });
    }

    if !guard.ok {
        return Ok(NobleGateReport {
            schema: NOBLE_GATE_SCHEMA.to_owned(),
            ok: false,
            nssa_path: nssa_path.display().to_string(),
            verdict: ValenceVerdict::Refuted,
            canonical_fn_blake3,
            functions: guard.functions,
            diagnostics,
            valence_cache,
        });
    }

    let Some(cache) = valence_cache else {
        // Strict TCB invariant: `.nssa`-only guard pass MUST NEVER fabricate `verified`.
        return Ok(NobleGateReport {
            schema: NOBLE_GATE_SCHEMA.to_owned(),
            ok: true,
            nssa_path: nssa_path.display().to_string(),
            verdict: ValenceVerdict::Unknown,
            canonical_fn_blake3,
            functions: guard.functions,
            diagnostics,
            valence_cache: None,
        });
    };

    if cache.entries.is_empty() {
        return Err("`noble valence-export` returned zero cache entries".to_owned());
    }

    let mut saw_refuted = false;
    let mut all_verified = true;
    for receipt in cache.entries.values() {
        match receipt.verdict {
            ValenceVerdict::Verified => {
                // Strict TCB non-fabrication defense-in-depth: refuse any `verified`
                // claim without real `.npkg`/evidence input and a canonical proof hash.
                if !has_verification_evidence {
                    return Err(
                        "TCB violation: `noble valence-export` returned `verified` without `.npkg` or evidence input"
                            .to_owned(),
                    );
                }
                if receipt.proof_artifact_hash.is_none() {
                    return Err(
                        "TCB violation: `noble valence-export` returned `verified` without `proof_artifact_hash`"
                            .to_owned(),
                    );
                }
            }
            ValenceVerdict::Refuted => {
                saw_refuted = true;
                all_verified = false;
            }
            ValenceVerdict::Unknown => {
                all_verified = false;
            }
        }
    }

    let verdict = if saw_refuted {
        ValenceVerdict::Refuted
    } else if all_verified {
        ValenceVerdict::Verified
    } else {
        ValenceVerdict::Unknown
    };

    let ok = verdict != ValenceVerdict::Refuted;

    Ok(NobleGateReport {
        schema: NOBLE_GATE_SCHEMA.to_owned(),
        ok,
        nssa_path: nssa_path.display().to_string(),
        verdict,
        canonical_fn_blake3,
        functions: guard.functions,
        diagnostics,
        valence_cache: Some(cache),
    })
}

/// Pure helper that evaluates pre-captured `noble guard-nssa --json` and optional
/// `noble valence-export --json` payloads under the exact same strict TCB rules as
/// [`evaluate_noble_gate`].
pub fn evaluate_noble_gate_payloads(
    nssa_path: &Path,
    guard_json: &str,
    valence_export_json: Option<&str>,
    has_verification_evidence: bool,
) -> Result<NobleGateReport, String> {
    let guard = parse_guard_nssa_json(guard_json)?;
    let cache = match valence_export_json {
        Some(raw) => Some(parse_valence_export_json(raw)?),
        None => None,
    };
    build_noble_gate_report(nssa_path, guard, cache, has_verification_evidence, None)
}
