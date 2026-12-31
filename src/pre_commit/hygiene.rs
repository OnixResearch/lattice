use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use regex::Regex;

use super::*;

pub(super) fn is_excluded_path(rel_path: &str, exclude_paths: &[String]) -> bool {
    exclude_paths.iter().any(|raw| {
        let prefix = raw.trim().trim_start_matches("./");
        if prefix.is_empty() {
            return false;
        }
        if prefix.ends_with('/') {
            rel_path.starts_with(prefix)
        } else {
            rel_path == prefix || rel_path.starts_with(&format!("{prefix}/"))
        }
    })
}

pub(super) fn read_staged_blob_bytes_with_env(
    repo_root: &Path,
    rel_path: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<u8>, String> {
    let spec = format!(":{rel_path}");
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["show", &spec]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to read staged blob {rel_path}: {error}"))?;
    if !output.status.success() {
        return Err(format!("git show {spec} failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(output.stdout)
}

pub(super) fn compile_hygiene_regex(label: &str, pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|error| format!("invalid regex for '{label}': {error}"))
}

pub(super) struct HygieneCompiledRules {
    host_path_re: Option<Regex>,
    secret_rules: Vec<(&'static str, Regex)>,
    vault_age_re: Option<Regex>,
    vault_pgp_re: Option<Regex>,
    vault_aspen_assign_re: Option<Regex>,
    vault_aspen_marker_re: Option<Regex>,
    ban_lock_ssh: bool,
    check_vault_policy: bool,
    custom_regexes: Vec<(String, Regex)>,
}

pub(super) fn byte_offset_to_line(text: &str, offset: usize) -> usize {
    let clamped = offset.min(text.len());
    text.as_bytes()[..clamped].iter().filter(|&&b| b == b'\n').count() + 1
}

pub(super) fn is_placeholder_secret_value(raw: &str) -> bool {
    let mut trimmed = raw.trim();
    if let Some(first) = trimmed.chars().next()
        && (first == '"' || first == '\'')
    {
        if let Some(end_idx) = trimmed[1..].find(first) {
            trimmed = &trimmed[1..=end_idx];
        } else {
            trimmed = trimmed.trim_matches(first);
        }
    } else if let Some((before_comment, _)) = trimmed.split_once('#') {
        trimmed = before_comment.trim();
    }
    let cleaned = trimmed.trim_end_matches([',', ';']).trim().trim_matches(['"', '\'']).trim();
    if cleaned.is_empty() {
        return true;
    }
    if cleaned.starts_with('$')
        || (cleaned.starts_with('<') && cleaned.ends_with('>'))
        || (cleaned.starts_with("{{") && cleaned.ends_with("}}"))
        || cleaned.starts_with("env:")
        || cleaned.starts_with("sops:")
        || cleaned.starts_with("vault:")
    {
        return true;
    }
    matches!(
        cleaned.to_ascii_lowercase().as_str(),
        "changeme"
            | "change-me"
            | "change_me"
            | "placeholder"
            | "example"
            | "dummy"
            | "redacted"
            | "replace_me"
            | "replace-me"
            | "your_key_here"
            | "your-key-here"
            | "your_master_key"
            | "your-master-key"
            | "todo"
            | "none"
            | "null"
            | "unset"
    )
}

pub(super) fn is_plaintext_vault_keyfile_path(rel_path: &str) -> bool {
    let lower_name = Path::new(rel_path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if !lower_name.ends_with(".key") {
        return false;
    }
    if lower_name.contains(".sops.") || lower_name.contains(".enc.") || lower_name.contains(".age.") {
        return false;
    }
    lower_name.contains("aspen") || lower_name.contains("vault")
}

pub(super) fn find_toml_key_line(text: &str, key: &str) -> usize {
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(key) {
            let after = rest.trim_start();
            if after.starts_with('=') {
                return idx + 1;
            }
        }
        let quoted = format!("\"{key}\"");
        if let Some(rest) = trimmed.strip_prefix(&quoted) {
            let after = rest.trim_start();
            if after.starts_with('=') {
                return idx + 1;
            }
        }
    }
    1
}

pub(super) fn walk_secretspec_value(
    rel_path: &str,
    text: &str,
    value: &toml::Value,
    violations: &mut Vec<HygieneViolationJson>,
) {
    match value {
        toml::Value::Table(map) => {
            for (k, v) in map {
                if (k == "value" || k == "secret") && !matches!(v, toml::Value::Table(_) | toml::Value::Array(_)) {
                    violations.push(HygieneViolationJson {
                        rule: "vault-policy".to_owned(),
                        path: rel_path.to_owned(),
                        line: find_toml_key_line(text, k),
                        message: format!(
                            "hardcoded literal '{k}' field in secretspec.toml (use provider/key references only)"
                        ),
                    });
                } else {
                    walk_secretspec_value(rel_path, text, v, violations);
                }
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                walk_secretspec_value(rel_path, text, item, violations);
            }
        }
        _ => {}
    }
}

pub(super) fn scan_secretspec_toml(rel_path: &str, text: &str, violations: &mut Vec<HygieneViolationJson>) {
    match toml::from_str::<toml::Value>(text) {
        Ok(parsed) => walk_secretspec_value(rel_path, text, &parsed, violations),
        Err(error) => {
            let line = error.span().map(|span| byte_offset_to_line(text, span.start)).unwrap_or(1);
            violations.push(HygieneViolationJson {
                rule: "vault-policy".to_owned(),
                path: rel_path.to_owned(),
                line,
                message: format!("invalid secretspec.toml syntax: {}", error.message()),
            });
        }
    }
}

fn read_nickel_ident<'a>(text: &'a str, bytes: &[u8], idx: &mut usize) -> &'a str {
    let start = *idx;
    while *idx < bytes.len() && (bytes[*idx].is_ascii_alphanumeric() || matches!(bytes[*idx], b'_' | b'-')) {
        *idx += 1;
    }
    &text[start..*idx]
}

pub(super) fn skip_nickel_ws_and_comments(bytes: &[u8], idx: &mut usize, line: &mut usize) {
    while *idx < bytes.len() {
        match bytes[*idx] {
            b' ' | b'\t' | b'\r' => *idx += 1,
            b'\n' => {
                *line += 1;
                *idx += 1;
            }
            b'#' => {
                while *idx < bytes.len() && bytes[*idx] != b'\n' {
                    *idx += 1;
                }
            }
            _ => break,
        }
    }
}

pub(super) fn try_skip_nickel_multiline_string(bytes: &[u8], idx: &mut usize, line: &mut usize) -> bool {
    if *idx + 2 >= bytes.len() || bytes[*idx] != b'm' || bytes[*idx + 1] != b'%' {
        return false;
    }
    let mut p = *idx + 1;
    let mut pct_count = 0usize;
    while p < bytes.len() && bytes[p] == b'%' {
        pct_count += 1;
        p += 1;
    }
    if p >= bytes.len() || bytes[p] != b'"' {
        return false;
    }
    *idx = p + 1;
    while *idx < bytes.len() {
        if bytes[*idx] == b'\n' {
            *line += 1;
            *idx += 1;
            continue;
        }
        if bytes[*idx] == b'"' && *idx + pct_count < bytes.len() {
            let mut all_pct = true;
            for offset in 1..=pct_count {
                if bytes[*idx + offset] != b'%' {
                    all_pct = false;
                    break;
                }
            }
            if all_pct {
                *idx += 1 + pct_count;
                return true;
            }
        }
        *idx += 1;
    }
    true
}

pub(super) fn skip_nickel_quoted_string(bytes: &[u8], idx: &mut usize, line: &mut usize) -> String {
    debug_assert_eq!(bytes[*idx], b'"');
    *idx += 1;
    let start = *idx;
    while *idx < bytes.len() {
        match bytes[*idx] {
            b'\\' => {
                *idx += 1;
                if *idx < bytes.len() {
                    if bytes[*idx] == b'\n' {
                        *line += 1;
                    }
                    *idx += 1;
                }
            }
            b'"' => {
                let content = String::from_utf8_lossy(&bytes[start..*idx]).into_owned();
                *idx += 1;
                return content;
            }
            b'\n' => {
                *line += 1;
                *idx += 1;
            }
            _ => *idx += 1,
        }
    }
    String::from_utf8_lossy(&bytes[start..*idx]).into_owned()
}

pub(super) fn is_field_assignment_ahead(bytes: &[u8], mut idx: usize, mut line: usize) -> bool {
    skip_nickel_ws_and_comments(bytes, &mut idx, &mut line);
    if idx < bytes.len() && bytes[idx] == b'|' {
        idx += 1;
        let mut depth = 0usize;
        while idx < bytes.len() {
            skip_nickel_ws_and_comments(bytes, &mut idx, &mut line);
            if idx >= bytes.len() {
                return false;
            }
            if try_skip_nickel_multiline_string(bytes, &mut idx, &mut line) {
                continue;
            }
            match bytes[idx] {
                b'"' => {
                    let _ = skip_nickel_quoted_string(bytes, &mut idx, &mut line);
                }
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    idx += 1;
                }
                b')' | b']' | b'}' => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                    idx += 1;
                }
                b',' if depth == 0 => return false,
                b'=' if depth == 0 => {
                    return bytes.get(idx + 1).copied() != Some(b'=') && bytes.get(idx + 1).copied() != Some(b'>');
                }
                _ => idx += 1,
            }
        }
        return false;
    }
    bytes.get(idx).copied() == Some(b'=')
        && bytes.get(idx + 1).copied() != Some(b'=')
        && bytes.get(idx + 1).copied() != Some(b'>')
}

