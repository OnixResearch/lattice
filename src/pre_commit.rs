//! Fast staged-blob pre-commit gate (`lattice pre-commit`) for Nickel workflows.
//!
//! Inspects ONLY the exact staged git index (`git diff --cached` + `git show :<path>`, or an
//! ephemeral `git checkout-index` snapshot for workflows using relative `import`s) so unstaged
//! working-tree edits never leak into commit validation.
//!
//! Also provides `lattice pre-commit --install` to install an idempotent, portable, zero-`/home/`
//! hook block honoring `core.hooksPath` (or `.git/hooks/pre-commit`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;
use std::time::Instant;

use clap::Args;
use serde::Serialize;

use crate::orchestration::workflow_revision;
use crate::shift_left::LintOptions;
use crate::shift_left::lint_workflow_with_options;
use crate::shift_left::load_workflow_from_nickel_file;
use crate::shift_left::load_workflow_from_nickel_source;
use crate::workflow_validation::DiagnosticSeverity;
use crate::workflow_validation::validate_workflow;

/// Wire schema identifier for `lattice pre-commit --json`.
pub const PRE_COMMIT_SCHEMA: &str = "lattice.pre-commit.v1";

const HOOK_BEGIN_MARKER: &str = "# BEGIN LATTICE-PRE-COMMIT-HOOK";
const HOOK_END_MARKER: &str = "# END LATTICE-PRE-COMMIT-HOOK";

/// CLI arguments for `lattice pre-commit`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitCommandArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Repository-relative workflow directory prefix to validate (repeatable; defaults to `workflows`).
    #[arg(long = "workflow-dir", value_name = "DIR")]
    pub workflow_dirs: Vec<String>,

    /// Do not promote shell-injection and strict lint warnings to fatal errors (strict is enabled by default).
    #[arg(long)]
    pub no_strict: bool,

    /// Install an idempotent, portable `lattice pre-commit` hook block into the repository's active
    /// git hooks directory (`core.hooksPath` if configured, otherwise `.git/hooks/pre-commit`).
    #[arg(long)]
    pub install: bool,

    /// Emit machine-readable JSON (`lattice.pre-commit.v1`).
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Serialize)]
struct PreCommitDiagnosticJson {
    severity: String,
    code: String,
    message: String,
}

#[derive(Debug, Serialize)]
struct PreCommitFileReport {
    rel_path: String,
    workflow_name: Option<String>,
    workflow_revision: Option<String>,
    passed: bool,
    fatal_count: usize,
    warning_count: usize,
    error: Option<String>,
    diagnostics: Vec<PreCommitDiagnosticJson>,
}

#[derive(Debug, Serialize)]
struct PreCommitReport {
    schema: &'static str,
    mode: &'static str,
    repo: String,
    status: &'static str,
    strict: bool,
    files_checked: usize,
    failed_count: usize,
    elapsed_ms: u64,
    files: Vec<PreCommitFileReport>,
}

#[derive(Debug, Serialize)]
struct PreCommitInstallReport {
    schema: &'static str,
    mode: &'static str,
    hook_path: String,
    installed: bool,
}

