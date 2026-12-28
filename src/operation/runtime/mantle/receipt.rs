//! Pure receipt parsers for `mantle verify` and `mantle store verify`.

const STORE_VERIFY_OK_PREFIX: &str = "OK ";
const STORE_VERIFY_CHECKED_SEP: &str = " checked, ";
const STORE_VERIFY_MISMATCH_SUFFIX: &str = " mismatches";
const BINARY_CHECK_COUNT: u64 = 1;
const SINGLE_STORE_ENTRY_COUNT: u64 = 1;
const MIN_FAILURE_MISMATCHES: u64 = 1;
const ZERO_COUNT: u64 = 0;

pub(super) struct VerifyOutcome {
    pub is_verified: bool,
    pub value: serde_json::Value,
}

pub(super) fn normalize_verify(
    output: &crate::agent_node::ProcessOutput,
    verify_target: &super::args::VerifyTarget,
) -> Result<VerifyOutcome, super::types::MantleError> {
    let (target_kind, is_verified, checked, mismatches, receipt_blake3) = match verify_target {
        super::args::VerifyTarget::Binary(_) => {
            let (is_verified, checked, mismatches, receipt_blake3) = parse_binary_verify(&output.stdout)?;
            (super::types::VerifyTargetKind::Binary, is_verified, checked, mismatches, receipt_blake3)
        }
        super::args::VerifyTarget::Store(expected_entry) => {
            let (is_verified, checked, mismatches, receipt_blake3) = parse_store_verify(output, expected_entry)?;
            (super::types::VerifyTargetKind::Store, is_verified, checked, mismatches, receipt_blake3)
        }
    };
    debug_assert!(crate::operation::identity::validate(&receipt_blake3));
    debug_assert!(!is_verified || (checked == SINGLE_STORE_ENTRY_COUNT && mismatches == ZERO_COUNT));
    let value = serde_json::json!({
        "checked": checked,
        "method": "verify",
        "mismatches": mismatches,
        "receipt_blake3": receipt_blake3,
        "target_kind": target_kind.as_str(),
        "verified": is_verified,
    });
    Ok(VerifyOutcome { is_verified, value })
}

fn parse_binary_verify(stdout: &[u8]) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    let raw = super::observe::parse_safe_json(stdout)?;
    let receipt_blake3 = super::observe::receipt_digest(&raw)?;
    let (is_verified, failure_count) =
        if let Some(verification) = raw.get("verification").and_then(serde_json::Value::as_object) {
            let verified = verification
                .get("verified")
                .and_then(serde_json::Value::as_bool)
                .ok_or(super::types::MantleError::InvalidOutputShape)?;
            let failures = match verification.get("failure_reasons") {
                Some(value) => {
                    let items = value.as_array().ok_or(super::types::MantleError::InvalidOutputShape)?;
                    u64::try_from(items.len()).map_err(|_| super::types::MantleError::InvalidOutputShape)?
                }
                None => ZERO_COUNT,
            };
            (verified, failures)
        } else if raw.get("header").is_some() {
            // Non-ELF64 (Mach-O, PE64, Wasm, scripts) JSON shape from `mantle verify --json`.
            let verified = raw
                .get("verified")
                .and_then(serde_json::Value::as_bool)
                .ok_or(super::types::MantleError::InvalidOutputShape)?;
            (verified, if verified { ZERO_COUNT } else { MIN_FAILURE_MISMATCHES })
        } else {
            return Err(super::types::MantleError::InvalidOutputShape);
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
    expected_entry: &super::verify_values::StoreEntryName,
) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    if output.stderr.is_empty()
        && !output.stdout.is_empty()
        && let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && raw.is_object()
    {
        return parse_store_verify_json(&raw, expected_entry);
    }
    parse_store_verify_streams(&output.stdout, &output.stderr, expected_entry)
}

fn parse_store_verify_json(
    raw: &serde_json::Value,
    expected_entry: &super::verify_values::StoreEntryName,
) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    if super::super::output_contains_prohibited_field(raw) {
        return Err(super::types::MantleError::ProhibitedOutputField);
    }
    let object = raw.as_object().ok_or(super::types::MantleError::InvalidOutputShape)?;
    let raw_verified = object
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
    if raw_verified && (checked == ZERO_COUNT || mismatches != ZERO_COUNT) {
        return Err(super::types::MantleError::InvalidOutputShape);
    }
    let entry_matched = object
        .get("path")
        .or_else(|| object.get("store_path"))
        .or_else(|| object.get("entry"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|token| entry_token_matches(token, expected_entry));
    let is_verified = raw_verified && checked == SINGLE_STORE_ENTRY_COUNT && mismatches == ZERO_COUNT && entry_matched;
    let canonical = serde_json::json!({
        "checked": checked,
        "mismatches": mismatches,
        "verified": is_verified,
    });
    Ok((is_verified, checked, mismatches, super::observe::receipt_digest(&canonical)?))
}