pub(super) fn scan_workflow_secret_env(rel_path: &str, text: &str, violations: &mut Vec<HygieneViolationJson>) {
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    let mut line = 1usize;

    while idx < bytes.len() {
        skip_nickel_ws_and_comments(bytes, &mut idx, &mut line);
        if idx >= bytes.len() {
            break;
        }
        if try_skip_nickel_multiline_string(bytes, &mut idx, &mut line) {
            continue;
        }
        if bytes[idx] == b'"' {
            let _ = skip_nickel_quoted_string(bytes, &mut idx, &mut line);
            continue;
        }
        if bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'_' {
            let ident = read_nickel_ident(text, bytes, &mut idx);
            if ident == "secret_env" {
                let mut probe = idx;
                let mut probe_line = line;
                skip_nickel_ws_and_comments(bytes, &mut probe, &mut probe_line);
                if probe < bytes.len() && bytes[probe] == b'=' && bytes.get(probe + 1).copied() != Some(b'=') {
                    probe += 1;
                    skip_nickel_ws_and_comments(bytes, &mut probe, &mut probe_line);
                    if probe < bytes.len() && bytes[probe] == b'[' {
                        idx = probe + 1;
                        line = probe_line;
                        let mut depth = 1usize;
                        while idx < bytes.len() && depth > 0 {
                            skip_nickel_ws_and_comments(bytes, &mut idx, &mut line);
                            if idx >= bytes.len() {
                                break;
                            }
                            if try_skip_nickel_multiline_string(bytes, &mut idx, &mut line) {
                                continue;
                            }
                            match bytes[idx] {
                                b'[' => {
                                    depth += 1;
                                    idx += 1;
                                }
                                b']' => {
                                    depth -= 1;
                                    idx += 1;
                                }
                                b'"' => {
                                    let key_line = line;
                                    let content = skip_nickel_quoted_string(bytes, &mut idx, &mut line);
                                    if (content == "value" || content == "secret")
                                        && is_field_assignment_ahead(bytes, idx, line)
                                    {
                                        violations.push(HygieneViolationJson {
                                            rule: "vault-policy".to_owned(),
                                            path: rel_path.to_owned(),
                                            line: key_line,
                                            message: format!(
                                                "hardcoded plaintext '{content}' field in workflow secret_env (use {{ name, provider, key, field }} references only)"
                                            ),
                                        });
                                    }
                                }
                                b if b.is_ascii_alphabetic() || b == b'_' => {
                                    let key_line = line;
                                    let field_ident = read_nickel_ident(text, bytes, &mut idx);
                                    if (field_ident == "value" || field_ident == "secret")
                                        && is_field_assignment_ahead(bytes, idx, line)
                                    {
                                        violations.push(HygieneViolationJson {
                                            rule: "vault-policy".to_owned(),
                                            path: rel_path.to_owned(),
                                            line: key_line,
                                            message: format!(
                                                "hardcoded plaintext '{field_ident}' field in workflow secret_env (use {{ name, provider, key, field }} references only)"
                                            ),
                                        });
                                    }
                                }
                                _ => idx += 1,
                            }
                        }
                    }
                }
            }
            continue;
        }
        idx += 1;
    }
}

