//! Fast staged-blob pre-commit gate (`lattice pre-commit`) for Nickel workflows.
//!
//! Inspects ONLY the exact staged git index (`git diff --cached` + `git show :<path>`, or an
//! ephemeral `git checkout-index` snapshot for workflows using relative `import`s) so unstaged
//! working-tree edits never leak into commit validation.
//!
//! Also provides `lattice pre-commit --install` to install an idempotent, portable, zero-`/home/`
//! hook block honoring `core.hooksPath` (or `.git/hooks/pre-commit`).

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;
use std::time::Instant;

use clap::Args;
use serde::Serialize;

use crate::engine::effect::execution::RunContextProvider as _;
use crate::engine::executor::Executor;
use crate::engine::executor::NodeStatus;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::Workflow;
use crate::headless::local_authority::LocalExactWorkflowAuthorityProvider;
use crate::orchestration::workflow_revision;
use crate::shift_left::LintOptions;
use crate::shift_left::lint_workflow_with_options;
use crate::shift_left::load_workflow_from_nickel_file;
use crate::shift_left::load_workflow_from_nickel_source;
use crate::store::Store;
use crate::workflow_validation::DiagnosticSeverity;
use crate::workflow_validation::validate_workflow;

/// Wire schema identifier for `lattice pre-commit --json`.
pub const PRE_COMMIT_SCHEMA: &str = "lattice.pre-commit.v1";

const HOOK_BEGIN_MARKER: &str = "# BEGIN LATTICE-PRE-COMMIT-HOOK";
const HOOK_END_MARKER: &str = "# END LATTICE-PRE-COMMIT-HOOK";
const DEFAULT_PRE_COMMIT_WORKFLOW: &str = "workflows/pre-commit.ncl";
const PRE_COMMIT_ACTIVE_ENV: &str = "LATTICE_PRE_COMMIT_ACTIVE";
const PRE_COMMIT_REPO_ENV: &str = "LATTICE_PRE_COMMIT_REPO";
const PRE_COMMIT_STAGED_KEY_ENV: &str = "LATTICE_STAGED_KEY";
const MAX_PRE_COMMIT_CACHE_ENTRIES: usize = 4_096;

/// CLI arguments for `lattice pre-commit`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitCommandArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Repository-relative workflow directory prefix to validate (repeatable; defaults to `workflows`).
    #[arg(long = "workflow-dir", value_name = "DIR")]
    pub workflow_dirs: Vec<String>,

    /// Explicit Nickel workflow file to execute as the repository's pre-commit DAG
    /// (defaults to auto-discovering `workflows/pre-commit.ncl` when present).
    #[arg(long, value_name = "PATH")]
    pub workflow: Option<PathBuf>,

    /// Skip executing `workflows/pre-commit.ncl` (run static staged-workflow validation only).
    #[arg(long)]
    pub no_run_workflow: bool,

    /// Persistent store directory for content-addressed pre-commit caching
    /// (defaults to `<git-dir>/lattice-precommit-store`).
    #[arg(long, value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,

    /// Bypass content-addressed node cache reads for this pre-commit workflow run.
    #[arg(long)]
    pub no_cache: bool,

    /// Maximum concurrent ready-frontier nodes when executing the pre-commit workflow.
    #[arg(long, default_value_t = 4)]
    pub jobs: u32,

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
struct PreCommitFailedNodeJson {
    node_id: u64,
    label: String,
    error: String,
}

