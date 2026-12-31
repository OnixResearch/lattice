use std::collections::BTreeMap;
use std::path::Component;
use std::path::Path;
use std::time::Instant;

use super::*;

pub(super) fn normalize_repo_rel_path(raw: &str, flag_name: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("invalid {flag_name} '{raw}': path must not be empty"));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(format!("invalid {flag_name} '{raw}': expected repo-relative path"));
    }
    let mut parts = Vec::with_capacity(trimmed.split('/').count());
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| format!("invalid {flag_name} '{raw}': non-UTF-8 path component"))?;
                parts.push(s);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("invalid {flag_name} '{raw}': path must stay inside repository root"));
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("invalid {flag_name} '{raw}': path must not be empty"));
    }
    Ok(parts.join("/"))
}

pub(super) fn run_nickel_check(
    args: &PreCommitNickelCheckArgs,
    fallback_repo: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let git_env = collect_process_git_env();
    let out = execute_nickel_check_captured(args, fallback_repo, parent_json, &git_env)?;
    if !out.stderr.is_empty() {
        eprint!("{}", out.stderr);
    }
    if !out.stdout.is_empty() {
        print!("{}", out.stdout);
    }
    Ok(out.exit_code == 0)
}

pub(super) fn execute_nickel_check_captured(
    args: &PreCommitNickelCheckArgs,
    fallback_repo: Option<&Path>,
    parent_json: bool,
    git_env: &BTreeMap<String, String>,
) -> Result<CapturedBuiltinOutput, String> {
    let started = Instant::now();
    let as_json = args.json || parent_json;
    if args.typecheck.is_empty() && args.eval.is_empty() {
        return Err("nickel-check requires at least one --typecheck <REL_PATH> or --eval <REL_PATH>".to_owned());
    }
    let repo_root = resolve_repo_root_with_env(args.repo.as_deref().or(fallback_repo), git_env)?;

    let mut typecheck_paths = Vec::with_capacity(args.typecheck.len());
    for raw in &args.typecheck {
        typecheck_paths.push(normalize_repo_rel_path(raw, "--typecheck")?);
    }
    let mut eval_paths = Vec::with_capacity(args.eval.len());
    for raw in &args.eval {
        eval_paths.push(normalize_repo_rel_path(raw, "--eval")?);
    }

    let mut patterns: BTreeSet<String> = BTreeSet::new();
    patterns.insert("*.ncl".to_owned());
    for rel in typecheck_paths.iter().chain(eval_paths.iter()) {
        patterns.insert(rel.clone());
    }
    for raw_asset in &args.include_assets {
        let cleaned = raw_asset.trim().trim_start_matches("./");
        if cleaned.is_empty() {
            continue;
        }
        if Path::new(cleaned).is_absolute() || cleaned.split('/').any(|seg| seg == "..") {
            return Err(format!("invalid --include-asset '{raw_asset}': pattern must stay inside repository root"));
        }
        patterns.insert(cleaned.to_owned());
    }
    let pattern_refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
    let snapshot = materialize_patterns_with_git_env(&repo_root, None, git_env, &pattern_refs)?;

    let mut results = Vec::with_capacity(typecheck_paths.len() + eval_paths.len());
    let mut failed = 0usize;
    let mut stderr = String::new();

    for rel in &typecheck_paths {
        let item_started = Instant::now();
        let target = snapshot.path().join(rel);
        let outcome = if !target.is_file() {
            Err(format!("staged file not found in git index: {rel}"))
        } else {
            crate::nickel::typecheck_file(&target, Some(snapshot.path()))
        };
        let (passed, error) = match outcome {
            Ok(()) => (true, None),
            Err(err) => {
                failed += 1;
                push_line(&mut stderr, format!("lattice pre-commit nickel-check [FAIL] {rel} (typecheck): {err}"));
                (false, Some(err))
            }
        };
        results.push(NickelCheckItemJson {
            mode: "typecheck",
            path: rel.clone(),
            passed,
            error,
            elapsed_ms: elapsed_millis(item_started),
        });
    }

    for rel in &eval_paths {
        let item_started = Instant::now();
        let target = snapshot.path().join(rel);
        let outcome = if !target.is_file() {
            Err(format!("staged file not found in git index: {rel}"))
        } else {
            crate::nickel::eval_file_full(&target, Some(snapshot.path()))
        };
        let (passed, error) = match outcome {
            Ok(()) => (true, None),
            Err(err) => {
                failed += 1;
                push_line(&mut stderr, format!("lattice pre-commit nickel-check [FAIL] {rel} (eval): {err}"));
                (false, Some(err))
            }
        };
        results.push(NickelCheckItemJson {
            mode: "eval",
            path: rel.clone(),
            passed,
            error,
            elapsed_ms: elapsed_millis(item_started),
        });
    }

    let elapsed_ms = elapsed_millis(started);
    let checked = results.len();
    let passed = failed == 0;
    let stdout = if as_json {
        let report = PreCommitNickelCheckReport {
            schema: PRE_COMMIT_NICKEL_CHECK_SCHEMA,
            status: if passed { "pass" } else { "fail" },
            checked,
            failed,
            elapsed_ms,
            results,
        };
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize nickel-check JSON: {error}"))?;
        format!("{text}\n")
    } else if passed {
        format!("lattice pre-commit nickel-check: PASS ({checked} file(s) checked in {elapsed_ms}ms)\n")
    } else {
        String::new()
    };

    Ok(CapturedBuiltinOutput {
        stdout,
        stderr,
        exit_code: if passed { 0 } else { 1 },
    })
}

pub(super) fn normalized_workflow_dirs(explicit: &[String]) -> Vec<String> {
    if explicit.is_empty() {
        return vec!["workflows".to_owned()];
    }
    explicit.iter().map(|d| d.trim().trim_matches('/').to_owned()).filter(|d| !d.is_empty()).collect()
}

pub(super) fn is_nickel_file(rel_path: &str) -> bool {
    Path::new(rel_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ncl"))
}

pub(super) fn is_invalid_fixture_path(rel_path: &str) -> bool {
    rel_path.ends_with(".invalid.ncl")
        || rel_path.contains("/invalid/")
        || rel_path.starts_with("invalid/")
        || rel_path.contains("/fixtures/invalid/")
}

pub(super) fn is_helper_module_path(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path).file_name().and_then(|n| n.to_str()).unwrap_or("");
    matches!(
        file_name,
        "shared.ncl" | "common.ncl" | "lib.ncl" | "helpers.ncl" | "prelude.ncl" | "pre-commit-prelude.ncl"
    ) || rel_path.contains("/lib/")
        || rel_path.contains("/contracts/")
}

pub(super) fn matching_workflow_dir<'a>(rel_path: &str, dirs: &'a [String]) -> Option<&'a str> {
    for dir in dirs {
        let prefix = format!("{dir}/");
        if rel_path.starts_with(&prefix) {
            return Some(dir.as_str());
        }
    }
    None
}

pub(super) fn contains_nickel_import_literal(source: &str) -> bool {
    let keyword = "import";
    for (start, _) in source.match_indices(keyword) {
        let preceded_by_word = source[..start].chars().next_back().is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        if preceded_by_word {
            continue;
        }
        let after = &source[start + keyword.len()..];
        if after.trim_start().starts_with('"') {
            return true;
        }
    }
    false
}

pub(super) fn source_needs_filesystem_context(source: &str) -> bool {
    contains_nickel_import_literal(source) || source.contains("agent_prompt_file") || source.contains("operation_pack")
}