pub(super) fn scan_hygiene_blob(
    rel_path: &str,
    text: &str,
    rules: &HygieneCompiledRules,
    violations: &mut Vec<HygieneViolationJson>,
) {
    let is_cargo_lock = rel_path == "Cargo.lock" || rel_path.ends_with("/Cargo.lock");
    let is_secretspec = rel_path == "secretspec.toml" || rel_path.ends_with("/secretspec.toml");
    let is_workflow_ncl =
        (rel_path.starts_with("workflows/") || rel_path.contains("/workflows/")) && is_nickel_file(rel_path);
    let mut custom_matched_on_line = vec![false; rules.custom_regexes.len()];

    if rules.check_vault_policy {
        if is_secretspec {
            scan_secretspec_toml(rel_path, text, violations);
        }
        if is_workflow_ncl {
            scan_workflow_secret_env(rel_path, text, violations);
        }
    }

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if rules.ban_lock_ssh && is_cargo_lock && (line.contains("ssh://") || line.contains("git@")) {
            violations.push(HygieneViolationJson {
                rule: "ban-lock-ssh".to_owned(),
                path: rel_path.to_owned(),
                line: line_no,
                message: "forbidden ssh:// or git@ dependency URL in Cargo.lock".to_owned(),
            });
        }
        for (message, re) in &rules.secret_rules {
            if re.is_match(line) {
                violations.push(HygieneViolationJson {
                    rule: "ban-secrets".to_owned(),
                    path: rel_path.to_owned(),
                    line: line_no,
                    message: (*message).to_owned(),
                });
            }
        }
        if rules.check_vault_policy {
            if let Some(re) = &rules.vault_age_re
                && re.is_match(line)
            {
                violations.push(HygieneViolationJson {
                    rule: "vault-policy".to_owned(),
                    path: rel_path.to_owned(),
                    line: line_no,
                    message: "unencrypted SOPS/Age private key material must not be committed".to_owned(),
                });
            }
            if let Some(re) = &rules.vault_pgp_re
                && re.is_match(line)
            {
                violations.push(HygieneViolationJson {
                    rule: "vault-policy".to_owned(),
                    path: rel_path.to_owned(),
                    line: line_no,
                    message: "unencrypted PGP private key block must not be committed".to_owned(),
                });
            }
            if let Some(re) = &rules.vault_aspen_marker_re
                && re.is_match(line)
            {
                violations.push(HygieneViolationJson {
                    rule: "vault-policy".to_owned(),
                    path: rel_path.to_owned(),
                    line: line_no,
                    message: "unencrypted Aspen Vault private key material must not be committed".to_owned(),
                });
            }
            if let Some(re) = &rules.vault_aspen_assign_re
                && let Some(caps) = re.captures(line)
                && let Some(raw_val) = caps.get(1)
                && !is_placeholder_secret_value(raw_val.as_str())
            {
                violations.push(HygieneViolationJson {
                    rule: "vault-policy".to_owned(),
                    path: rel_path.to_owned(),
                    line: line_no,
                    message: "non-placeholder ASPEN_VAULT_MASTER_KEY assignment must not be committed".to_owned(),
                });
            }
        }
        if let Some(re) = &rules.host_path_re
            && re.is_match(line)
        {
            violations.push(HygieneViolationJson {
                rule: "ban-host-paths".to_owned(),
                path: rel_path.to_owned(),
                line: line_no,
                message: "forbidden host user-directory absolute path literal".to_owned(),
            });
        }
        for (rule_idx, (label, re)) in rules.custom_regexes.iter().enumerate() {
            if re.is_match(line) {
                custom_matched_on_line[rule_idx] = true;
                violations.push(HygieneViolationJson {
                    rule: format!("ban-regex:{label}"),
                    path: rel_path.to_owned(),
                    line: line_no,
                    message: format!("matched forbidden pattern '{label}'"),
                });
            }
        }
    }

    for (rule_idx, (label, re)) in rules.custom_regexes.iter().enumerate() {
        if !custom_matched_on_line[rule_idx] && re.is_match(text) {
            violations.push(HygieneViolationJson {
                rule: format!("ban-regex:{label}"),
                path: rel_path.to_owned(),
                line: 1,
                message: format!("matched forbidden multiline pattern '{label}'"),
            });
        }
    }
}

