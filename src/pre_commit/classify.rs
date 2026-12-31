use std::collections::BTreeMap;
use std::path::Path;

use super::*;
use crate::pre_commit_semantic::PreCommitClaimFenceArgs;
use crate::pre_commit_semantic::PreCommitSchemaDiffArgs;

pub(super) fn parse_key_value_arg<'a>(raw: &'a str, flag_name: &str) -> Result<(&'a str, &'a str), String> {
    let Some((key, value)) = raw.split_once('=') else {
        return Err(format!("invalid {flag_name} '{raw}': expected NAME=VALUE"));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(format!("invalid {flag_name} '{raw}': name must not be empty"));
    }
    Ok((key, value))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassifyGlobToken {
    Literal(u8),
    SegmentStar,
    ZeroOrMoreDirs,
    AnyChars,
}

fn push_dedup_glob_token(tokens: &mut Vec<ClassifyGlobToken>, token: ClassifyGlobToken) {
    if tokens.last() != Some(&token) {
        tokens.push(token);
    }
}

fn tokenize_classify_glob(pattern: &str) -> Vec<ClassifyGlobToken> {
    let mut tokens = Vec::with_capacity(pattern.len().saturating_add(1));
    let mut star_run: usize = 0;
    let mut prev_was_boundary = true;

    for &byte in pattern.as_bytes() {
        if byte == b'*' {
            star_run = star_run.saturating_add(1).min(2);
            continue;
        }
        if star_run == 1 {
            push_dedup_glob_token(&mut tokens, ClassifyGlobToken::SegmentStar);
            tokens.push(ClassifyGlobToken::Literal(byte));
            prev_was_boundary = byte == b'/';
            star_run = 0;
            continue;
        }
        if star_run >= 2 {
            if prev_was_boundary && byte == b'/' {
                push_dedup_glob_token(&mut tokens, ClassifyGlobToken::ZeroOrMoreDirs);
                prev_was_boundary = true;
            } else {
                push_dedup_glob_token(&mut tokens, ClassifyGlobToken::AnyChars);
                tokens.push(ClassifyGlobToken::Literal(byte));
                prev_was_boundary = byte == b'/';
            }
            star_run = 0;
            continue;
        }
        tokens.push(ClassifyGlobToken::Literal(byte));
        prev_was_boundary = byte == b'/';
    }

    if star_run == 1 {
        push_dedup_glob_token(&mut tokens, ClassifyGlobToken::SegmentStar);
    } else if star_run >= 2 {
        push_dedup_glob_token(&mut tokens, ClassifyGlobToken::AnyChars);
    }
    if pattern.ends_with('/') {
        push_dedup_glob_token(&mut tokens, ClassifyGlobToken::AnyChars);
    }

    tokens
}

fn advance_classify_glob_state(token: ClassifyGlobToken, path_bytes: &[u8], dp: &[bool], next: &mut [bool]) {
    next.fill(false);
    match token {
        ClassifyGlobToken::Literal(expected) => {
            for ((&was_reachable, &byte), next_slot) in dp.iter().zip(path_bytes.iter()).zip(next.iter_mut().skip(1)) {
                if was_reachable && byte == expected {
                    *next_slot = true;
                }
            }
        }
        ClassifyGlobToken::SegmentStar => {
            let mut active = false;
            for (j, (&was_reachable, next_slot)) in dp.iter().zip(next.iter_mut()).enumerate() {
                if was_reachable {
                    active = true;
                }
                if active {
                    *next_slot = true;
                }
                if path_bytes.get(j) == Some(&b'/') {
                    active = false;
                }
            }
        }
        ClassifyGlobToken::ZeroOrMoreDirs => {
            let mut seen = false;
            let mut prev_was_slash = false;
            for (j, (&was_reachable, next_slot)) in dp.iter().zip(next.iter_mut()).enumerate() {
                if was_reachable {
                    *next_slot = true;
                    seen = true;
                } else if seen && prev_was_slash {
                    *next_slot = true;
                }
                prev_was_slash = path_bytes.get(j) == Some(&b'/');
            }
        }
        ClassifyGlobToken::AnyChars => {
            let mut seen = false;
            for (&was_reachable, next_slot) in dp.iter().zip(next.iter_mut()) {
                if was_reachable {
                    seen = true;
                }
                if seen {
                    *next_slot = true;
                }
            }
        }
    }
}

pub(super) fn path_matches_classify_glob(path: &str, pattern: &str) -> bool {
    let path_bytes = path.as_bytes();
    let state_len = path_bytes.len().saturating_add(1);
    let tokens = tokenize_classify_glob(pattern);

    let mut dp = vec![false; state_len];
    let mut next = vec![false; state_len];
    if let Some(first) = dp.first_mut() {
        *first = true;
    }

    for token in tokens {
        advance_classify_glob_state(token, path_bytes, &dp, &mut next);
        std::mem::swap(&mut dp, &mut next);
        if !dp.iter().any(|&reachable| reachable) {
            return false;
        }
    }

    matches!(dp.last(), Some(true))
}

pub(super) fn path_matches_classify_clause(path: &str, clause: &str) -> bool {
    let path = path.trim_start_matches("./");
    let clause = clause.trim().trim_start_matches("./");
    if path.is_empty() || clause.is_empty() {
        return false;
    }
    if let Some((raw_prefix, raw_suffix)) = clause.split_once(':') {
        let prefix = raw_prefix.trim().trim_start_matches("./");
        let suffix = raw_suffix.trim().strip_prefix('*').unwrap_or(raw_suffix.trim());
        let prefix_ok = if prefix.is_empty() {
            true
        } else if prefix.ends_with('/') {
            path.starts_with(prefix)
        } else {
            path == prefix
                || path.starts_with(&format!("{prefix}/"))
                || (!suffix.is_empty() && suffix.starts_with('.') && path == format!("{prefix}{suffix}"))
        };
        let suffix_ok = suffix.is_empty() || path.ends_with(suffix);
        return prefix_ok && suffix_ok;
    }
    if let Some(suffix) = clause.strip_prefix('*')
        && !suffix.contains('*')
        && !suffix.contains('/')
    {
        return path.ends_with(suffix);
    }
    if clause.contains('*') {
        return path_matches_classify_glob(path, clause);
    }
    if clause.ends_with('/') {
        return path.starts_with(clause);
    }
    path == clause || path.starts_with(&format!("{clause}/"))
}

pub(super) fn path_matches_classify_spec(path: &str, spec: &str) -> bool {
    spec.split(',').any(|clause| path_matches_classify_clause(path, clause))
}

pub(super) struct CapturedBuiltinOutput {
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) exit_code: i32,
}