#[derive(Debug, Serialize)]
struct PreCommitWorkflowRunReport {
    path: String,
    workflow_name: String,
    run_id: u64,
    succeeded: bool,
    nodes_completed: usize,
    nodes_skipped: usize,
    nodes_failed: usize,
    cache_hits: usize,
    elapsed_ms: u64,
    failed_nodes: Vec<PreCommitFailedNodeJson>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_run: Option<PreCommitWorkflowRunReport>,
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
pub async fn run_pre_commit(args: &PreCommitCommandArgs) -> ExitCode {
    match run_pre_commit_inner(args).await {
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

async fn run_pre_commit_inner(args: &PreCommitCommandArgs) -> Result<bool, String> {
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

    let mut file_reports: Vec<PreCommitFileReport> = Vec::new();

    if !target_workflows.is_empty() || !staged_helpers.is_empty() {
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
    }

    let static_failed_count = file_reports.iter().filter(|r| !r.passed).count();
    let recursion_active = std::env::var_os(PRE_COMMIT_ACTIVE_ENV).is_some_and(|v| !v.is_empty());

    // Step 2: Execute the repository's declarative pre-commit workflow DAG (explicit `--workflow`
    // or auto-discovered `workflows/pre-commit.ncl`) if static checks passed and recursion guard
    // is not active.
    let workflow_run = if static_failed_count == 0
        && !args.no_run_workflow
        && !recursion_active
        && let Some(wf_path) = resolve_pre_commit_workflow_path(&repo_root, args.workflow.as_deref())?
    {
        Some(execute_pre_commit_workflow(&repo_root, &wf_path, &staged_files, args, strict).await?)
    } else {
        None
    };

    let workflow_failed = workflow_run.as_ref().is_some_and(|run| !run.succeeded);
    let failed_count = static_failed_count + usize::from(workflow_failed);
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
        workflow_run,
    };
    emit_report(args.json, &report)?;
    Ok(failed_count == 0)
}

fn resolve_pre_commit_workflow_path(repo_root: &Path, explicit: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if let Some(path) = explicit {
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            repo_root.join(path)
        };
        if !resolved.is_file() {
            return Err(format!("pre-commit workflow not found: {}", resolved.display()));
        }
        return Ok(Some(resolved));
    }
    let candidate = repo_root.join(DEFAULT_PRE_COMMIT_WORKFLOW);
    if candidate.is_file() {
        Ok(Some(candidate))
    } else {
        Ok(None)
    }
}

fn resolve_pre_commit_cache_dir(repo_root: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            repo_root.join(dir)
        });
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--git-path", "lattice-precommit-store"])
        .output()
        .map_err(|error| format!("failed to resolve git pre-commit cache dir: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse --git-path lattice-precommit-store failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let path = PathBuf::from(rel);
    Ok(if path.is_absolute() { path } else { repo_root.join(path) })
}

fn compute_staged_index_key(repo_root: &Path) -> Result<String, String> {
    let head_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .map_err(|error| format!("failed to query git HEAD: {error}"))?;
    let head = if head_out.status.success() {
        String::from_utf8_lossy(&head_out.stdout).trim().to_owned()
    } else {
        "unborn".to_owned()
    };
    let tree_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("write-tree")
        .output()
        .map_err(|error| format!("failed to compute git write-tree for staged index: {error}"))?;
    if !tree_out.status.success() {
        return Err(format!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&tree_out.stderr).trim()
        ));
    }
    let tree = String::from_utf8_lossy(&tree_out.stdout).trim().to_owned();
    Ok(format!("{head}:{tree}"))
}

fn inject_pre_commit_shell_context(workflow: &mut Workflow, repo_root: &Path, staged_key: &str) {
    let repo_str = repo_root.display().to_string();
    let node_ids: Vec<_> = workflow.graph.nodes().map(|n| n.id).collect();
    for node_id in node_ids {
        if let Some(NodeConfig::Shell {
            command,
            cwd,
            mut env,
            timeout_secs,
            pipe_stdin,
        }) = workflow.node_config(node_id).cloned()
        {
            env.insert(PRE_COMMIT_ACTIVE_ENV.to_owned(), "1".to_owned());
            env.insert(PRE_COMMIT_REPO_ENV.to_owned(), repo_str.clone());
            env.insert(PRE_COMMIT_STAGED_KEY_ENV.to_owned(), staged_key.to_owned());
            let effective_cwd = cwd.or_else(|| Some(repo_str.clone()));
            workflow.set_node_config(node_id, NodeConfig::Shell {
                command,
                cwd: effective_cwd,
                env,
                timeout_secs,
                pipe_stdin,
            });
        }
    }
}

