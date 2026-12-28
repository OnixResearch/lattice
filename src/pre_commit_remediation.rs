//! Structured Remediation Receipts v2 and async Mneme observation bundle export
//! for `lattice pre-commit`.
//!
//! Provides:
//! - [`RemediationViolation`]: normalized, secret-scrubbed failure diagnostic with optional
//!   auto-fix command hints.
//! - [`parse_node_violations`]: multi-format parser for `lattice` hygiene, `nickel-check`,
//!   `vein.pre-commit.v1`, `cargo-octet`, `cargo --message-format=json`, and generic fallback
//!   errors.
//! - [`write_mneme_lab_bundle`]: zero-block `0600` atomic export of `mneme.lab-run.v1` bundles
//!   under `<store_dir>/mneme-observations/`.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::error::Error;
use crate::error::Result;
use crate::pre_commit::PRE_COMMIT_HYGIENE_SCHEMA;
use crate::pre_commit::PRE_COMMIT_NICKEL_CHECK_SCHEMA;
use crate::pre_commit_semantic::PRE_COMMIT_CLAIM_FENCE_SCHEMA;
use crate::pre_commit_semantic::PRE_COMMIT_SCHEMA_DIFF_SCHEMA;

/// Wire schema identifier for async Mneme lab observation bundles.
pub const MNEME_LAB_RUN_SCHEMA: &str = "mneme.lab-run.v1";

/// Wire schema identifier for `vein pre-commit --json`.
pub const VEIN_PRE_COMMIT_SCHEMA: &str = "vein.pre-commit.v1";

/// Normalized, secret-scrubbed violation emitted by a failing pre-commit DAG node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemediationViolation {
    pub node_label: String,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub rule: String,
    pub message: String,
    pub auto_fixable: bool,
    pub fix_command: Option<String>,
}

/// Async Mneme observation bundle written to `<store_dir>/mneme-observations/<ts>-<tree_oid>.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MnemeLabBundle {
    pub schema: String,
    pub source: String,
    pub timestamp_epoch_secs: u64,
    pub tree_oid: String,
    pub workflow_path: String,
    pub workflow_name: String,
    pub workflow_revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_key: Option<String>,
    pub failed_node_labels: Vec<String>,
    pub failed_rules: Vec<String>,
    pub violations: Vec<RemediationViolation>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay_hint: Option<String>,
}

/// Defense-in-depth secret marker scrubber matching `lattice pre-commit` incident redaction rules.
#[must_use]
pub fn scrub_secret_markers(text: &str) -> String {
    static PEM_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static PEM_UNCLOSED_RE: OnceLock<Regex> = OnceLock::new();
    static AWS_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static GH_TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    static SLACK_TOKEN_RE: OnceLock<Regex> = OnceLock::new();
    static AGE_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static API_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static AUTH_SCHEME_RE: OnceLock<Regex> = OnceLock::new();
    static BEARER_RE: OnceLock<Regex> = OnceLock::new();
    static JWT_RE: OnceLock<Regex> = OnceLock::new();
    static SECRET_ENV_ASSIGN_RE: OnceLock<Regex> = OnceLock::new();
    static URL_CREDS_RE: OnceLock<Regex> = OnceLock::new();

    let pem_block_re = PEM_BLOCK_RE.get_or_init(|| {
        Regex::new(concat!(
            "-----BEGIN[ \\t]+[A-Z0-9 \\t]*",
            "PRIVATE[ \\t]+KEY(?:[ \\t]+BLOCK)?-----[\\s\\S]*?-----END[ \\t]+[A-Z0-9 \\t]*",
            "PRIVATE[ \\t]+KEY(?:[ \\t]+BLOCK)?-----"
        ))
        .expect("valid PEM block regex")
    });
    let pem_unclosed_re = PEM_UNCLOSED_RE.get_or_init(|| {
        Regex::new(concat!(
            "-----BEGIN[ \\t]+[A-Z0-9 \\t]*",
            "PRIVATE[ \\t]+KEY(?:[ \\t]+BLOCK)?-----[^\\n]*(?:\\r?\\n[ \\t]*\\S[^\\n]*)*"
        ))
        .expect("valid unclosed PEM regex")
    });
    let aws_key_re = AWS_KEY_RE.get_or_init(|| {
        Regex::new(concat!("(?:AK", "IA|AS", "IA)[0-9A-Z]{16}")).expect("valid AWS key regex")
    });
    let gh_token_re = GH_TOKEN_RE.get_or_init(|| {
        Regex::new(concat!(
            "(?:gh[pousr]_",
            "[A-Za-z0-9_]{10,}|github_pat_",
            "[A-Za-z0-9_]{10,})"
        ))
        .expect("valid GitHub token regex")
    });
    let slack_token_re = SLACK_TOKEN_RE.get_or_init(|| {
        Regex::new(concat!("xox", "[baprs]-[A-Za-z0-9-]{10,}")).expect("valid Slack token regex")
    });
    let age_key_re = AGE_KEY_RE.get_or_init(|| {
        Regex::new(concat!("AGE-SECRET-", "KEY-1[0-9A-Z]{40,}")).expect("valid Age secret key regex")
    });
    let api_key_re = API_KEY_RE.get_or_init(|| {
        Regex::new(concat!("sk", "-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}")).expect("valid API key regex")
    });
    let auth_scheme_re = AUTH_SCHEME_RE.get_or_init(|| {
        Regex::new(r"(?i)(Authorization\s*:\s*(?:Basic|Token)\s+)[A-Za-z0-9._~+/=-]{8,}")
            .expect("valid Authorization Basic/Token regex")
    });
    let bearer_re = BEARER_RE.get_or_init(|| {
        Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]{16,}").expect("valid Bearer token regex")
    });
    let jwt_re = JWT_RE.get_or_init(|| {
        Regex::new(r"eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").expect("valid JWT regex")
    });
    let secret_env_assign_re = SECRET_ENV_ASSIGN_RE.get_or_init(|| {
        Regex::new(concat!(
            r#"(?i)\b([A-Z0-9_]*(?:_SECRET|_TOKEN|_PASSWORD)|AWS_SECRET_"#,
            r#"ACCESS_KEY)(\s*=\s*)(?:"[^"\r\n]{4,}"|'[^'\r\n]{4,}'|[^\s"'`<>]{4,})"#
        ))
        .expect("valid secret env assignment regex")
    });
    let url_creds_re = URL_CREDS_RE
        .get_or_init(|| Regex::new(r"://[^:/@\s]+:[^/@\s]+@").expect("valid URL credentials regex"));

    let s = pem_block_re.replace_all(text, "[REDACTED_PRIVATE_KEY]");
    let s = pem_unclosed_re.replace_all(&s, "[REDACTED_PRIVATE_KEY]");
    let s = aws_key_re.replace_all(&s, "[REDACTED_AWS_KEY]");
    let s = gh_token_re.replace_all(&s, "[REDACTED_GH_TOKEN]");
    let s = slack_token_re.replace_all(&s, "[REDACTED_SLACK_TOKEN]");
    let s = age_key_re.replace_all(&s, "[REDACTED_AGE_KEY]");
    let s = api_key_re.replace_all(&s, "[REDACTED_API_KEY]");
    let s = auth_scheme_re.replace_all(&s, "${1}[REDACTED_TOKEN]");
    let s = bearer_re.replace_all(&s, "Bearer [REDACTED_TOKEN]");
    let s = jwt_re.replace_all(&s, "[REDACTED_JWT]");
    let s = secret_env_assign_re.replace_all(&s, |caps: &regex::Captures<'_>| {
        let full = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
        if full.contains("[REDACTED_") {
            full.to_owned()
        } else {
            format!("{}{}[REDACTED_SECRET]", &caps[1], &caps[2])
        }
    });
    url_creds_re
        .replace_all(&s, "://[REDACTED_CREDENTIALS]@")
        .into_owned()
}