#[derive(clap::Parser, Debug)]
#[command(name = "pre-commit", no_binary_name = false)]
pub(super) struct BuiltinPreCommitCli {
    #[command(subcommand)]
    subcommand: BuiltinPreCommitSubcommand,
}

#[derive(Subcommand, Debug)]
enum BuiltinPreCommitSubcommand {
    Classify(PreCommitClassifyArgs),
    Hygiene(PreCommitHygieneArgs),
    NickelCheck(PreCommitNickelCheckArgs),
    SchemaDiff(PreCommitSchemaDiffArgs),
    ClaimFence(PreCommitClaimFenceArgs),
}

pub(super) fn execute_schema_diff_captured(
    args: &PreCommitSchemaDiffArgs,
    fallback_repo: Option<&Path>,
    git_env: &BTreeMap<String, String>,
) -> Result<CapturedBuiltinOutput, String> {
    let mut effective = args.clone();
    if effective.repo.is_none() {
        effective.repo = fallback_repo.map(Path::to_path_buf);
    }
    let report = evaluate_schema_diff_with_env(&effective, git_env).map_err(|err| err.to_string())?;
    let failed = report.breaking_count > 0 && !effective.allow_breaking;
    let mut stdout = String::new();
    let mut stderr = String::new();
    if effective.json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize schema-diff JSON: {error}"))?;
        stdout.push_str(&text);
        stdout.push('\n');
    } else if failed {
        for change in report.changes.iter().filter(|c| c.breaking) {
            push_line(
                &mut stderr,
                format!(
                    "lattice pre-commit schema-diff [FAIL] {} {} [{}]: {}",
                    change.file, change.pointer, change.kind, change.detail
                ),
            );
        }
    } else {
        push_line(
            &mut stdout,
            format!(
                "lattice pre-commit schema-diff: {} ({} file(s), {} breaking, {} non-breaking)",
                report.status.to_uppercase(),
                report.checked_files.len(),
                report.breaking_count,
                report.non_breaking_count
            ),
        );
    }
    Ok(CapturedBuiltinOutput {
        stdout,
        stderr,
        exit_code: if failed { 1 } else { 0 },
    })
}