async fn execute_pre_commit_workflow(
    repo_root: &Path,
    workflow_path: &Path,
    staged_files: &[String],
    args: &PreCommitCommandArgs,
    strict: bool,
) -> Result<PreCommitWorkflowRunReport, String> {
    let started = Instant::now();
    let rel_display = workflow_path
        .strip_prefix(repo_root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| workflow_path.display().to_string());

    // Staged-blob consistency: if the pre-commit workflow itself is staged, load from the
    // staged index rather than an unstaged working-tree edit.
    let mut workflow = if staged_files.iter().any(|p| p == &rel_display) {
        let Some(staged_src) = read_staged_blob(repo_root, &rel_display)? else {
            return Err(format!("staged pre-commit workflow {rel_display} is not valid UTF-8"));
        };
        if source_needs_filesystem_context(&staged_src) {
            let snap = materialize_staged_nickel_index(repo_root)?;
            load_workflow_from_nickel_file(&snap.path().join(&rel_display))?
        } else {
            load_workflow_from_nickel_source(&staged_src)?
        }
    } else {
        load_workflow_from_nickel_file(workflow_path)?
    };

    let check = evaluate_loaded_workflow(&rel_display, &workflow, strict);
    if !check.passed {
        let detail = check
            .diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!("pre-commit workflow {rel_display} failed static validation: {detail}"));
    }

    let staged_key = compute_staged_index_key(repo_root)?;
    inject_pre_commit_shell_context(&mut workflow, repo_root, &staged_key);

    let cache_dir = resolve_pre_commit_cache_dir(repo_root, args.cache_dir.as_deref())?;
    fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("failed to create pre-commit cache dir {}: {error}", cache_dir.display()))?;
    let store_path = crate::config::store_path(&cache_dir);
    let store = Store::new(&store_path).map_err(|error| format!("failed to open pre-commit store: {error}"))?;
    let run_id = store
        .next_run_id()
        .map_err(|error| format!("failed to allocate pre-commit run id: {error}"))?;

    let mut local_roots = BTreeMap::new();
    local_roots.insert("repo".to_owned(), repo_root.to_path_buf());
    let authority_provider = LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(&workflow, run_id, local_roots.clone())?;
    let authority = authority_provider
        .load(run_id, Some(store.clone()))
        .map_err(|error| format!("failed to load pre-commit local authority: {error}"))?;

    let workflow_catalog = std::sync::Arc::new(
        crate::engine::WorkflowCatalogRepository::from_repository(&store)
            .map_err(|error| format!("failed to load workflow catalog: {error}"))?,
    );
    let subworkflow_shell = crate::engine::RepositorySubworkflowRunnerShell::product(workflow_catalog)
        .with_local_effect_authority(store.clone(), local_roots)
        .with_required_shell_success();

    let slots = args.jobs.max(1);
    let frontier_policy = lattice_core::scheduling::CapacityPolicy {
        total_slots: slots,
        lane_slots: crate::engine::frontier::uniform_lane_limits(slots),
    };
    let mut executor = Executor::new()
        .with_frontier_policy(frontier_policy)
        .map_err(|error| format!("invalid pre-commit frontier policy: {error:?}"))?
        .with_required_shell_success()
        .with_subworkflow_runner_shell(Box::new(subworkflow_shell));

    let cache = if args.no_cache {
        HashMap::new()
    } else {
        store.load_all_cache(MAX_PRE_COMMIT_CACHE_ENTRIES).unwrap_or_default()
    };

    let outcome = executor.run_authorized_until_approval(&workflow, &cache, &authority).await;

    let mut nodes_completed = 0usize;
    let mut nodes_skipped = 0usize;
    let mut nodes_failed = 0usize;
    let mut cache_hits = 0usize;
    let mut failed_nodes = Vec::new();

    for step in &outcome.results {
        match &step.status {
            NodeStatus::Completed { outputs, cached, .. } => {
                nodes_completed += 1;
                if *cached {
                    cache_hits += 1;
                } else if !args.no_cache {
                    let _ = store.put_cache(&step.input_hash, outputs);
                }
            }
            NodeStatus::Skipped => {
                nodes_skipped += 1;
            }
            NodeStatus::Failed { error, .. } => {
                nodes_failed += 1;
                let label = workflow
                    .graph
                    .node(step.node_id)
                    .map(|n| n.label.clone())
                    .unwrap_or_else(|| format!("node-{}", step.node_id.0));
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: step.node_id.0,
                    label,
                    error: error.clone(),
                });
            }
            NodeStatus::Pending | NodeStatus::Running => {
                nodes_failed += 1;
                let label = workflow
                    .graph
                    .node(step.node_id)
                    .map(|n| n.label.clone())
                    .unwrap_or_else(|| format!("node-{}", step.node_id.0));
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: step.node_id.0,
                    label,
                    error: "node did not reach terminal state".to_owned(),
                });
            }
        }
    }

    let succeeded = nodes_failed == 0 && outcome.suspension.is_none();
    Ok(PreCommitWorkflowRunReport {
        path: rel_display,
        workflow_name: workflow.meta.name.clone(),
        run_id: run_id.0,
        succeeded,
        nodes_completed,
        nodes_skipped,
        nodes_failed,
        cache_hits,
        elapsed_ms: elapsed_millis(started),
        failed_nodes,
    })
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

    if let Some(run) = &report.workflow_run {
        for failed in &run.failed_nodes {
            eprintln!(
                "lattice pre-commit [FAIL] {} node {} ({}): {}",
                run.path, failed.node_id, failed.label, failed.error
            );
        }
    }

    if report.failed_count == 0 {
        if let Some(run) = &report.workflow_run {
            println!(
                "lattice pre-commit: PASS ({} staged workflow(s); DAG '{}' completed={}, skipped={}, cache_hits={}, {}ms)",
                report.files_checked,
                run.workflow_name,
                run.nodes_completed,
                run.nodes_skipped,
                run.cache_hits,
                report.elapsed_ms
            );
        } else {
            println!(
                "lattice pre-commit: PASS ({} staged workflow(s), {}ms)",
                report.files_checked, report.elapsed_ms
            );
        }
    } else {
        eprintln!(
            "lattice pre-commit: FAIL ({} failure(s), {} staged workflow(s) checked in {}ms)",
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
    source.contains("import \"") || source.contains("import\"") || source.contains("agent_prompt_file")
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
    use std::io::Write as _;
    use std::process::Stdio;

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
    if list_out.stdout.is_empty() {
        return Ok(tmp);
    }
    let mut prefix = tmp.path().as_os_str().to_os_string();
    prefix.push("/");
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("checkout-index")
        .arg("-f")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--stdin")
        .arg("-z")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to spawn git checkout-index --stdin -z: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&list_out.stdout)
            .map_err(|error| format!("failed to stream staged index paths to git checkout-index: {error}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|error| format!("failed to wait for git checkout-index: {error}"))?;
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