/// Parse structured JSON or text diagnostics from a failed pre-commit node into
/// deduplicated, secret-scrubbed [`RemediationViolation`] entries.
///
/// Always applies `scrub` to every string field in every returned violation so
/// secrets never leak into remediation receipts.
pub fn parse_node_violations(
    node_label: &str,
    stdout: &str,
    stderr: &str,
    error: &str,
    scrub: impl Fn(&str) -> String,
) -> Vec<RemediationViolation> {
    let mut raw = Vec::new();

    for stream in [stdout, stderr] {
        if stream.trim().is_empty() {
            continue;
        }
        for value in extract_json_values(stream) {
            parse_json_value(node_label, &value, &mut raw);
        }
    }

    for stream in [stderr, stdout] {
        if stream.trim().is_empty() {
            continue;
        }
        parse_hygiene_text(node_label, stream, &mut raw);
        parse_nickel_check_text(node_label, stream, &mut raw);
        parse_schema_diff_text(node_label, stream, &mut raw);
        parse_claim_fence_text(node_label, stream, &mut raw);
        parse_octet_text(node_label, stream, &mut raw);
    }

    if raw.is_empty() {
        let fallback_msg = first_non_empty_fallback(error, stderr, stdout);
        raw.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file: None,
            line: None,
            rule: "node-failure".to_owned(),
            message: fallback_msg,
            auto_fixable: false,
            fix_command: None,
        });
    }

    let mut seen = HashSet::new();
    let mut cleaned = Vec::with_capacity(raw.len());
    for violation in raw {
        let scrubbed = scrub_violation(violation, &scrub);
        let dedup_key = (
            scrubbed.file.clone(),
            scrubbed.line,
            scrubbed.rule.clone(),
            scrubbed.message.clone(),
        );
        if seen.insert(dedup_key) {
            cleaned.push(scrubbed);
        }
    }
    cleaned
}

/// Write a zero-block `mneme.lab-run.v1` observation bundle under
/// `<store_dir>/mneme-observations/<timestamp>-<tree_oid>.json` (mode `0600` on Unix)
/// with all string fields scrubbed of secret markers.
pub fn write_mneme_lab_bundle(store_dir: &Path, incident_json: &Value) -> Result<PathBuf> {
    let timestamp_epoch_secs = incident_json
        .get("timestamp_epoch_secs")
        .and_then(Value::as_u64)
        .unwrap_or_else(current_epoch_secs);

    let raw_tree_oid = incident_json
        .get("tree_oid")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let safe_tree_oid = sanitize_filename_token(raw_tree_oid);
    let workflow_path = scrub_secret_markers(
        incident_json
            .get("workflow_path")
            .and_then(Value::as_str)
            .unwrap_or("workflows/pre-commit.ncl"),
    );
    let workflow_name = scrub_secret_markers(
        incident_json
            .get("workflow_name")
            .and_then(Value::as_str)
            .unwrap_or("pre-commit"),
    );
    let workflow_revision = scrub_secret_markers(
        incident_json
            .get("workflow_revision")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let run_id = incident_json.get("run_id").and_then(Value::as_u64);
    let staged_key = incident_json
        .get("staged_key")
        .and_then(Value::as_str)
        .map(scrub_secret_markers);
    let replay_hint = incident_json
        .get("replay_hint")
        .and_then(Value::as_str)
        .map(scrub_secret_markers);

    let mut violations = extract_incident_violations(incident_json);
    let mut failed_node_set = BTreeSet::new();
    let mut failed_rule_set = BTreeSet::new();

    if let Some(nodes) = incident_json.get("failed_nodes").and_then(Value::as_array) {
        for node in nodes {
            if let Some(label) = node.get("label").and_then(Value::as_str) {
                failed_node_set.insert(scrub_secret_markers(label));
            }
        }
    }

    for violation in &mut violations {
        *violation = scrub_violation(violation.clone(), &scrub_secret_markers);
        failed_node_set.insert(violation.node_label.clone());
        failed_rule_set.insert(violation.rule.clone());
    }

    let failed_node_labels: Vec<String> = failed_node_set.into_iter().collect();
    let failed_rules: Vec<String> = failed_rule_set.into_iter().collect();

    let summary = scrub_secret_markers(&format!(
        "pre-commit failed on {} node(s) with {} violation(s) [rules: {}]",
        failed_node_labels.len(),
        violations.len(),
        if failed_rules.is_empty() {
            "none".to_owned()
        } else {
            failed_rules.join(", ")
        }
    ));

    let bundle = MnemeLabBundle {
        schema: MNEME_LAB_RUN_SCHEMA.to_owned(),
        source: "lattice.pre-commit".to_owned(),
        timestamp_epoch_secs,
        tree_oid: scrub_secret_markers(raw_tree_oid),
        workflow_path,
        workflow_name,
        workflow_revision,
        run_id,
        staged_key,
        failed_node_labels,
        failed_rules,
        violations,
        summary,
        replay_hint,
    };

    let out_path = store_dir
        .join("mneme-observations")
        .join(format!("{timestamp_epoch_secs}-{safe_tree_oid}.json"));
    write_json_atomic_0600(&out_path, &bundle)?;
    Ok(out_path)
}

fn extract_incident_violations(incident_json: &Value) -> Vec<RemediationViolation> {
    if let Some(arr) = incident_json
        .get("violations")
        .or_else(|| incident_json.get("remediation_violations"))
        .and_then(Value::as_array)
    {
        let mut parsed = Vec::new();
        for item in arr {
            if let Ok(v) = serde_json::from_value::<RemediationViolation>(item.clone()) {
                parsed.push(v);
            }
        }
        if !parsed.is_empty() {
            return parsed;
        }
    }

    let mut out = Vec::new();
    if let Some(nodes) = incident_json.get("failed_nodes").and_then(Value::as_array) {
        for node in nodes {
            let label = node.get("label").and_then(Value::as_str).unwrap_or("unknown");
            let stdout = node.get("stdout").and_then(Value::as_str).unwrap_or("");
            let stderr = node.get("stderr").and_then(Value::as_str).unwrap_or("");
            let error = node.get("error").and_then(Value::as_str).unwrap_or("");
            out.extend(parse_node_violations(
                label,
                stdout,
                stderr,
                error,
                scrub_secret_markers,
            ));
        }
    }
    out
}

fn scrub_violation(v: RemediationViolation, scrub: &impl Fn(&str) -> String) -> RemediationViolation {
    RemediationViolation {
        node_label: scrub(&v.node_label),
        file: v.file.map(|f| scrub(&f)),
        line: v.line,
        rule: scrub(&v.rule),
        message: scrub(&v.message),
        auto_fixable: v.auto_fixable,
        fix_command: v.fix_command.map(|cmd| scrub(&cmd)),
    }
}

fn is_generic_exit_status_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.starts_with("shell command exited with status")
        || lower.starts_with("command exited with status")
        || lower.starts_with("process exited with status")
        || lower.starts_with("exited with status")
}