/// Execute `lattice pre-commit`.
#[must_use]
pub fn run_pre_commit(args: &PreCommitCommandArgs) -> ExitCode {
    match run_pre_commit_inner(args) {
        Ok(passed) => {
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("lattice pre-commit: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_pre_commit_inner(args: &PreCommitCommandArgs) -> Result<bool, String> {
    let started = Instant::now();
    let repo_root = resolve_repo_root(args.repo.as_deref())?;

    if args.install {
        install_hook(&repo_root, args)?;
        return Ok(true);
    }

    let workflow_dirs = normalized_workflow_dirs(&args.workflow_dirs);
    let strict = !args.no_strict;
    let staged_files = list_staged_files(&repo_root)?;

    let mut target_workflows: BTreeSet<String> = BTreeSet::new();
    let mut staged_helpers: BTreeSet<String> = BTreeSet::new();
    let mut fanout_dirs: BTreeSet<String> = BTreeSet::new();

    for rel in &staged_files {
        if !is_nickel_file(rel) || is_invalid_fixture_path(rel) {
            continue;
        }
        if let Some(matched_dir) = matching_workflow_dir(rel, &workflow_dirs) {
            if is_helper_module_path(rel) {
                staged_helpers.insert(rel.clone());
                fanout_dirs.insert(matched_dir.to_owned());
            } else {
                target_workflows.insert(rel.clone());
            }
        } else if rel.ends_with(".lattice.ncl") {
            target_workflows.insert(rel.clone());
        }
    }

    if !fanout_dirs.is_empty() {
        for tracked in list_indexed_ncl_files(&repo_root)? {
            if is_invalid_fixture_path(&tracked) || is_helper_module_path(&tracked) {
                continue;
            }
            if let Some(dir) = matching_workflow_dir(&tracked, &workflow_dirs)
                && fanout_dirs.contains(dir)
            {
                target_workflows.insert(tracked);
            }
        }
    }

    if target_workflows.is_empty() && staged_helpers.is_empty() {
        let elapsed_ms = elapsed_millis(started);
        let report = PreCommitReport {
            schema: PRE_COMMIT_SCHEMA,
            mode: "pre-commit",
            repo: repo_root.display().to_string(),
            status: "pass",
            strict,
            files_checked: 0,
            failed_count: 0,
            elapsed_ms,
            files: Vec::new(),
        };
        emit_report(args.json, &report)?;
        return Ok(true);
    }

    let mut staged_sources: Vec<(String, String)> = Vec::with_capacity(target_workflows.len());
    let mut needs_index_snapshot = !staged_helpers.is_empty();
    for rel in &target_workflows {
        let Some(src) = read_staged_blob(&repo_root, rel)? else {
            return Err(format!("staged workflow {rel} is not valid UTF-8"));
        };
        if source_needs_filesystem_context(&src) {
            needs_index_snapshot = true;
        }
        staged_sources.push((rel.clone(), src));
    }

    // Materialize ONLY index-tracked `.ncl` / `.md` blobs into a temp directory when relative
    // Nickel `import`s or Markdown agent prompt files are referenced.
    let snapshot_dir = if needs_index_snapshot {
        Some(materialize_staged_nickel_index(&repo_root)?)
    } else {
        None
    };

    let mut file_reports: Vec<PreCommitFileReport> = Vec::with_capacity(staged_sources.len() + staged_helpers.len());

    // Validate syntax of any staged helper library module first.
    for helper_rel in &staged_helpers {
        let eval_res: Result<(), String> = match snapshot_dir.as_ref() {
            Some(dir) => crate::nickel::evaluate_file(&dir.path().join(helper_rel))
                .map(|_| ())
                .map_err(|err| err.to_string()),
            None => match read_staged_blob(&repo_root, helper_rel)? {
                Some(src) => crate::nickel::evaluate_source(&src)
                    .map(|_| ())
                    .map_err(|err| err.to_string()),
                None => Err("non-UTF-8 Nickel helper".to_owned()),
            },
        };
        if let Err(err) = eval_res {
            file_reports.push(PreCommitFileReport {
                rel_path: helper_rel.clone(),
                workflow_name: None,
                workflow_revision: None,
                passed: false,
                fatal_count: 1,
                warning_count: 0,
                error: Some(format!("helper Nickel evaluation failed: {err}")),
                diagnostics: Vec::new(),
            });
        }
    }

    for (rel, src) in &staged_sources {
        let workflow_result = match snapshot_dir.as_ref() {
            Some(dir) if source_needs_filesystem_context(src) || !staged_helpers.is_empty() => {
                load_workflow_from_nickel_file(&dir.path().join(rel))
            }
            _ => load_workflow_from_nickel_source(src),
        };
        let report = match workflow_result {
            Ok(workflow) => evaluate_loaded_workflow(rel, &workflow, strict),
            Err(error) => PreCommitFileReport {
                rel_path: rel.clone(),
                workflow_name: None,
                workflow_revision: None,
                passed: false,
                fatal_count: 1,
                warning_count: 0,
                error: Some(error),
                diagnostics: Vec::new(),
            },
        };
        file_reports.push(report);
    }

    let failed_count = file_reports.iter().filter(|r| !r.passed).count();
    let elapsed_ms = elapsed_millis(started);
    let report = PreCommitReport {
        schema: PRE_COMMIT_SCHEMA,
        mode: "pre-commit",
        repo: repo_root.display().to_string(),
        status: if failed_count == 0 { "pass" } else { "fail" },
        strict,
        files_checked: file_reports.len(),
        failed_count,
        elapsed_ms,
        files: file_reports,
    };
    emit_report(args.json, &report)?;
    Ok(failed_count == 0)
}

fn evaluate_loaded_workflow(
    rel_path: &str,
    workflow: &crate::engine::workflow::Workflow,
    strict: bool,
) -> PreCommitFileReport {
    let validation_diags = validate_workflow(workflow);
    let lint_report = lint_workflow_with_options(workflow, LintOptions { strict });
    let revision = workflow_revision(workflow)
        .ok()
        .map(|rev| rev.content_hash.as_str().to_owned());

    let mut diagnostics = Vec::new();
    let mut fatal_count = 0usize;
    let mut warning_count = 0usize;
    let mut seen_keys: BTreeSet<(String, String)> = BTreeSet::new();

    let mut push_diag = |severity: DiagnosticSeverity, code: String, message: String| {
        if !seen_keys.insert((code.clone(), message.clone())) {
            return;
        }
        let sev = match severity {
            DiagnosticSeverity::Fatal => {
                fatal_count += 1;
                "fatal"
            }
            DiagnosticSeverity::Warning => {
                warning_count += 1;
                "warning"
            }
        };
        diagnostics.push(PreCommitDiagnosticJson {
            severity: sev.to_owned(),
            code,
            message,
        });
    };

    for diag in &validation_diags {
        push_diag(diag.severity, format!("{:?}", diag.code), diag.message.clone());
    }
    for diag in &lint_report.diagnostics {
        push_diag(diag.severity, format!("{:?}", diag.code), diag.message.clone());
    }

    let passed = fatal_count == 0 && lint_report.passed;
    PreCommitFileReport {
        rel_path: rel_path.to_owned(),
        workflow_name: Some(lint_report.workflow_name),
        workflow_revision: revision,
        passed,
        fatal_count,
        warning_count,
        error: None,
        diagnostics,
    }
}

fn emit_report(as_json: bool, report: &PreCommitReport) -> Result<(), String> {
    if as_json {
        let text = serde_json::to_string_pretty(report)
            .map_err(|error| format!("failed to serialize pre-commit JSON report: {error}"))?;
        println!("{text}");
        return Ok(());
    }

    for file in &report.files {
        if let Some(error) = &file.error {
            eprintln!("lattice pre-commit [FAIL] {}: {error}", file.rel_path);
        }
        for diag in &file.diagnostics {
            let level = if diag.severity == "fatal" { "FAIL" } else { "WARN" };
            eprintln!(
                "lattice pre-commit [{level}] {} [{}]: {}",
                file.rel_path, diag.code, diag.message
            );
        }
    }

    if report.failed_count == 0 {
        println!(
            "lattice pre-commit: PASS ({} staged workflow(s), {}ms)",
            report.files_checked, report.elapsed_ms
        );
    } else {
        eprintln!(
            "lattice pre-commit: FAIL ({}/{} staged workflow(s) failed in {}ms)",
            report.failed_count, report.files_checked, report.elapsed_ms
        );
    }
    Ok(())
}

fn normalized_workflow_dirs(explicit: &[String]) -> Vec<String> {
    if explicit.is_empty() {
        return vec!["workflows".to_owned()];
    }
    explicit
        .iter()
        .map(|d| d.trim().trim_matches('/').to_owned())
        .filter(|d| !d.is_empty())
        .collect()
}

fn is_nickel_file(rel_path: &str) -> bool {
    Path::new(rel_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ncl"))
}

fn is_invalid_fixture_path(rel_path: &str) -> bool {
    rel_path.ends_with(".invalid.ncl")
        || rel_path.contains("/invalid/")
        || rel_path.starts_with("invalid/")
        || rel_path.contains("/fixtures/invalid/")
}

fn is_helper_module_path(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    matches!(file_name, "shared.ncl" | "common.ncl" | "lib.ncl" | "helpers.ncl")
        || rel_path.contains("/lib/")
        || rel_path.contains("/contracts/")
}

fn matching_workflow_dir<'a>(rel_path: &str, dirs: &'a [String]) -> Option<&'a str> {
    for dir in dirs {
        let prefix = format!("{dir}/");
        if rel_path.starts_with(&prefix) {
            return Some(dir.as_str());
        }
    }
    None
}

fn source_needs_filesystem_context(source: &str) -> bool {
    source.contains("import ") || source.contains("import\"") || source.contains(".md")
}

fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn resolve_repo_root(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let base = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(|error| format!("failed to resolve current directory: {error}"))?,
    };
    let output = Command::new("git")
        .arg("-C")
        .arg(&base)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|error| format!("failed to invoke git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "not a git repository at {}: {}",
            base.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let trimmed = String::from_utf8(output.stdout)
        .map_err(|error| format!("git rev-parse output is not valid UTF-8: {error}"))?
        .trim()
        .to_owned();
    if trimmed.is_empty() {
        return Err(format!("git rev-parse returned empty root for {}", base.display()));
    }
    Ok(PathBuf::from(trimmed))
}

fn resolve_hook_path(repo_root: &Path) -> Result<PathBuf, String> {
    let hooks_path_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .map_err(|error| format!("failed to query git core.hooksPath: {error}"))?;
    if hooks_path_out.status.success() {
        let configured = String::from_utf8_lossy(&hooks_path_out.stdout).trim().to_owned();
        if !configured.is_empty() {
            let dir = PathBuf::from(&configured);
            let abs_dir = if dir.is_absolute() { dir } else { repo_root.join(dir) };
            return Ok(abs_dir.join("pre-commit"));
        }
    }
    let git_path_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--git-path", "hooks/pre-commit"])
        .output()
        .map_err(|error| format!("failed to resolve git hooks path: {error}"))?;
    if !git_path_out.status.success() {
        return Err(format!(
            "git rev-parse --git-path hooks/pre-commit failed: {}",
            String::from_utf8_lossy(&git_path_out.stderr).trim()
        ));
    }
    let rel = String::from_utf8_lossy(&git_path_out.stdout).trim().to_owned();
    let path = PathBuf::from(rel);
    Ok(if path.is_absolute() { path } else { repo_root.join(path) })
}

fn hook_block(args: &PreCommitCommandArgs) -> String {
    let mut parts = vec!["lattice".to_owned(), "pre-commit".to_owned()];
    if args.no_strict {
        parts.push("--no-strict".to_owned());
    }
    for dir in &args.workflow_dirs {
        let cleaned = dir.trim().trim_matches('/');
        if !cleaned.is_empty() {
            parts.push("--workflow-dir".to_owned());
            parts.push(cleaned.to_owned());
        }
    }
    let cmd = parts.join(" ");
    format!(
        "{HOOK_BEGIN_MARKER}\nif command -v lattice >/dev/null 2>&1; then\n  {cmd} || exit $?\nfi\n{HOOK_END_MARKER}"
    )
}

/// Merge `block` idempotently into `existing` shell script content, placing it before any
/// early-terminating `exec` block or trailing `exit 0` so the hook always executes.
#[must_use]
pub fn merge_hook_content(existing: Option<&str>, block: &str) -> String {
    let Some(content) = existing else {
        return format!("#!/bin/sh\nset -eu\n\n{block}\n");
    };
    if content.trim().is_empty() {
        return format!("#!/bin/sh\nset -eu\n\n{block}\n");
    }

    if let (Some(start), Some(end_marker_start)) = (content.find(HOOK_BEGIN_MARKER), content.find(HOOK_END_MARKER))
        && end_marker_start >= start
    {
        let end = end_marker_start + HOOK_END_MARKER.len();
        let mut out = String::with_capacity(content.len() + block.len());
        out.push_str(&content[..start]);
        out.push_str(block);
        out.push_str(&content[end..]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }

    let lines: Vec<&str> = content.lines().collect();
    let mut insert_idx: Option<usize> = None;
    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if trimmed.starts_with("exec ") {
            insert_idx = Some(i);
            break;
        }
        if trimmed.starts_with("if ") {
            let block_start = i;
            let mut depth = 1usize;
            let mut has_exec = false;
            i += 1;
            while i < lines.len() && depth > 0 {
                let inner = lines[i].trim_start();
                if !inner.starts_with('#') {
                    if inner.starts_with("if ") {
                        depth += 1;
                    } else if inner == "fi" || inner.starts_with("fi ") || inner.starts_with("fi;") {
                        depth -= 1;
                    } else if inner.starts_with("exec ") {
                        has_exec = true;
                    }
                }
                i += 1;
            }
            if has_exec {
                insert_idx = Some(block_start);
                break;
            }
            continue;
        }
        i += 1;
    }

    if insert_idx.is_none() {
        for idx in (0..lines.len()).rev() {
            let trimmed = lines[idx].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed == "exit 0" {
                insert_idx = Some(idx);
            }
            break;
        }
    }

    let mut out = String::with_capacity(content.len() + block.len() + 4);
    match insert_idx {
        Some(idx) => {
            for line in &lines[..idx] {
                out.push_str(line);
                out.push('\n');
            }
            if idx > 0 && !lines[idx - 1].trim().is_empty() {
                out.push('\n');
            }
            out.push_str(block);
            out.push_str("\n\n");
            for line in &lines[idx..] {
                out.push_str(line);
                out.push('\n');
            }
        }
        None => {
            out.push_str(content);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
            out.push_str(block);
            out.push('\n');
        }
    }
    out
}

fn install_hook(repo_root: &Path, args: &PreCommitCommandArgs) -> Result<(), String> {
    let hook_path = resolve_hook_path(repo_root)?;
    if let Some(parent) = hook_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create hooks directory {}: {error}", parent.display()))?;
    }
    let existing = if hook_path.exists() {
        Some(
            fs::read_to_string(&hook_path)
                .map_err(|error| format!("failed to read {}: {error}", hook_path.display()))?,
        )
    } else {
        None
    };
    let merged = merge_hook_content(existing.as_deref(), &hook_block(args));
    fs::write(&hook_path, merged.as_bytes())
        .map_err(|error| format!("failed to write {}: {error}", hook_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_path)
            .map_err(|error| format!("failed to stat {}: {error}", hook_path.display()))?
            .permissions();
        perms.set_mode(perms.mode() | 0o111);
        fs::set_permissions(&hook_path, perms)
            .map_err(|error| format!("failed to chmod +x {}: {error}", hook_path.display()))?;
    }
    if args.json {
        let payload = PreCommitInstallReport {
            schema: PRE_COMMIT_SCHEMA,
            mode: "install",
            hook_path: hook_path.display().to_string(),
            installed: true,
        };
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|error| format!("failed to serialize install JSON: {error}"))?;
        println!("{text}");
    } else {
        println!("lattice pre-commit: installed hook at {}", hook_path.display());
    }
    Ok(())
}