pub(super) fn parse_hunk_range(token: &str) -> Option<(usize, usize)> {
    let (start_str, count_str) = match token.split_once(',') {
        Some((s, c)) => (s, Some(c)),
        None => (token, None),
    };
    let start = start_str.parse::<usize>().ok()?;
    let count = match count_str {
        Some(c) => c.parse::<usize>().ok()?,
        None => 1,
    };
    Some((start, count))
}

/// Parse a unified diff hunk header `@@ -old_start[,old_count] +new_start[,new_count] @@ ...`
/// into `(old_count, new_start, new_count)`.
pub(super) fn parse_hunk_header(header: &str) -> Option<(usize, usize, usize)> {
    let rest = header.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let ranges = &rest[..end];
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let (_, old_count) = parse_hunk_range(old_part)?;
    let (new_start, new_count) = parse_hunk_range(new_part)?;
    Some((old_count, new_start, new_count))
}

pub(super) struct DiffRatchetConfig<'a> {
    repo_root: &'a Path,
    git_env: &'a BTreeMap<String, String>,
    prefix: &'a str,
    check_clippy: bool,
    check_unsafe: bool,
    clippy_re: &'a Regex,
    unsafe_re: &'a Regex,
    exclude_paths: &'a [String],
}

pub(super) fn scan_diff_ratchet(
    cfg: &DiffRatchetConfig<'_>,
    violations: &mut Vec<HygieneViolationJson>,
) -> Result<(), String> {
    let DiffRatchetConfig {
        repo_root,
        git_env,
        prefix,
        check_clippy,
        check_unsafe,
        clippy_re,
        unsafe_re,
        exclude_paths,
    } = *cfg;
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.quotePath=false"]).arg("-C").arg(repo_root).args([
        "diff",
        "--cached",
        "--no-ext-diff",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U0",
        "--",
        prefix,
    ]);
    apply_git_env(&mut cmd, git_env);
    let out = cmd
        .output()
        .map_err(|error| format!("failed to run git diff --cached for ratchet '{prefix}': {error}"))?;
    if !out.status.success() {
        return Err(format!("git diff --cached -- {prefix} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let diff = String::from_utf8_lossy(&out.stdout);
    let mut current_file = String::new();
    let mut current_line = 0usize;
    let mut remaining_old = 0usize;
    let mut remaining_new = 0usize;

    for raw_line in diff.lines() {
        let in_hunk = remaining_old > 0 || remaining_new > 0;
        if in_hunk {
            if raw_line.starts_with('\\') {
                continue;
            }
            if let Some(added) = raw_line.strip_prefix('+') {
                remaining_new = remaining_new.saturating_sub(1);
                let line_no = current_line.max(1);
                current_line = current_line.saturating_add(1);
                if current_file.is_empty() || is_excluded_path(&current_file, exclude_paths) {
                    continue;
                }
                let trimmed = added.trim_start();
                if trimmed.starts_with("//") {
                    continue;
                }
                if check_clippy && clippy_re.is_match(added) {
                    violations.push(HygieneViolationJson {
                        rule: "ratchet-allow-clippy".to_owned(),
                        path: current_file.clone(),
                        line: line_no,
                        message: format!("new clippy allow/expect suppression: {trimmed}"),
                    });
                }
                if check_unsafe && unsafe_re.is_match(added) {
                    violations.push(HygieneViolationJson {
                        rule: "ratchet-unsafe".to_owned(),
                        path: current_file.clone(),
                        line: line_no,
                        message: format!("new unsafe block/item: {trimmed}"),
                    });
                }
                continue;
            }
            if raw_line.starts_with('-') {
                remaining_old = remaining_old.saturating_sub(1);
                continue;
            }
            if raw_line.starts_with(' ') {
                remaining_old = remaining_old.saturating_sub(1);
                remaining_new = remaining_new.saturating_sub(1);
                current_line = current_line.saturating_add(1);
                continue;
            }
            // Defensive fallback if diff stream terminated a hunk early.
            remaining_old = 0;
            remaining_new = 0;
        }

        if raw_line.starts_with("diff --git ") || raw_line == "+++ /dev/null" {
            current_file.clear();
            current_line = 0;
            continue;
        }
        if let Some(path) = raw_line.strip_prefix("+++ b/") {
            current_file = path.to_owned();
            current_line = 0;
            continue;
        }
        if raw_line.starts_with("@@ ")
            && let Some((old_count, new_start, new_count)) = parse_hunk_header(raw_line)
        {
            current_line = new_start;
            remaining_old = old_count;
            remaining_new = new_count;
        }
    }
    Ok(())
}

pub(super) fn run_hygiene(
    args: &PreCommitHygieneArgs,
    fallback_repo: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let git_env = collect_process_git_env();
    let out = execute_hygiene_captured(args, fallback_repo, parent_json, &git_env)?;
    if !out.stderr.is_empty() {
        eprint!("{}", out.stderr);
    }
    if !out.stdout.is_empty() {
        print!("{}", out.stdout);
    }
    Ok(out.exit_code == 0)
}

pub(super) fn execute_hygiene_captured(
    args: &PreCommitHygieneArgs,
    fallback_repo: Option<&Path>,
    parent_json: bool,
    git_env: &BTreeMap<String, String>,
) -> Result<CapturedBuiltinOutput, String> {
    let as_json = args.json || parent_json;
    let repo_root = resolve_repo_root_with_env(args.repo.as_deref().or(fallback_repo), git_env)?;
    let staged_files = list_staged_blob_files_with_env(&repo_root, git_env)?;

    let host_path_re = if args.ban_host_paths {
        Some(compile_hygiene_regex(
            "ban-host-paths",
            concat!("/", "home", "/[A-Za-z0-9._-]+|/", "Users", "/[A-Za-z0-9._-]+"),
        )?)
    } else {
        None
    };
    let mut secret_rules = Vec::new();
    if args.ban_secrets {
        secret_rules.push((
            "forbidden PEM/PGP private-key marker",
            compile_hygiene_regex("ban-secrets:pem", concat!("-----BEGIN [A-Z0-9 ]*", "PRIVATE KEY(?: BLOCK)?-----"))?,
        ));
        secret_rules.push((
            "forbidden AWS access key marker",
            compile_hygiene_regex(
                "ban-secrets:aws",
                concat!("(?:^|[^A-Za-z0-9])", "(?:AK", "IA|AS", "IA)[0-9A-Z]{16}(?:[^A-Za-z0-9]|$)"),
            )?,
        ));
        secret_rules.push((
            "forbidden Slack token marker",
            compile_hygiene_regex(
                "ban-secrets:slack",
                concat!("(?:^|[^A-Za-z0-9])", "xox", "[baprs]-[A-Za-z0-9-]{10,}"),
            )?,
        ));
        secret_rules.push((
            "forbidden Age private key marker",
            compile_hygiene_regex("ban-secrets:age", concat!("AGE-SECRET-", "KEY-1[0-9A-Z]{40,}"))?,
        ));
    }

    let (vault_age_re, vault_pgp_re, vault_aspen_assign_re, vault_aspen_marker_re) = if args.check_vault_policy {
        (
            Some(compile_hygiene_regex("vault-policy:age", concat!("AGE-SECRET-", "KEY-1[0-9A-Z]{40,}"))?),
            Some(compile_hygiene_regex("vault-policy:pgp", concat!("-----BEGIN PGP ", "PRIVATE KEY BLOCK-----"))?),
            Some(compile_hygiene_regex(
                "vault-policy:aspen-assign",
                concat!("(?i)\\bASPEN_VAULT_", "MASTER_KEY\\b\\s*[:=]\\s*([^\\r\\n]+)"),
            )?),
            Some(compile_hygiene_regex(
                "vault-policy:aspen-marker",
                concat!("(?:-----BEGIN ASPEN ", "VAULT KEY-----|ASPEN-VAULT-", "KEY-1[0-9A-Z]{20,})"),
            )?),
        )
    } else {
        (None, None, None, None)
    };

    let mut custom_regexes = Vec::with_capacity(args.ban_regex.len());
    for raw in &args.ban_regex {
        let (label, pattern) = parse_key_value_arg(raw, "--ban-regex")?;
        if pattern.is_empty() {
            return Err(format!("invalid --ban-regex '{raw}': regex pattern must not be empty"));
        }
        custom_regexes.push((label.to_owned(), compile_hygiene_regex(label, pattern)?));
    }

    let compiled_rules = HygieneCompiledRules {
        host_path_re,
        secret_rules,
        vault_age_re,
        vault_pgp_re,
        vault_aspen_assign_re,
        vault_aspen_marker_re,
        ban_lock_ssh: args.ban_lock_ssh,
        check_vault_policy: args.check_vault_policy,
        custom_regexes,
    };

    let mut violations = Vec::new();
    let needs_blob_scan = args.ban_host_paths
        || args.ban_lock_ssh
        || args.ban_secrets
        || args.check_vault_policy
        || !compiled_rules.custom_regexes.is_empty();

    if needs_blob_scan {
        for rel in &staged_files {
            if is_excluded_path(rel, &args.exclude_paths) {
                continue;
            }
            if compiled_rules.check_vault_policy && is_plaintext_vault_keyfile_path(rel) {
                violations.push(HygieneViolationJson {
                    rule: "vault-policy".to_owned(),
                    path: rel.clone(),
                    line: 1,
                    message: "unencrypted Aspen Vault keyfile must not be committed".to_owned(),
                });
            }
            let bytes = read_staged_blob_bytes_with_env(&repo_root, rel, git_env)?;
            if bytes.contains(&0) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            scan_hygiene_blob(rel, text, &compiled_rules, &mut violations);
        }
    }

    let mut ratchet_prefixes: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    for prefix in &args.ratchet_allow_clippy {
        let cleaned = prefix.trim().trim_start_matches("./").to_owned();
        if !cleaned.is_empty() {
            ratchet_prefixes.entry(cleaned).or_insert((false, false)).0 = true;
        }
    }
    for prefix in &args.ratchet_unsafe {
        let cleaned = prefix.trim().trim_start_matches("./").to_owned();
        if !cleaned.is_empty() {
            ratchet_prefixes.entry(cleaned).or_insert((false, false)).1 = true;
        }
    }

    if !ratchet_prefixes.is_empty() {
        let clippy_re = compile_hygiene_regex(
            "ratchet-allow-clippy",
            r"#!?\[(?:cfg_attr\((?:[^()]|\([^()]*\))*,\s*)?(?:allow|expect)\s*\([^\]]*(?:clippy::|warnings\b)",
        )?;
        let unsafe_re =
            compile_hygiene_regex("ratchet-unsafe", r"\bunsafe\s*(?:\{|fn\b|async\s+fn\b|extern\b|impl\b|trait\b)")?;
        for (prefix, (check_clippy, check_unsafe)) in &ratchet_prefixes {
            scan_diff_ratchet(
                &DiffRatchetConfig {
                    repo_root: &repo_root,
                    git_env,
                    prefix,
                    check_clippy: *check_clippy,
                    check_unsafe: *check_unsafe,
                    clippy_re: &clippy_re,
                    unsafe_re: &unsafe_re,
                    exclude_paths: &args.exclude_paths,
                },
                &mut violations,
            )?;
        }
    }

    let passed = violations.is_empty();
    let mut stderr = String::new();
    for violation in &violations {
        push_line(
            &mut stderr,
            format!(
                "lattice pre-commit hygiene [FAIL] {}:{} [{}]: {}",
                violation.path, violation.line, violation.rule, violation.message
            ),
        );
    }

    let stdout = if as_json {
        let report = PreCommitHygieneReport {
            schema: PRE_COMMIT_HYGIENE_SCHEMA,
            status: if passed { "pass" } else { "fail" },
            staged_count: staged_files.len(),
            violations,
        };
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize hygiene JSON: {error}"))?;
        format!("{text}\n")
    } else if passed {
        format!("lattice pre-commit hygiene: PASS ({} staged file(s))\n", staged_files.len())
    } else {
        String::new()
    };

    Ok(CapturedBuiltinOutput {
        stdout,
        stderr,
        exit_code: if passed { 0 } else { 1 },
    })
}