fn first_non_empty_fallback(error: &str, stderr: &str, stdout: &str) -> String {
    let trimmed_error = error.trim();
    if !trimmed_error.is_empty() && !is_generic_exit_status_error(trimmed_error) {
        return trimmed_error.to_owned();
    }
    for stream in [stderr, stdout] {
        if let Some(line) = stream.lines().map(str::trim).find(|line| !line.is_empty()) {
            return line.to_owned();
        }
    }
    if !trimmed_error.is_empty() {
        return trimmed_error.to_owned();
    }
    "node execution failed".to_owned()
}

fn extract_json_values(text: &str) -> Vec<Value> {
    let mut values = Vec::new();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return values;
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let mut parsed_any = false;
        let stream = serde_json::Deserializer::from_str(trimmed).into_iter::<Value>();
        for item in stream {
            match item {
                Ok(val) => {
                    parsed_any = true;
                    values.push(val);
                }
                Err(_) => break,
            }
        }
        if parsed_any {
            return values;
        }
    }

    // Mixed log + JSON lines or embedded JSON blocks.
    let bytes = text.as_bytes();
    let mut offset = 0usize;
    while offset < bytes.len() {
        let line_start = offset;
        let line_end = bytes[offset..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |rel| offset + rel);
        let line = text[line_start..line_end].trim();

        if line.starts_with('{') || line.starts_with('[') {
            if let Ok(val) = serde_json::from_str::<Value>(line) {
                values.push(val);
                offset = (line_end + 1).min(bytes.len());
                continue;
            }
            let mut stream = serde_json::Deserializer::from_str(&text[line_start..]).into_iter::<Value>();
            if let Some(Ok(val)) = stream.next() {
                let consumed = stream.byte_offset();
                values.push(val);
                if consumed > 0 {
                    offset = (line_start + consumed).min(bytes.len());
                    continue;
                }
            }
        }

        offset = (line_end + 1).min(bytes.len());
    }

    values
}

fn parse_json_value(node_label: &str, value: &Value, out: &mut Vec<RemediationViolation>) {
    if let Some(arr) = value.as_array() {
        for item in arr {
            parse_json_value(node_label, item, out);
        }
        return;
    }
    let Some(obj) = value.as_object() else {
        return;
    };

    if let Some(schema) = obj.get("schema").and_then(Value::as_str) {
        match schema {
            PRE_COMMIT_HYGIENE_SCHEMA => {
                parse_hygiene_json(node_label, obj, out);
                return;
            }
            PRE_COMMIT_NICKEL_CHECK_SCHEMA => {
                parse_nickel_check_json(node_label, obj, out);
                return;
            }
            VEIN_PRE_COMMIT_SCHEMA => {
                parse_vein_json(node_label, obj, out);
                return;
            }
            PRE_COMMIT_SCHEMA_DIFF_SCHEMA => {
                parse_schema_diff_json(node_label, obj, out);
                return;
            }
            PRE_COMMIT_CLAIM_FENCE_SCHEMA => {
                parse_claim_fence_json(node_label, obj, out);
                return;
            }
            s if s.contains("octet") => {
                parse_octet_json(node_label, obj, out);
                return;
            }
            _ => {}
        }
    }

    if obj.get("reason").and_then(Value::as_str) == Some("compiler-message") {
        parse_cargo_compiler_message(node_label, obj, out);
        return;
    }

    if looks_like_octet_object(obj) {
        parse_octet_json(node_label, obj, out);
    }
}