fn list_staged_files(repo_root: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--cached", "--name-only", "--diff-filter=ACM", "-z"])
        .output()
        .map_err(|error| format!("failed to list staged files: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git diff --cached failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(parse_nul_paths(&output.stdout))
}

fn list_indexed_ncl_files(repo_root: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-files", "-z", "--", "*.ncl"])
        .output()
        .map_err(|error| format!("failed to list indexed Nickel files: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(parse_nul_paths(&output.stdout))
}

fn parse_nul_paths(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .filter_map(|slice| std::str::from_utf8(slice).ok().map(str::to_owned))
        .collect()
}

fn read_staged_blob(repo_root: &Path, rel_path: &str) -> Result<Option<String>, String> {
    let spec = format!(":{rel_path}");
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show", &spec])
        .output()
        .map_err(|error| format!("failed to read staged blob {rel_path}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git show {spec} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8(output.stdout).ok())
}

struct StagedSnapshotDir {
    path: PathBuf,
}

impl StagedSnapshotDir {
    fn new() -> Result<Self, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lattice-pre-commit-snapshot-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .map_err(|error| format!("failed to create staged snapshot tempdir {}: {error}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagedSnapshotDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn materialize_staged_nickel_index(repo_root: &Path) -> Result<StagedSnapshotDir, String> {
    let tmp = StagedSnapshotDir::new()?;
    let list_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-files", "-z", "--", "*.ncl", "*.md"])
        .output()
        .map_err(|error| format!("failed to enumerate indexed .ncl/.md files: {error}"))?;
    if !list_out.status.success() {
        return Err(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&list_out.stderr).trim()
        ));
    }
    let paths = parse_nul_paths(&list_out.stdout);
    if paths.is_empty() {
        return Ok(tmp);
    }
    let mut prefix = tmp.path().as_os_str().to_os_string();
    prefix.push("/");
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo_root)
        .arg("checkout-index")
        .arg("-f")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--");
    for path in &paths {
        cmd.arg(path);
    }
    let out = cmd
        .output()
        .map_err(|error| format!("failed to materialize staged index files: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git checkout-index failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_hook_content_coexists_with_vein_before_exec_and_is_idempotent() {
        let existing = "\
#!/bin/sh
set -eu

REPO_ROOT=\"$(git rev-parse --show-toplevel)\"
cd \"$REPO_ROOT\"

# BEGIN VEIN-PRE-COMMIT-HOOK
if command -v vein >/dev/null 2>&1; then
  vein pre-commit || exit $?
fi
# END VEIN-PRE-COMMIT-HOOK

if [ -x \"$REPO_ROOT/target/debug/xtask\" ]; then
  exec \"$REPO_ROOT/target/debug/xtask\" pre-commit
fi
";
        let block = "\
# BEGIN LATTICE-PRE-COMMIT-HOOK
if command -v lattice >/dev/null 2>&1; then
  lattice pre-commit || exit $?
fi
# END LATTICE-PRE-COMMIT-HOOK";
        let first = merge_hook_content(Some(existing), block);
        let vein_pos = first.find("# BEGIN VEIN-PRE-COMMIT-HOOK").expect("vein preserved");
        let lattice_pos = first.find(HOOK_BEGIN_MARKER).expect("lattice inserted");
        let exec_if_pos = first
            .find("if [ -x \"$REPO_ROOT/target/debug/xtask\" ]")
            .expect("xtask exec preserved");
        assert!(vein_pos < lattice_pos && lattice_pos < exec_if_pos, "{first}");
        assert_eq!(first, merge_hook_content(Some(&first), block));
    }
}