/// Parse real `mantle store verify` streams (`OK <entry> ...` on stdout and
/// `<N> checked, <M> mismatches` on stderr) without premature line-count truncation,
/// enforcing exact single-entry match against `expected_entry`.
fn parse_store_verify_streams(
    stdout: &[u8],
    stderr: &[u8],
    expected_entry: &super::verify_values::StoreEntryName,
) -> Result<(bool, u64, u64, String), super::types::MantleError> {
    let stdout_text = std::str::from_utf8(stdout).map_err(|_| super::types::MantleError::MalformedJsonOutput)?;
    let stderr_text = std::str::from_utf8(stderr).map_err(|_| super::types::MantleError::MalformedJsonOutput)?;

    let (checked, mismatches, summary_in_stdout) = match find_trailing_summary_line(stderr_text) {
        Some((checked, mismatches)) => (checked, mismatches, false),
        None => {
            let (checked, mismatches) =
                find_trailing_summary_line(stdout_text).ok_or(super::types::MantleError::MalformedJsonOutput)?;
            (checked, mismatches, true)
        }
    };

    let (ok_lines, matched_entries, has_non_ok_line) =
        count_stdout_verify_entries(stdout_text, expected_entry, summary_in_stdout);
    let is_verified = checked == SINGLE_STORE_ENTRY_COUNT
        && ok_lines == SINGLE_STORE_ENTRY_COUNT
        && matched_entries == SINGLE_STORE_ENTRY_COUNT
        && mismatches == ZERO_COUNT
        && !has_non_ok_line;
    debug_assert!(!is_verified || (checked == SINGLE_STORE_ENTRY_COUNT && mismatches == ZERO_COUNT));
    let canonical = serde_json::json!({
        "checked": checked,
        "mismatches": mismatches,
        "verified": is_verified,
    });
    Ok((is_verified, checked, mismatches, super::observe::receipt_digest(&canonical)?))
}

fn find_trailing_summary_line(text: &str) -> Option<(u64, u64)> {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(counts) = parse_summary_line(trimmed) {
            return Some(counts);
        }
    }
    None
}

fn parse_summary_line(line: &str) -> Option<(u64, u64)> {
    let (checked_str, rest) = line.split_once(STORE_VERIFY_CHECKED_SEP)?;
    let mismatches_str = rest.strip_suffix(STORE_VERIFY_MISMATCH_SUFFIX)?;
    let checked = checked_str.parse::<u64>().ok()?;
    let mismatches = mismatches_str.parse::<u64>().ok()?;
    Some((checked, mismatches))
}

fn count_stdout_verify_entries(
    stdout_text: &str,
    expected_entry: &super::verify_values::StoreEntryName,
    skip_last_summary: bool,
) -> (u64, u64, bool) {
    let mut ok_lines = ZERO_COUNT;
    let mut matched_entries = ZERO_COUNT;
    let mut has_non_ok_line = false;
    let mut skipped_summary = false;
    for line in stdout_text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if skip_last_summary && !skipped_summary && parse_summary_line(trimmed).is_some() {
            skipped_summary = true;
            continue;
        }
        if trimmed.starts_with(STORE_VERIFY_OK_PREFIX) {
            ok_lines = ok_lines.saturating_add(1);
            if ok_line_matches_entry(trimmed, expected_entry) {
                matched_entries = matched_entries.saturating_add(1);
            }
        } else {
            has_non_ok_line = true;
        }
    }
    debug_assert!(matched_entries <= ok_lines);
    (ok_lines, matched_entries, has_non_ok_line)
}

fn ok_line_matches_entry(trimmed_line: &str, expected_entry: &super::verify_values::StoreEntryName) -> bool {
    let Some(rest) = trimmed_line.strip_prefix(STORE_VERIFY_OK_PREFIX) else {
        return false;
    };
    if rest.starts_with(char::is_whitespace) {
        return false;
    }
    let Some(entry_token) = rest.split_whitespace().next() else {
        return false;
    };
    entry_token_matches(entry_token, expected_entry)
}

fn entry_token_matches(entry_token: &str, expected_entry: &super::verify_values::StoreEntryName) -> bool {
    let expected = expected_entry.as_str();
    debug_assert!(!expected.is_empty());
    debug_assert!(!expected.contains('/'));
    if entry_token == expected {
        return true;
    }
    entry_token
        .rsplit_once('/')
        .is_some_and(|(prefix, basename)| prefix.starts_with('/') && basename == expected)
}