fn parse_hygiene_json(
    node_label: &str,
    obj: &serde_json::Map<String, Value>,
    out: &mut Vec<RemediationViolation>,
) {
    let Some(violations) = obj.get("violations").and_then(Value::as_array) else {
        return;
    };
    for item in violations {
        let rule = item
            .get("rule")
            .and_then(Value::as_str)
            .unwrap_or("hygiene")
            .to_owned();
        let file = item.get("path").and_then(Value::as_str).map(ToOwned::to_owned);
        let line = item.get("line").and_then(Value::as_u64);
        let message = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("hygiene violation")
            .to_owned();
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file,
            line,
            rule,
            message,
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn parse_nickel_check_json(
    node_label: &str,
    obj: &serde_json::Map<String, Value>,
    out: &mut Vec<RemediationViolation>,
) {
    let Some(results) = obj.get("results").and_then(Value::as_array) else {
        return;
    };
    for item in results {
        if item.get("passed").and_then(Value::as_bool).unwrap_or(true) {
            continue;
        }
        let mode = item.get("mode").and_then(Value::as_str).unwrap_or("check");
        let file = item.get("path").and_then(Value::as_str).map(ToOwned::to_owned);
        let message = item
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("nickel-check failed")
            .to_owned();
        let line = extract_line_hint(&message);
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file,
            line,
            rule: format!("nickel-check:{mode}"),
            message,
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn is_vein_advisory_severity(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "info" | "note" | "warning" | "warn" | "advisory" | "hint")
}

fn is_vein_entry_blocking(entry: &Value) -> bool {
    if let Some(blocking) = entry.get("blocking").and_then(Value::as_bool) {
        return blocking;
    }
    // Mneme severity is authoritative when both fields are present; generic
    // severity is only a legacy fallback.
    for key in ["mneme_severity", "severity"] {
        if let Some(severity) = non_empty_str(entry, key) {
            return !is_vein_advisory_severity(severity);
        }
    }
    true
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
}

fn relative_path_candidate(raw: &str, repo_root: Option<&str>) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(root) = repo_root {
        let root = root.trim().trim_end_matches('/');
        if !root.is_empty() {
            if let Some(rest) = raw
                .strip_prefix(root)
                .and_then(|rest| rest.strip_prefix('/'))
                .map(str::trim)
                .filter(|rest| !rest.is_empty())
            {
                return Some(rest.to_owned());
            }
        }
    }
    if Path::new(raw).is_absolute() {
        return None;
    }
    Some(raw.to_owned())
}

fn resolve_vein_entry_path(entry: &Value, fallback: Option<&String>, repo_root: Option<&str>) -> Option<String> {
    let mut absolute_fallback: Option<String> = None;
    for key in ["rel_path", "path", "file"] {
        let Some(raw) = entry.get(key).and_then(Value::as_str) else {
            continue;
        };
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        if let Some(relative) = relative_path_candidate(raw, repo_root) {
            return Some(relative);
        }
        if absolute_fallback.is_none() {
            absolute_fallback = Some(raw.to_owned());
        }
    }
    if let Some(fallback) = fallback {
        let fallback = fallback.trim();
        if !fallback.is_empty() {
            if let Some(relative) = relative_path_candidate(fallback, repo_root) {
                return Some(relative);
            }
            if absolute_fallback.is_none() {
                absolute_fallback = Some(fallback.to_owned());
            }
        }
    }
    absolute_fallback
}

fn find_matching_vein_finding(
    file_findings: &[(Option<String>, &Value)],
    consumed: &[bool],
    remediation: &Value,
    remediation_path: Option<&str>,
) -> Option<usize> {
    let remediation_kind = remediation.get("kind").and_then(Value::as_str);
    let remediation_symbol = remediation.get("symbol").and_then(Value::as_str);
    let remediation_line = remediation.get("line").and_then(Value::as_u64);
    let mut best: Option<(u32, usize)> = None;
    for (idx, (finding_path, finding)) in file_findings.iter().enumerate() {
        if consumed[idx] {
            continue;
        }
        let mut score = 0u32;
        if let (Some(remediation_path), Some(finding_path)) = (remediation_path, finding_path.as_deref()) {
            if remediation_path != finding_path {
                continue;
            }
            score += 4;
        }
        if let Some(kind) = remediation_kind {
            if let Some(finding_kind) = finding.get("kind").and_then(Value::as_str) {
                if finding_kind != kind {
                    continue;
                }
                score += 2;
            }
        }
        if let Some(line) = remediation_line {
            if let Some(finding_line) = finding.get("line").and_then(Value::as_u64) {
                if finding_line != line {
                    continue;
                }
                score += 2;
            }
        }
        if let Some(symbol) = remediation_symbol {
            if let Some(finding_symbol) = finding.get("symbol").and_then(Value::as_str) {
                if finding_symbol != symbol {
                    continue;
                }
                score += 1;
            }
        }
        if score == 0 {
            continue;
        }
        match best {
            Some((best_score, _)) if score <= best_score => {}
            _ => best = Some((score, idx)),
        }
    }
    best.map(|(_, idx)| idx)
}

fn merge_remediation_with_finding(remediation: &Value, finding: Option<&Value>) -> Value {
    let Some(finding) = finding else {
        return remediation.clone();
    };
    let (Some(remediation_obj), Some(finding_obj)) = (remediation.as_object(), finding.as_object()) else {
        return remediation.clone();
    };
    let mut merged = serde_json::Map::new();
    for (key, value) in finding_obj {
        // Keep the remediation `action` hint authoritative for the violation message.
        if matches!(key.as_str(), "message" | "detail" | "summary") {
            continue;
        }
        merged.insert(key.clone(), value.clone());
    }
    for (key, value) in remediation_obj {
        merged.insert(key.clone(), value.clone());
    }
    let remediation_has_message = ["message", "detail", "summary", "action"]
        .iter()
        .any(|key| remediation_obj.get(*key).and_then(Value::as_str).is_some_and(|text| !text.trim().is_empty()));
    if !remediation_has_message {
        if let Some(message) = finding_obj.get("message") {
            merged.insert("message".to_owned(), message.clone());
        }
    }
    Value::Object(merged)
}

fn push_vein_finding(
    node_label: &str,
    finding: &Value,
    default_file: Option<&String>,
    repo_root: Option<&str>,
    out: &mut Vec<RemediationViolation>,
) {
    if !is_vein_entry_blocking(finding) {
        return;
    }
    let file = resolve_vein_entry_path(finding, default_file, repo_root);
    let line = finding
        .get("line")
        .and_then(Value::as_u64)
        .or_else(|| finding.pointer("/span/line").and_then(Value::as_u64));
    let kind = non_empty_str(finding, "kind");
    let rule = non_empty_str(finding, "mneme_rule_id")
        .or_else(|| {
            if kind == Some("mneme-guard") {
                non_empty_str(finding, "symbol")
            } else {
                None
            }
        })
        .or(kind)
        .or_else(|| non_empty_str(finding, "rule"))
        .or_else(|| non_empty_str(finding, "code"))
        .or_else(|| non_empty_str(finding, "id"))
        .or_else(|| non_empty_str(finding, "symbol"))
        .unwrap_or("vein-finding")
        .to_owned();
    let message = non_empty_str(finding, "message")
        .or_else(|| non_empty_str(finding, "detail"))
        .or_else(|| non_empty_str(finding, "summary"))
        .or_else(|| non_empty_str(finding, "action"))
        .unwrap_or("vein finding")
        .to_owned();
    let has_repair = finding.get("suggested_repair").is_some_and(|val| match val {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Bool(b) => *b,
        Value::Array(arr) => !arr.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::Number(_) => true,
    });
    let explicit_auto_fixable = finding.get("auto_fixable").and_then(Value::as_bool).unwrap_or(false);
    let explicit_fix_cmd = finding
        .get("fix_command")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let auto_fixable = has_repair || explicit_auto_fixable || explicit_fix_cmd.is_some();
    let fix_command = explicit_fix_cmd.or_else(|| auto_fixable.then(|| "vein pre-commit --fix".to_owned()));
    out.push(RemediationViolation {
        node_label: node_label.to_owned(),
        file,
        line,
        rule,
        message,
        auto_fixable,
        fix_command,
    });
}

fn parse_vein_json(node_label: &str, obj: &serde_json::Map<String, Value>, out: &mut Vec<RemediationViolation>) {
    let repo_root = obj.get("repo").and_then(Value::as_str);
    let mut file_findings: Vec<(Option<String>, &Value)> = Vec::new();
    if let Some(files) = obj.get("files").and_then(Value::as_array) {
        for file_entry in files {
            let default_file = resolve_vein_entry_path(file_entry, None, repo_root);
            let Some(findings) = file_entry.get("findings").and_then(Value::as_array) else {
                continue;
            };
            for finding in findings {
                file_findings.push((default_file.clone(), finding));
            }
        }
    }

    let mut consumed = vec![false; file_findings.len()];
    if let Some(remediations) = obj.get("remediation").and_then(Value::as_array) {
        for entry in remediations {
            if !entry.is_object() {
                continue;
            }
            let rel_path = resolve_vein_entry_path(entry, None, repo_root);
            let matched_idx = find_matching_vein_finding(&file_findings, &consumed, entry, rel_path.as_deref());
            if let Some(idx) = matched_idx {
                consumed[idx] = true;
            }
            let matched_finding = matched_idx.map(|idx| file_findings[idx].1);
            let merged = merge_remediation_with_finding(entry, matched_finding);
            if is_vein_entry_blocking(&merged) {
                push_vein_finding(node_label, &merged, rel_path.as_ref(), repo_root, out);
            }
        }
    }

    for (idx, (default_file, finding)) in file_findings.iter().enumerate() {
        if consumed[idx] {
            continue;
        }
        push_vein_finding(node_label, finding, default_file.as_ref(), repo_root, out);
    }
}

fn parse_schema_diff_json(
    node_label: &str,
    obj: &serde_json::Map<String, Value>,
    out: &mut Vec<RemediationViolation>,
) {
    let Some(changes) = obj.get("changes").and_then(Value::as_array) else {
        return;
    };
    for change in changes {
        if !change.get("breaking").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let file = change.get("file").and_then(Value::as_str).map(ToOwned::to_owned);
        let pointer = change.get("pointer").and_then(Value::as_str).unwrap_or("/");
        let kind = change.get("kind").and_then(Value::as_str).unwrap_or("breaking");
        let detail = change
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("breaking schema change");
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file,
            line: None,
            rule: format!("schema-diff:{kind}"),
            message: format!("{pointer}: {detail}"),
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn parse_claim_fence_json(
    node_label: &str,
    obj: &serde_json::Map<String, Value>,
    out: &mut Vec<RemediationViolation>,
) {
    let Some(outside) = obj.get("outside_fence").and_then(Value::as_array) else {
        return;
    };
    for item in outside {
        let Some(path) = item.as_str() else {
            continue;
        };
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file: Some(path.to_owned()),
            line: None,
            rule: "claim-fence".to_owned(),
            message: format!("staged file outside claimed fence: {path}"),
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn looks_like_octet_object(obj: &serde_json::Map<String, Value>) -> bool {
    if obj.get("findings").is_some_and(Value::is_array)
        || obj.get("diagnostics").is_some_and(Value::is_array)
    {
        return true;
    }
    let has_rule = obj.contains_key("lint") || obj.contains_key("rule") || obj.contains_key("code");
    let has_msg = obj.contains_key("message");
    has_rule && has_msg && (obj.contains_key("file") || obj.contains_key("path") || obj.contains_key("fixable"))
}

fn parse_octet_json(
    node_label: &str,
    obj: &serde_json::Map<String, Value>,
    out: &mut Vec<RemediationViolation>,
) {
    if let Some(items) = obj
        .get("findings")
        .or_else(|| obj.get("diagnostics"))
        .and_then(Value::as_array)
    {
        let fallback_file = obj
            .get("file")
            .or_else(|| obj.get("path"))
            .and_then(Value::as_str);
        for item in items {
            if let Some(entry) = item.as_object() {
                push_octet_entry(node_label, entry, fallback_file, out);
            }
        }
        return;
    }

    push_octet_entry(node_label, obj, None, out);
}

fn push_octet_entry(
    node_label: &str,
    entry: &serde_json::Map<String, Value>,
    fallback_file: Option<&str>,
    out: &mut Vec<RemediationViolation>,
) {
    let rule = entry
        .get("rule")
        .or_else(|| entry.get("lint"))
        .or_else(|| entry.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("cargo-octet")
        .to_owned();
    let file = entry
        .get("file")
        .or_else(|| entry.get("path"))
        .and_then(Value::as_str)
        .or(fallback_file)
        .map(ToOwned::to_owned);
    let line = entry
        .get("line")
        .and_then(Value::as_u64)
        .or_else(|| entry.get("span").and_then(|s| s.get("line")).and_then(Value::as_u64));
    let message = entry
        .get("message")
        .or_else(|| entry.get("detail"))
        .and_then(Value::as_str)
        .unwrap_or("cargo-octet finding")
        .to_owned();

    let explicit_fix_cmd = entry
        .get("fix_command")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let auto_fixable = entry
        .get("auto_fixable")
        .or_else(|| entry.get("fixable"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || explicit_fix_cmd.is_some()
        || entry
            .get("suggested_fix")
            .or_else(|| entry.get("fix"))
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));

    let fix_command = if let Some(cmd) = explicit_fix_cmd {
        Some(cmd)
    } else if auto_fixable {
        Some(match &file {
            Some(f) => format!("cargo-octet fix {f}"),
            None => "cargo-octet fix".to_owned(),
        })
    } else {
        None
    };

    out.push(RemediationViolation {
        node_label: node_label.to_owned(),
        file,
        line,
        rule,
        message,
        auto_fixable,
        fix_command,
    });
}

fn parse_cargo_compiler_message(
    node_label: &str,
    obj: &serde_json::Map<String, Value>,
    out: &mut Vec<RemediationViolation>,
) {
    let Some(msg) = obj.get("message").and_then(Value::as_object) else {
        return;
    };
    if msg.get("level").and_then(Value::as_str) != Some("error") {
        return;
    }

    let message_text = msg
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("compiler error")
        .to_owned();
    let spans = msg.get("spans").and_then(Value::as_array);
    let primary_span = spans.and_then(|arr| {
        arr.iter()
            .find(|s| s.get("is_primary").and_then(Value::as_bool).unwrap_or(false))
            .or_else(|| arr.first())
    });

    // Skip rustc's trailing summary line ("aborting due to N previous errors") when spans are empty.
    if primary_span.is_none() && message_text.starts_with("aborting due to ") {
        return;
    }

    let file = primary_span
        .and_then(|s| s.get("file_name"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let line = primary_span
        .and_then(|s| s.get("line_start"))
        .and_then(Value::as_u64);
    let rule = msg
        .get("code")
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("rustc-error")
        .to_owned();

    let machine_applicable = has_machine_applicable_suggestion(msg);
    let fix_command = machine_applicable.then(|| {
        if rule.starts_with("clippy::") {
            "cargo clippy --fix --allow-staged".to_owned()
        } else {
            "cargo fix --allow-staged".to_owned()
        }
    });

    out.push(RemediationViolation {
        node_label: node_label.to_owned(),
        file,
        line,
        rule,
        message: message_text,
        auto_fixable: machine_applicable,
        fix_command,
    });
}

fn has_machine_applicable_suggestion(msg: &serde_json::Map<String, Value>) -> bool {
    if spans_have_machine_applicable(msg.get("spans")) {
        return true;
    }
    if let Some(children) = msg.get("children").and_then(Value::as_array) {
        for child in children {
            if spans_have_machine_applicable(child.get("spans")) {
                return true;
            }
        }
    }
    false
}

fn spans_have_machine_applicable(spans: Option<&Value>) -> bool {
    let Some(arr) = spans.and_then(Value::as_array) else {
        return false;
    };
    arr.iter().any(|span| {
        span.get("suggested_replacement")
            .and_then(Value::as_str)
            .is_some()
            && span.get("suggestion_applicability").and_then(Value::as_str) == Some("MachineApplicable")
    })
}

fn parse_hygiene_text(node_label: &str, text: &str, out: &mut Vec<RemediationViolation>) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^lattice pre-commit hygiene \[FAIL\] (.+):(\d+) \[([^\]]+)\]:\s*(.+)$")
            .expect("valid hygiene text regex")
    });
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(caps) = re.captures(trimmed) else {
            continue;
        };
        let file = caps.get(1).map(|m| m.as_str().to_owned());
        let line_no = caps.get(2).and_then(|m| m.as_str().parse::<u64>().ok());
        let rule = caps.get(3).map_or_else(|| "hygiene".to_owned(), |m| m.as_str().to_owned());
        let message = caps
            .get(4)
            .map_or_else(|| "hygiene violation".to_owned(), |m| m.as_str().to_owned());
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file,
            line: line_no,
            rule,
            message,
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn parse_nickel_check_text(node_label: &str, text: &str, out: &mut Vec<RemediationViolation>) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^lattice pre-commit nickel-check \[FAIL\] (\S+) \((typecheck|eval)\):\s*(.+)$")
            .expect("valid nickel-check text regex")
    });
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(caps) = re.captures(trimmed) else {
            continue;
        };
        let file = caps.get(1).map(|m| m.as_str().to_owned());
        let mode = caps.get(2).map_or("check", |m| m.as_str());
        let message = caps
            .get(3)
            .map_or_else(|| "nickel-check failed".to_owned(), |m| m.as_str().to_owned());
        let line_no = extract_line_hint(&message);
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file,
            line: line_no,
            rule: format!("nickel-check:{mode}"),
            message,
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn parse_schema_diff_text(node_label: &str, text: &str, out: &mut Vec<RemediationViolation>) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^lattice pre-commit schema-diff \[FAIL\] (\S+) (\S+) \[([^\]]+)\]:\s*(.+)$")
            .expect("valid schema-diff text regex")
    });
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(caps) = re.captures(trimmed) else {
            continue;
        };
        let file = caps.get(1).map(|m| m.as_str().to_owned());
        let pointer = caps.get(2).map_or("/", |m| m.as_str());
        let kind = caps.get(3).map_or("breaking", |m| m.as_str());
        let detail = caps.get(4).map_or("breaking schema change", |m| m.as_str());
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file,
            line: None,
            rule: format!("schema-diff:{kind}"),
            message: format!("{pointer}: {detail}"),
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn parse_claim_fence_text(node_label: &str, text: &str, out: &mut Vec<RemediationViolation>) {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^lattice pre-commit claim-fence \[FAIL\]:\s*staged file outside claimed fence:\s*(.+)$")
            .expect("valid claim-fence text regex")
    });
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(caps) = re.captures(trimmed) else {
            continue;
        };
        let path = caps.get(1).map(|m| m.as_str().trim().to_owned());
        let message = match &path {
            Some(p) => format!("staged file outside claimed fence: {p}"),
            None => "staged file outside claimed fence".to_owned(),
        };
        out.push(RemediationViolation {
            node_label: node_label.to_owned(),
            file: path,
            line: None,
            rule: "claim-fence".to_owned(),
            message,
            auto_fixable: false,
            fix_command: None,
        });
    }
}