pub(super) fn execute_claim_fence_captured(
    args: &PreCommitClaimFenceArgs,
    fallback_repo: Option<&Path>,
    env: &HashMap<String, String>,
    git_env: &BTreeMap<String, String>,
) -> Result<CapturedBuiltinOutput, String> {
    let mut effective = args.clone();
    if effective.repo.is_none() {
        effective.repo = fallback_repo.map(Path::to_path_buf);
    }
    let mut claim_env = BTreeMap::new();
    for key in ["KILN_SESSION_ID", "KILN_CLAIM_SCOPES"] {
        if let Some(val) = env.get(key).filter(|s| !s.trim().is_empty()) {
            claim_env.insert(key.to_owned(), val.clone());
        }
    }
    let report = evaluate_claim_fence_with_env(&effective, &claim_env, git_env).map_err(|err| err.to_string())?;
    let mut stdout = String::new();
    let mut stderr = String::new();
    if effective.json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize claim-fence JSON: {error}"))?;
        stdout.push_str(&text);
        stdout.push('\n');
    } else if !report.active {
        if let Some(note) = &report.note {
            push_line(&mut stdout, format!("lattice pre-commit claim-fence: INACTIVE ({note})"));
        } else {
            stdout.push_str("lattice pre-commit claim-fence: INACTIVE (no scopes or KILN_SESSION_ID set)\n");
        }
    } else if report.passed {
        push_line(
            &mut stdout,
            format!(
                "lattice pre-commit claim-fence: PASS ({} staged file(s) inside {} scope(s))",
                report.staged_count,
                report.scopes.len()
            ),
        );
    } else {
        for path in &report.outside_fence {
            push_line(
                &mut stderr,
                format!("lattice pre-commit claim-fence [FAIL]: staged file outside claimed fence: {path}"),
            );
        }
    }
    Ok(CapturedBuiltinOutput {
        stdout,
        stderr,
        exit_code: if report.passed { 0 } else { 1 },
    })
}