fn parse_octet_text(node_label: &str, text: &str, out: &mut Vec<RemediationViolation>) {
    static COLON_RE: OnceLock<Regex> = OnceLock::new();
    static BRACKET_RE: OnceLock<Regex> = OnceLock::new();

    let colon_re = COLON_RE.get_or_init(|| {
        Regex::new(r"^([^\s:]+):(\d+)(?::\d+)?:\s*(?:error|warning|finding)?\s*\[?(?:octet::)?([a-zA-Z0-9_:-]+)\]?:\s*(.+)$")
            .expect("valid octet colon regex")
    });
    let bracket_re = BRACKET_RE.get_or_init(|| {
        Regex::new(r"^(?:cargo-octet|octet)\s+\[([^\]]+)\]\s+([^\s:]+):(\d+)(?::\d+)?\s*(?::|-)\s*(.+)$")
            .expect("valid octet bracket regex")
    });

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(caps) = bracket_re.captures(trimmed) {
            let rule = caps.get(1).map_or("cargo-octet", |m| m.as_str()).to_owned();
            let file = caps.get(2).map(|m| m.as_str().to_owned());
            let line_no = caps.get(3).and_then(|m| m.as_str().parse::<u64>().ok());
            let message = caps
                .get(4)
                .map_or_else(|| "cargo-octet finding".to_owned(), |m| m.as_str().to_owned());
            let auto_fixable = trimmed.to_ascii_lowercase().contains("fixable");
            let fix_command = auto_fixable.then(|| match &file {
                Some(f) => format!("cargo-octet fix {f}"),
                None => "cargo-octet fix".to_owned(),
            });
            out.push(RemediationViolation {
                node_label: node_label.to_owned(),
                file,
                line: line_no,
                rule,
                message,
                auto_fixable,
                fix_command,
            });
            continue;
        }

        if trimmed.contains("octet::") || trimmed.contains("cargo-octet") {
            let Some(caps) = colon_re.captures(trimmed) else {
                continue;
            };
            let file = caps.get(1).map(|m| m.as_str().to_owned());
            let line_no = caps.get(2).and_then(|m| m.as_str().parse::<u64>().ok());
            let rule = caps.get(3).map_or("cargo-octet", |m| m.as_str()).to_owned();
            let message = caps
                .get(4)
                .map_or_else(|| "cargo-octet finding".to_owned(), |m| m.as_str().to_owned());
            let auto_fixable = trimmed.to_ascii_lowercase().contains("fixable");
            let fix_command = auto_fixable.then(|| match &file {
                Some(f) => format!("cargo-octet fix {f}"),
                None => "cargo-octet fix".to_owned(),
            });
            out.push(RemediationViolation {
                node_label: node_label.to_owned(),
                file,
                line: line_no,
                rule,
                message,
                auto_fixable,
                fix_command,
            });
        }
    }
}

fn extract_line_hint(text: &str) -> Option<u64> {
    static LINE_RE: OnceLock<Regex> = OnceLock::new();
    let re = LINE_RE.get_or_init(|| Regex::new(r"(?:line\s+|:)(\d+)(?::\d+|\b)").expect("valid line regex"));
    re.captures(text)
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

fn sanitize_filename_token(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_json_atomic_0600<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| Error::Io { source })?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|err| Error::Config {
        message: format!("failed to serialize JSON for {}: {err}", path.display()),
    })?;

    static ATOMIC_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("bundle");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600);
    }
    let mut file = open_opts.open(&tmp_path).map_err(|source| Error::Io { source })?;
    file.write_all(&bytes).map_err(|source| Error::Io { source })?;
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))
            .map_err(|source| Error::Io { source })?;
    }

    fs::rename(&tmp_path, path).map_err(|source| Error::Io { source })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hygiene_json_and_dedups_matching_stderr_text() {
        let stdout = serde_json::json!({
            "schema": PRE_COMMIT_HYGIENE_SCHEMA,
            "status": "fail",
            "staged_count": 1,
            "violations": [
                {
                    "rule": "ban-secrets",
                    "path": "src/auth.rs",
                    "line": 42,
                    "message": format!("found token {}", concat!("AK", "IAIOSFODNN7EXAMPLE"))
                }
            ]
        })
        .to_string();
        let stderr = format!(
            "lattice pre-commit hygiene [FAIL] src/auth.rs:42 [ban-secrets]: found token {}",
            concat!("AK", "IAIOSFODNN7EXAMPLE")
        );

        let violations = parse_node_violations("hygiene-shield", &stdout, &stderr, "exit 1", scrub_secret_markers);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].file.as_deref(), Some("src/auth.rs"));
        assert_eq!(violations[0].line, Some(42));
        assert_eq!(violations[0].rule, "ban-secrets");
        assert!(violations[0].message.contains("[REDACTED_AWS_KEY]"));
        assert!(!violations[0].message.contains(concat!("AK", "IA")));
    }

    #[test]
    fn parses_vein_findings_with_suggested_repair_as_auto_fixable() {
        let stdout = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "files": [
                {
                    "path": "src/lib.rs",
                    "findings": [
                        {
                            "rule": "duplicate-primitive",
                            "line": 17,
                            "message": "reuse shared helper",
                            "suggested_repair": "use shared::helper;"
                        },
                        {
                            "rule": "boundary-leak",
                            "line": 28,
                            "message": "manual refactor required",
                            "suggested_repair": null
                        }
                    ]
                }
            ]
        })
        .to_string();

        let violations = parse_node_violations("vein-guard", &stdout, "", "", scrub_secret_markers);
        assert_eq!(violations.len(), 2);
        assert!(violations[0].auto_fixable);
        assert_eq!(violations[0].fix_command.as_deref(), Some("vein pre-commit --fix"));
        assert!(!violations[1].auto_fixable);
        assert_eq!(violations[1].fix_command, None);
    }

    #[test]
    fn parses_vein_mneme_rule_id_kind_filters_non_blocking_and_handles_schema_diff_claim_fence_fallback() {
        // 1. Vein with `mneme_rule_id`, `kind`, and `blocking: false` filtering.
        let vein_json = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "files": [
                {
                    "path": "src/a.rs",
                    "findings": [
                        {
                            "mneme_rule_id": "mneme:no-sentinel",
                            "kind": "sentinel_leak",
                            "line": 10,
                            "blocking": true,
                            "message": "blocking sentinel"
                        },
                        {
                            "kind": "advisory_hint",
                            "line": 20,
                            "blocking": false,
                            "message": "non-blocking hint"
                        },
                        {
                            "kind": "duplicate_helper",
                            "line": 30,
                            "message": "use shared crate"
                        }
                    ]
                }
            ]
        })
        .to_string();
        let vein_v = parse_node_violations("vein", &vein_json, "", "", scrub_secret_markers);
        assert_eq!(vein_v.len(), 2);
        assert_eq!(vein_v[0].rule, "mneme:no-sentinel");
        assert_eq!(vein_v[1].rule, "duplicate_helper");

        // 2. Vein with `remediation[]` blocking array.
        let vein_rem = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "remediation": [
                {
                    "blocking": false,
                    "kind": "info_only",
                    "file": "src/b.rs",
                    "message": "ignored"
                },
                {
                    "blocking": true,
                    "mneme_rule_id": "mneme:guard-1",
                    "file": "src/b.rs",
                    "line": 9,
                    "message": "must fix",
                    "suggested_repair": "fix it"
                }
            ]
        })
        .to_string();
        let rem_v = parse_node_violations("vein", &vein_rem, "", "", scrub_secret_markers);
        assert_eq!(rem_v.len(), 1);
        assert_eq!(rem_v[0].rule, "mneme:guard-1");
        assert!(rem_v[0].auto_fixable);

        // 3. schema-diff JSON + text dedup.
        let sd_json = serde_json::json!({
            "schema": PRE_COMMIT_SCHEMA_DIFF_SCHEMA,
            "status": "fail",
            "allow_breaking": false,
            "checked_files": ["api.schema.json"],
            "breaking_count": 1,
            "non_breaking_count": 1,
            "changes": [
                {
                    "file": "api.schema.json",
                    "pointer": "/properties/old",
                    "kind": "property_removed",
                    "breaking": true,
                    "detail": "removed property `old`"
                },
                {
                    "file": "api.schema.json",
                    "pointer": "/properties/new",
                    "kind": "property_added",
                    "breaking": false,
                    "detail": "added property `new`"
                }
            ]
        })
        .to_string();
        let sd_text = "lattice pre-commit schema-diff [FAIL] api.schema.json /properties/old [property_removed]: removed property `old`";
        let sd_v = parse_node_violations("schema-diff", &sd_json, sd_text, "", scrub_secret_markers);
        assert_eq!(sd_v.len(), 1);
        assert_eq!(sd_v[0].rule, "schema-diff:property_removed");
        assert_eq!(sd_v[0].file.as_deref(), Some("api.schema.json"));

        // 4. claim-fence JSON + text dedup.
        let cf_json = serde_json::json!({
            "schema": PRE_COMMIT_CLAIM_FENCE_SCHEMA,
            "status": "fail",
            "active": true,
            "scopes": ["src/allowed"],
            "staged_count": 1,
            "outside_fence": ["src/other.rs"],
            "passed": false
        })
        .to_string();
        let cf_text = "lattice pre-commit claim-fence [FAIL]: staged file outside claimed fence: src/other.rs";
        let cf_v = parse_node_violations("claim-fence", &cf_json, cf_text, "", scrub_secret_markers);
        assert_eq!(cf_v.len(), 1);
        assert_eq!(cf_v[0].rule, "claim-fence");
        assert_eq!(cf_v[0].file.as_deref(), Some("src/other.rs"));

        // 5. Fallback prefers stderr/stdout over generic exit status error.
        let fb = parse_node_violations(
            "custom-test",
            "",
            "error: assertion failed in module foo\nstack trace...",
            "shell command exited with status 1",
            scrub_secret_markers,
        );
        assert_eq!(fb.len(), 1);
        assert_eq!(fb[0].message, "error: assertion failed in module foo");
    }

    #[test]
    fn parses_latest_vein_remediation_with_rel_path_action_rule_id_and_blocking() {
        let stdout = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "mode": "pre-commit",
            "repo": "/home/runner/work/repo",
            "status": "fail",
            "blocking_count": 1,
            "files": [
                {
                    "file": "/home/runner/work/repo/src/lib.rs",
                    "rel_path": "src/lib.rs",
                    "findings": [
                        {
                            "kind": "mneme-guard",
                            "symbol": "team.no_bad_call",
                            "line": 2,
                            "message": "bad (matched `bad_call()`)",
                            "mneme_rule_id": "team.no_bad_call",
                            "mneme_rule_kind": "forbidden_call_pattern",
                            "mneme_severity": "error",
                            "mneme_replacement_hint": "Use good_call()",
                            "auto_fixable": false
                        },
                        {
                            "kind": "mneme-guard",
                            "symbol": "team.warn_call",
                            "line": 3,
                            "message": "warn (matched `warn_call()`)",
                            "mneme_rule_id": "team.warn_call",
                            "mneme_severity": "warning",
                            "auto_fixable": false
                        }
                    ]
                }
            ],
            "remediation": [
                {
                    "rel_path": "src/lib.rs",
                    "line": 2,
                    "kind": "mneme-guard",
                    "symbol": "team.no_bad_call",
                    "blocking": true,
                    "auto_fixable": false,
                    "action": "Use good_call()"
                },
                {
                    "rel_path": "src/lib.rs",
                    "line": 3,
                    "kind": "mneme-guard",
                    "symbol": "team.warn_call",
                    "blocking": false,
                    "auto_fixable": false,
                    "action": "warn (matched `warn_call()`)"
                }
            ]
        })
        .to_string();

        let violations = parse_node_violations("vein-guard", &stdout, "", "", scrub_secret_markers);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].file.as_deref(), Some("src/lib.rs"));
        assert_eq!(violations[0].line, Some(2));
        assert_eq!(violations[0].rule, "team.no_bad_call");
        assert_eq!(violations[0].message, "Use good_call()");
        assert!(!violations[0].auto_fixable);
        assert_eq!(violations[0].fix_command, None);
    }

    #[test]
    fn parses_latest_vein_files_without_remediation_using_rel_path_and_mneme_severity() {
        let stdout = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "repo": "/repo",
            "status": "fail",
            "blocking_count": 2,
            "files": [
                {
                    "file": "/repo/src/a.rs",
                    "rel_path": "src/a.rs",
                    "findings": [
                        {
                            "kind": "mneme-guard",
                            "symbol": "team.no_bad_call",
                            "line": 2,
                            "message": "bad (matched `bad_call()`)",
                            "mneme_rule_id": "team.no_bad_call",
                            "mneme_severity": "error",
                            "auto_fixable": false
                        },
                        {
                            "kind": "mneme-guard",
                            "symbol": "team.warn_call",
                            "line": 3,
                            "message": "advisory warning",
                            "mneme_rule_id": "team.warn_call",
                            "mneme_severity": "warning"
                        },
                        {
                            "kind": "weaker-drift",
                            "symbol": "is_hex",
                            "line": 12,
                            "message": "strictly weaker",
                            "suggested_repair": {"start_byte": 0, "end_byte": 4},
                            "auto_fixable": true,
                            "fix_command": "vein pre-commit --fix"
                        }
                    ]
                },
                {
                    "file": "/repo/src/b.rs",
                    "findings": [
                        {
                            "kind": "mneme-guard",
                            "symbol": "team.fallback_rule",
                            "line": 5,
                            "message": "uses symbol fallback",
                            "mneme_severity": "error"
                        }
                    ]
                }
            ]
        })
        .to_string();

        let violations = parse_node_violations("vein-guard", &stdout, "", "", scrub_secret_markers);
        assert_eq!(violations.len(), 3);
        assert_eq!(violations[0].file.as_deref(), Some("src/a.rs"));
        assert_eq!(violations[0].rule, "team.no_bad_call");
        assert_eq!(violations[0].message, "bad (matched `bad_call()`)");
        assert_eq!(violations[1].file.as_deref(), Some("src/a.rs"));
        assert_eq!(violations[1].rule, "weaker-drift");
        assert_eq!(violations[1].line, Some(12));
        assert!(violations[1].auto_fixable);
        assert_eq!(violations[2].file.as_deref(), Some("src/b.rs"));
        assert_eq!(violations[2].rule, "team.fallback_rule");
        assert_eq!(violations[2].message, "uses symbol fallback");
    }

    #[test]
    fn latest_vein_advisory_remediation_does_not_reemit_files_findings_as_blocking() {
        let payload = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "repo": "/repo",
            "status": "pass",
            "blocking_count": 0,
            "files": [
                {
                    "file": "/repo/src/lib.rs",
                    "rel_path": "src/lib.rs",
                    "findings": [
                        {
                            "kind": "mneme-guard",
                            "symbol": "team.warn_call",
                            "line": 3,
                            "message": "advisory warning",
                            "mneme_rule_id": "team.warn_call",
                            "mneme_severity": "warning"
                        },
                        {
                            "kind": "duplicate-primitive",
                            "symbol": "helper",
                            "line": 9,
                            "message": "reuse canonical fleet primitive"
                        }
                    ]
                }
            ],
            "remediation": [
                {
                    "rel_path": "src/lib.rs",
                    "line": 3,
                    "kind": "mneme-guard",
                    "symbol": "team.warn_call",
                    "blocking": false,
                    "action": "advisory warning"
                },
                {
                    "rel_path": "src/lib.rs",
                    "line": 9,
                    "kind": "duplicate-primitive",
                    "symbol": "helper",
                    "blocking": false,
                    "action": "delegate to canonical fleet primitive"
                }
            ]
        });

        let mut violations = Vec::new();
        parse_vein_json("vein-guard", payload.as_object().expect("vein payload object"), &mut violations);
        assert!(violations.is_empty(), "advisory findings must not surface as blocking: {violations:?}");
    }

    #[test]
    fn latest_vein_remediation_without_files_uses_symbol_rule_and_action_message() {
        let stdout = serde_json::json!({
            "schema": VEIN_PRE_COMMIT_SCHEMA,
            "status": "fail",
            "blocking_count": 1,
            "remediation": [
                {
                    "rel_path": "src/c.rs",
                    "line": 7,
                    "kind": "mneme-guard",
                    "symbol": "team.no_raw_sh",
                    "blocking": true,
                    "auto_fixable": false,
                    "action": "Use SafeExecutable"
                }
            ]
        })
        .to_string();

        let violations = parse_node_violations("vein-guard", &stdout, "", "", scrub_secret_markers);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].file.as_deref(), Some("src/c.rs"));
        assert_eq!(violations[0].line, Some(7));
        assert_eq!(violations[0].rule, "team.no_raw_sh");
        assert_eq!(violations[0].message, "Use SafeExecutable");
    }

    #[test]
    fn vein_mneme_severity_takes_precedence_over_generic_severity() {
        assert!(is_vein_entry_blocking(&serde_json::json!({"severity": "warning", "mneme_severity": "error"})));
        assert!(!is_vein_entry_blocking(&serde_json::json!({"severity": "error", "mneme_severity": "warning"})));
        assert!(!is_vein_entry_blocking(&serde_json::json!({"blocking": false, "severity": "error"})));
        assert!(!is_vein_entry_blocking(&serde_json::json!({"severity": "warning", "mneme_severity": "  "})));
    }
}