pub(super) fn execute_builtin_pre_commit_in_process(
    command: &str,
    cwd: Option<&str>,
    env: &HashMap<String, String>,
) -> Option<crate::agent_node::ProcessOutput> {
    let argv = parse_builtin_pre_commit_command(command)?;
    let parsed = BuiltinPreCommitCli::try_parse_from(&argv[1..]).ok()?;
    let mut git_env = BTreeMap::new();
    for key in GIT_ENV_KEYS {
        if let Some(val) = env.get(key).filter(|v| !v.is_empty()) {
            git_env.insert(key.to_owned(), val.clone());
        }
    }
    let fallback_repo = cwd
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .or_else(|| env.get(PRE_COMMIT_REPO_ENV).map(|s| Path::new(s.as_str())));
    let real_repo_fallback = env
        .get(PRE_COMMIT_REAL_REPO_ROOT_ENV)
        .filter(|s| !s.is_empty())
        .map(|s| Path::new(s.as_str()))
        .or(fallback_repo);

    let result = match parsed.subcommand {
        BuiltinPreCommitSubcommand::Classify(sub) => execute_classify_captured(&sub, fallback_repo, &git_env),
        BuiltinPreCommitSubcommand::Hygiene(sub) => execute_hygiene_captured(&sub, fallback_repo, false, &git_env),
        BuiltinPreCommitSubcommand::NickelCheck(sub) => {
            execute_nickel_check_captured(&sub, fallback_repo, false, &git_env)
        }
        BuiltinPreCommitSubcommand::SchemaDiff(sub) => execute_schema_diff_captured(&sub, real_repo_fallback, &git_env),
        BuiltinPreCommitSubcommand::ClaimFence(sub) => {
            execute_claim_fence_captured(&sub, real_repo_fallback, env, &git_env)
        }
    };

    Some(match result {
        Ok(out) => crate::agent_node::ProcessOutput {
            status_code: Some(out.exit_code),
            stdout: out.stdout.into_bytes(),
            stderr: out.stderr.into_bytes(),
        },
        Err(error) => crate::agent_node::ProcessOutput {
            status_code: Some(1),
            stdout: Vec::new(),
            stderr: format!("lattice pre-commit: {error}\n").into_bytes(),
        },
    })
}

pub(super) fn run_classify(args: &PreCommitClassifyArgs, fallback_repo: Option<&Path>) -> Result<bool, String> {
    let git_env = collect_process_git_env();
    let out = execute_classify_captured(args, fallback_repo, &git_env)?;
    if !out.stderr.is_empty() {
        eprint!("{}", out.stderr);
    }
    if !out.stdout.is_empty() {
        print!("{}", out.stdout);
    }
    Ok(out.exit_code == 0)
}

pub(super) fn execute_classify_captured(
    args: &PreCommitClassifyArgs,
    fallback_repo: Option<&Path>,
    git_env: &BTreeMap<String, String>,
) -> Result<CapturedBuiltinOutput, String> {
    let repo_root = resolve_repo_root_with_env(args.repo.as_deref().or(fallback_repo), git_env)?;
    let staged_files = list_staged_classify_files_with_env(&repo_root, git_env)?;

    let mut output = serde_json::Map::new();
    output.insert("staged_count".to_owned(), serde_json::Value::Number(serde_json::Number::from(staged_files.len())));

    for raw_rule in &args.rules {
        let (name, spec) = parse_key_value_arg(raw_rule, "--rule")?;
        if spec.trim().is_empty() {
            return Err(format!("invalid --rule '{raw_rule}': spec must not be empty"));
        }
        let key = match name.strip_prefix("has_") {
            Some(stripped) if !stripped.is_empty() => format!("has_{stripped}"),
            _ => format!("has_{name}"),
        };
        let matched = staged_files.iter().any(|path| path_matches_classify_spec(path, spec));
        output.insert(key, serde_json::Value::Bool(matched));
    }

    let mut subtrees = serde_json::Map::new();
    for raw_subtree in &args.subtrees {
        let (name, dir_spec) = parse_key_value_arg(raw_subtree, "--subtree")?;
        let scope_paths = split_scope_paths(dir_spec);
        if scope_paths.is_empty() {
            return Err(format!("invalid --subtree '{raw_subtree}': directory must not be empty"));
        }
        let digest = compute_subtree_digest_with_env(&repo_root, &scope_paths, git_env)?;
        subtrees.insert(name.to_owned(), serde_json::Value::String(digest));
    }
    output.insert("subtrees".to_owned(), serde_json::Value::Object(subtrees));

    let text = serde_json::to_string(&serde_json::Value::Object(output))
        .map_err(|error| format!("failed to serialize classify JSON: {error}"))?;
    Ok(CapturedBuiltinOutput {
        stdout: format!("{text}\n"),
        stderr: String::new(),
        exit_code: 0,
    })
}
