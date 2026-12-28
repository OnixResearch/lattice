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
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use clap::Args;
use clap::Subcommand;
use regex::Regex;
use serde::Deserialize;
use serde::Serialize;

use crate::engine::effect::execution::RunContextProvider as _;
use crate::engine::executor::Executor;
use crate::engine::executor::NodeStatus;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::Workflow;
use crate::headless::local_authority::LocalExactWorkflowAuthorityProvider;
use crate::orchestration::workflow_revision;
use crate::shift_left::DEFAULT_MAX_SCENARIOS;
use crate::shift_left::LintOptions;
use crate::shift_left::SimulationMode;
use crate::shift_left::explain_workflow_plan;
use crate::shift_left::lint_workflow_with_options;
use crate::shift_left::load_workflow_from_nickel_file;
use crate::shift_left::load_workflow_from_nickel_source;
use crate::shift_left::simulate_workflow;
use crate::store::Store;
use crate::workflow_validation::DiagnosticSeverity;
use crate::workflow_validation::validate_workflow;

/// Wire schema identifier for `lattice pre-commit --json`.
pub const PRE_COMMIT_SCHEMA: &str = "lattice.pre-commit.v1";

/// Wire schema identifier for tree-attested pre-commit receipts.
pub const PRE_COMMIT_RECEIPT_SCHEMA: &str = "lattice.pre-commit-receipt.v1";

/// Wire schema identifier for pre-commit failure incident exports.
pub const PRE_COMMIT_INCIDENT_SCHEMA: &str = "lattice.pre-commit-incident.v1";

/// Wire schema identifier for `lattice pre-commit hygiene --json`.
pub const PRE_COMMIT_HYGIENE_SCHEMA: &str = "lattice.pre-commit-hygiene.v1";

/// Wire schema identifier for `lattice pre-commit verify-receipt --json`.
pub const PRE_COMMIT_VERIFY_RECEIPT_SCHEMA: &str = "lattice.pre-commit-verify-receipt.v1";

const HOOK_BEGIN_MARKER: &str = "# BEGIN LATTICE-PRE-COMMIT-HOOK";
const HOOK_END_MARKER: &str = "# END LATTICE-PRE-COMMIT-HOOK";
const DEFAULT_PRE_COMMIT_WORKFLOW: &str = "workflows/pre-commit.ncl";
const PRE_COMMIT_ACTIVE_ENV: &str = "LATTICE_PRE_COMMIT_ACTIVE";
const PRE_COMMIT_REPO_ENV: &str = "LATTICE_PRE_COMMIT_REPO";
const PRE_COMMIT_STAGED_KEY_ENV: &str = "LATTICE_STAGED_KEY";
const PRE_COMMIT_CACHE_SCOPE_ENV: &str = "LATTICE_CACHE_SCOPE";
const PRE_COMMIT_FIX_ENV: &str = "LATTICE_PRE_COMMIT_FIX";
const MAX_PRE_COMMIT_CACHE_ENTRIES: usize = 4_096;
const DEFAULT_RECEIPT_MAX_AGE_SECS: u64 = 900;
const RECEIPT_FUTURE_SKEW_SECS: u64 = 60;

/// Native zero-Python helper subcommands under `lattice pre-commit`.
#[derive(Subcommand, Debug, Clone)]
pub enum PreCommitSubcommand {
    /// Classify staged files against rule patterns and compute deterministic subtree BLAKE3 digests.
    Classify(PreCommitClassifyArgs),
    /// Scan exact staged blobs and added diff lines for secrets, host path leaks, lockfile SSH URLs, custom regexes, and ratchets.
    Hygiene(PreCommitHygieneArgs),
    /// Verify a tree-attested pre-commit receipt (`HEAD^{tree}` or `--tree`) for commit-to-push handoff.
    VerifyReceipt(PreCommitVerifyReceiptArgs),
}

/// CLI arguments for `lattice pre-commit classify`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitClassifyArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Classification rule `NAME=SPEC` (repeatable; SPEC supports comma-separated prefixes, `*suffix`, or `prefix:suffix`).
    #[arg(long = "rule", value_name = "NAME=SPEC")]
    pub rules: Vec<String>,

    /// Subtree digest `NAME=DIR[,DIR...]` computed deterministically from `git ls-files --stage -z` (repeatable).
    #[arg(long = "subtree", value_name = "NAME=DIR")]
    pub subtrees: Vec<String>,

    /// Emit compact machine-readable JSON (always emitted by `classify`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit hygiene`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitHygieneArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Reject staged text blobs containing host user-directory path literals.
    #[arg(long)]
    pub ban_host_paths: bool,

    /// Reject `ssh://` or `git@` dependency URLs in staged `Cargo.lock` files.
    #[arg(long)]
    pub ban_lock_ssh: bool,

    /// Reject PEM private key markers and AWS AKIA access key markers in staged text blobs.
    #[arg(long)]
    pub ban_secrets: bool,

    /// Custom forbidden regex rule `LABEL=REGEX` applied to staged text blobs (repeatable).
    #[arg(long = "ban-regex", value_name = "LABEL=REGEX")]
    pub ban_regex: Vec<String>,

    /// Reject newly added `#[allow(clippy::...)]` lines in staged diff under PREFIX (repeatable).
    #[arg(long = "ratchet-allow-clippy", value_name = "PREFIX")]
    pub ratchet_allow_clippy: Vec<String>,

    /// Reject newly added `unsafe {` / `unsafe fn` / `unsafe impl` lines in staged diff under PREFIX (repeatable).
    #[arg(long = "ratchet-unsafe", value_name = "PREFIX")]
    pub ratchet_unsafe: Vec<String>,

    /// Repository-relative path prefix excluded from hygiene checks (repeatable).
    #[arg(long = "exclude-path", value_name = "PREFIX")]
    pub exclude_paths: Vec<String>,

    /// Emit machine-readable JSON (`lattice.pre-commit-hygiene.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit verify-receipt`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitVerifyReceiptArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Git tree OID to verify (defaults to `git rev-parse HEAD^{tree}`).
    #[arg(long, value_name = "OID")]
    pub tree: Option<String>,

    /// Required gate node label that must appear in the receipt's `passed_nodes` (repeatable).
    #[arg(long = "gate", value_name = "LABEL")]
    pub gates: Vec<String>,

    /// Maximum allowed receipt age in seconds (default: 900).
    #[arg(long, default_value_t = DEFAULT_RECEIPT_MAX_AGE_SECS, value_name = "N")]
    pub max_age_secs: u64,

    /// Persistent store directory containing `receipts/<tree_oid>.json` (defaults to `<git-dir>/lattice-precommit-store`).
    #[arg(long, value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,

    /// Explicit on-disk pre-commit workflow path to verify `workflow_revision` against (defaults to receipt's `workflow_path`).
    #[arg(long, value_name = "PATH")]
    pub workflow: Option<PathBuf>,

    /// Emit machine-readable JSON (`lattice.pre-commit-verify-receipt.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitCommandArgs {
    /// Optional native helper subcommand (`classify`, `hygiene`, `verify-receipt`).
    #[command(subcommand)]
    pub subcommand: Option<PreCommitSubcommand>,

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

    /// Skip in-process exhaustive branch simulation (`--sim`) and execution plan verification during Step 1.
    #[arg(long)]
    pub no_sim: bool,

    /// Enable auto-heal mode in pre-commit workflow shell nodes (`LATTICE_PRE_COMMIT_FIX=1`).
    #[arg(long)]
    pub fix: bool,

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
    #[serde(skip_serializing_if = "Option::is_none")]
    sim_scenarios_run: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sim_deadlocked_scenarios: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan_waves: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreCommitFailedNodeJson {
    node_id: u64,
    label: String,
    error: String,
}

/// Tree-attested pre-commit receipt written to `<git-dir>/lattice-precommit-store/receipts/<tree_oid>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitReceipt {
    pub schema: String,
    pub tree_oid: String,
    pub workflow_path: String,
    pub workflow_revision: String,
    pub succeeded: bool,
    pub passed_nodes: Vec<String>,
    pub skipped_nodes: Vec<String>,
    pub timestamp_epoch_secs: u64,
}

#[derive(Debug, Serialize)]
struct PreCommitIncidentReport {
    schema: &'static str,
    tree_oid: String,
    staged_key: String,
    workflow_path: String,
    workflow_name: String,
    workflow_revision: String,
    run_id: u64,
    timestamp_epoch_secs: u64,
    failed_nodes: Vec<PreCommitFailedNodeJson>,
    replay_hint: String,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incident_path: Option<String>,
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

#[derive(Debug, Serialize)]
struct HygieneViolationJson {
    rule: String,
    path: String,
    line: usize,
    message: String,
}

#[derive(Debug, Serialize)]
struct PreCommitHygieneReport {
    schema: &'static str,
    status: &'static str,
    staged_count: usize,
    violations: Vec<HygieneViolationJson>,
}

#[derive(Debug, Serialize)]
struct PreCommitVerifyReceiptReport {
    schema: &'static str,
    verified: bool,
    tree_oid: String,
    receipt_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    passed_nodes: Vec<String>,
    skipped_nodes: Vec<String>,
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
    if let Some(subcommand) = &args.subcommand {
        return match subcommand {
            PreCommitSubcommand::Classify(sub) => run_classify(sub, args.repo.as_deref()),
            PreCommitSubcommand::Hygiene(sub) => run_hygiene(sub, args.repo.as_deref(), args.json),
            PreCommitSubcommand::VerifyReceipt(sub) => {
                run_verify_receipt(sub, args.repo.as_deref(), args.cache_dir.as_deref(), args.json)
            }
        };
    }

    let started = Instant::now();
    let repo_root = resolve_repo_root(args.repo.as_deref())?;

    if args.install {
        install_hook(&repo_root, args)?;
        return Ok(true);
    }

    let workflow_dirs = normalized_workflow_dirs(&args.workflow_dirs);
    let strict = !args.no_strict;
    let run_sim = !args.no_sim;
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
                    sim_scenarios_run: None,
                    sim_deadlocked_scenarios: None,
                    plan_waves: None,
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
                Ok(workflow) => evaluate_loaded_workflow(rel, &workflow, strict, run_sim),
                Err(error) => PreCommitFileReport {
                    rel_path: rel.clone(),
                    workflow_name: None,
                    workflow_revision: None,
                    passed: false,
                    fatal_count: 1,
                    warning_count: 0,
                    error: Some(error),
                    diagnostics: Vec::new(),
                    sim_scenarios_run: None,
                    sim_deadlocked_scenarios: None,
                    plan_waves: None,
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
        Some(execute_pre_commit_workflow(&repo_root, &wf_path, &staged_files, args, strict, run_sim).await?)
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

struct StagedIndexIdentity {
    tree_oid: String,
    staged_key: String,
}

fn compute_staged_index_identity(repo_root: &Path) -> Result<StagedIndexIdentity, String> {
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
    let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_owned();
    let staged_key = format!("{head}:{tree_oid}");
    Ok(StagedIndexIdentity { tree_oid, staged_key })
}

fn split_scope_paths(scope: &str) -> Vec<String> {
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for raw in scope.split(',') {
        let trimmed = raw.trim().trim_start_matches("./").trim_end_matches('/');
        if !trimmed.is_empty() {
            paths.insert(trimmed.to_owned());
        }
    }
    paths.into_iter().collect()
}

fn compute_subtree_digest(repo_root: &Path, paths: &[String]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["ls-files", "--stage", "-z", "--"]);
    for path in paths {
        cmd.arg(path);
    }
    let out = cmd
        .output()
        .map_err(|error| format!("failed to run git ls-files --stage -z: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files --stage -z failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit.subtree.v1\0");
    for path in paths {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(b"\x1f");
    hasher.update(&out.stdout);
    Ok(hasher.finalize().to_hex().to_string())
}

fn inject_pre_commit_shell_context(
    workflow: &mut Workflow,
    repo_root: &Path,
    staged_key: &str,
    fix_mode: bool,
) -> Result<(), String> {
    let repo_str = repo_root.display().to_string();
    let node_ids: Vec<_> = workflow.graph.nodes().map(|n| n.id).collect();
    let mut subtree_cache: HashMap<String, String> = HashMap::new();
    for node_id in node_ids {
        if let Some(NodeConfig::Shell {
            command,
            cwd,
            mut env,
            timeout_secs,
            pipe_stdin,
        }) = workflow.node_config(node_id).cloned()
        {
            let node_staged_key = match env.get(PRE_COMMIT_CACHE_SCOPE_ENV).cloned() {
                Some(scope) if !scope.trim().is_empty() => {
                    let scope_paths = split_scope_paths(&scope);
                    if scope_paths.is_empty() {
                        staged_key.to_owned()
                    } else {
                        let canonical_scope = scope_paths.join(",");
                        let digest = match subtree_cache.get(&canonical_scope) {
                            Some(cached) => cached.clone(),
                            None => {
                                let computed = compute_subtree_digest(repo_root, &scope_paths)?;
                                subtree_cache.insert(canonical_scope, computed.clone());
                                computed
                            }
                        };
                        format!("subtree:{digest}")
                    }
                }
                _ => staged_key.to_owned(),
            };
            env.insert(PRE_COMMIT_ACTIVE_ENV.to_owned(), "1".to_owned());
            env.insert(PRE_COMMIT_REPO_ENV.to_owned(), repo_str.clone());
            env.insert(PRE_COMMIT_STAGED_KEY_ENV.to_owned(), node_staged_key);
            if fix_mode {
                env.insert(PRE_COMMIT_FIX_ENV.to_owned(), "1".to_owned());
            }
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
    Ok(())
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create directory {}: {error}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("failed to serialize JSON for {}: {error}", path.display()))?;
    static ATOMIC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = ATOMIC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, &bytes)
        .map_err(|error| format!("failed to write {}: {error}", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .map_err(|error| format!("failed to rename {} to {}: {error}", tmp_path.display(), path.display()))?;
    Ok(())
}

async fn execute_pre_commit_workflow(
    repo_root: &Path,
    workflow_path: &Path,
    staged_files: &[String],
    args: &PreCommitCommandArgs,
    strict: bool,
    run_sim: bool,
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

    let check = evaluate_loaded_workflow(&rel_display, &workflow, strict, run_sim);
    if !check.passed {
        let detail = check
            .diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!("pre-commit workflow {rel_display} failed static validation: {detail}"));
    }

    // Compute workflow revision BEFORE injecting dynamic shell env so `verify-receipt` can
    // deterministically compare against the unmodified on-disk workflow file.
    let raw_workflow_revision = check.workflow_revision.unwrap_or_default();

    let staged_identity = compute_staged_index_identity(repo_root)?;
    inject_pre_commit_shell_context(&mut workflow, repo_root, &staged_identity.staged_key, args.fix)?;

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
    let authority_provider =
        LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(&workflow, run_id, local_roots.clone())?;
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
    let mut passed_nodes = Vec::new();
    let mut skipped_nodes = Vec::new();
    let mut failed_nodes = Vec::new();

    for step in &outcome.results {
        let label = workflow
            .graph
            .node(step.node_id)
            .map(|n| n.label.clone())
            .unwrap_or_else(|| format!("node-{}", step.node_id.0));
        match &step.status {
            NodeStatus::Completed { outputs, cached, .. } => {
                nodes_completed += 1;
                passed_nodes.push(label);
                if *cached {
                    cache_hits += 1;
                } else if !args.no_cache {
                    let _ = store.put_cache(&step.input_hash, outputs);
                }
            }
            NodeStatus::Skipped => {
                nodes_skipped += 1;
                skipped_nodes.push(label);
            }
            NodeStatus::Failed { error, .. } => {
                nodes_failed += 1;
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: step.node_id.0,
                    label,
                    error: error.clone(),
                });
            }
            NodeStatus::Pending | NodeStatus::Running => {
                nodes_failed += 1;
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: step.node_id.0,
                    label,
                    error: "node did not reach terminal state".to_owned(),
                });
            }
        }
    }

    let succeeded = nodes_failed == 0 && outcome.suspension.is_none();
    let now_secs = current_epoch_secs();
    let mut receipt_path_str = None;
    let mut incident_path_str = None;

    if succeeded {
        let receipt_path = cache_dir
            .join("receipts")
            .join(format!("{}.json", staged_identity.tree_oid));
        let receipt = PreCommitReceipt {
            schema: PRE_COMMIT_RECEIPT_SCHEMA.to_owned(),
            tree_oid: staged_identity.tree_oid,
            workflow_path: rel_display.clone(),
            workflow_revision: raw_workflow_revision,
            succeeded: true,
            passed_nodes,
            skipped_nodes,
            timestamp_epoch_secs: now_secs,
        };
        write_json_atomic(&receipt_path, &receipt)?;
        receipt_path_str = Some(receipt_path.display().to_string());
    } else {
        let incident_path = cache_dir.join("incidents").join("last-failure.json");
        let incident = PreCommitIncidentReport {
            schema: PRE_COMMIT_INCIDENT_SCHEMA,
            tree_oid: staged_identity.tree_oid,
            staged_key: staged_identity.staged_key,
            workflow_path: rel_display.clone(),
            workflow_name: workflow.meta.name.clone(),
            workflow_revision: raw_workflow_revision,
            run_id: run_id.0,
            timestamp_epoch_secs: now_secs,
            failed_nodes: failed_nodes.clone(),
            replay_hint: format!("lattice pre-commit --no-cache --workflow {rel_display}"),
        };
        write_json_atomic(&incident_path, &incident)?;
        incident_path_str = Some(incident_path.display().to_string());
    }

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
        receipt_path: receipt_path_str,
        incident_path: incident_path_str,
    })
}

fn evaluate_loaded_workflow(
    rel_path: &str,
    workflow: &crate::engine::workflow::Workflow,
    strict: bool,
    run_sim: bool,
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

    let mut sim_scenarios_run = None;
    let mut sim_deadlocked_scenarios = None;
    let mut plan_waves = None;

    if run_sim {
        let plan = explain_workflow_plan(workflow);
        plan_waves = Some(plan.waves.len());
        if plan.has_cycle {
            push_diag(
                DiagnosticSeverity::Fatal,
                "PlanCycle".to_owned(),
                "workflow execution plan detected a dependency cycle".to_owned(),
            );
        }

        let sim = simulate_workflow(
            workflow,
            SimulationMode::AllBranches {
                max_scenarios: DEFAULT_MAX_SCENARIOS,
            },
        );
        sim_scenarios_run = Some(sim.scenarios_run);
        sim_deadlocked_scenarios = Some(sim.deadlocked_scenarios);
        if sim.deadlocked_scenarios > 0 {
            let deadlocked_nodes: BTreeSet<String> = sim
                .scenarios
                .iter()
                .flat_map(|scenario| scenario.deadlocked_nodes.iter().cloned())
                .collect();
            let node_summary = if deadlocked_nodes.is_empty() {
                "unknown".to_owned()
            } else {
                deadlocked_nodes.into_iter().collect::<Vec<_>>().join(", ")
            };
            push_diag(
                DiagnosticSeverity::Fatal,
                "SimDeadlock".to_owned(),
                format!(
                    "exhaustive branch simulation found {} deadlocked scenario(s) out of {} (deadlocked nodes: {node_summary})",
                    sim.deadlocked_scenarios, sim.scenarios_run
                ),
            );
        }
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
        sim_scenarios_run,
        sim_deadlocked_scenarios,
        plan_waves,
    }
}

fn parse_key_value_arg<'a>(raw: &'a str, flag_name: &str) -> Result<(&'a str, &'a str), String> {
    let Some((key, value)) = raw.split_once('=') else {
        return Err(format!("invalid {flag_name} '{raw}': expected NAME=VALUE"));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(format!("invalid {flag_name} '{raw}': name must not be empty"));
    }
    Ok((key, value))
}

fn path_matches_classify_clause(path: &str, clause: &str) -> bool {
    let clause = clause.trim();
    if clause.is_empty() {
        return false;
    }
    if let Some((prefix, raw_suffix)) = clause.split_once(':') {
        let suffix = raw_suffix.strip_prefix('*').unwrap_or(raw_suffix);
        let prefix_ok = prefix.is_empty() || path.starts_with(prefix);
        let suffix_ok = suffix.is_empty() || path.ends_with(suffix);
        return prefix_ok && suffix_ok;
    }
    if let Some(suffix) = clause.strip_prefix('*') {
        return path.ends_with(suffix);
    }
    if clause.ends_with('/') {
        return path.starts_with(clause);
    }
    path == clause || path.starts_with(&format!("{clause}/"))
}

fn path_matches_classify_spec(path: &str, spec: &str) -> bool {
    spec.split(',').any(|clause| path_matches_classify_clause(path, clause))
}

fn run_classify(args: &PreCommitClassifyArgs, fallback_repo: Option<&Path>) -> Result<bool, String> {
    let repo_root = resolve_repo_root(args.repo.as_deref().or(fallback_repo))?;
    let staged_files = list_staged_files(&repo_root)?;

    let mut output = serde_json::Map::new();
    output.insert(
        "staged_count".to_owned(),
        serde_json::Value::Number(serde_json::Number::from(staged_files.len())),
    );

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
        let digest = compute_subtree_digest(&repo_root, &scope_paths)?;
        subtrees.insert(name.to_owned(), serde_json::Value::String(digest));
    }
    output.insert("subtrees".to_owned(), serde_json::Value::Object(subtrees));

    let text = serde_json::to_string(&serde_json::Value::Object(output))
        .map_err(|error| format!("failed to serialize classify JSON: {error}"))?;
    println!("{text}");
    Ok(true)
}

fn is_binary_extension(rel_path: &str) -> bool {
    const BINARY_EXTS: &[&str] = &[
        "png", "jpg", "jpeg", "webp", "gif", "ico", "pdf", "wasm", "gz", "zst", "zip", "xlsx",
        "tar", "xz", "bz2", "7z", "woff", "woff2", "ttf", "otf", "mp4", "mov", "exe", "dll", "so",
        "dylib", "a", "o", "rlib",
    ];
    Path::new(rel_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| BINARY_EXTS.iter().any(|b| ext.eq_ignore_ascii_case(b)))
}

fn is_excluded_path(rel_path: &str, exclude_paths: &[String]) -> bool {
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

fn read_staged_blob_bytes(repo_root: &Path, rel_path: &str) -> Result<Vec<u8>, String> {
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
    Ok(output.stdout)
}

fn compile_hygiene_regex(label: &str, pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|error| format!("invalid regex for '{label}': {error}"))
}

fn scan_hygiene_blob(
    rel_path: &str,
    text: &str,
    host_path_re: Option<&Regex>,
    pem_re: Option<&Regex>,
    akia_re: Option<&Regex>,
    ban_lock_ssh: bool,
    custom_regexes: &[(String, Regex)],
    violations: &mut Vec<HygieneViolationJson>,
) {
    let is_cargo_lock = rel_path == "Cargo.lock" || rel_path.ends_with("/Cargo.lock");
    let mut custom_matched_on_line = vec![false; custom_regexes.len()];

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if ban_lock_ssh && is_cargo_lock && (line.contains("ssh://") || line.contains("git@")) {
            violations.push(HygieneViolationJson {
                rule: "ban-lock-ssh".to_owned(),
                path: rel_path.to_owned(),
                line: line_no,
                message: "forbidden ssh:// or git@ dependency URL in Cargo.lock".to_owned(),
            });
        }
        if let Some(re) = pem_re
            && re.is_match(line)
        {
            violations.push(HygieneViolationJson {
                rule: "ban-secrets".to_owned(),
                path: rel_path.to_owned(),
                line: line_no,
                message: "forbidden PEM private-key marker".to_owned(),
            });
        }
        if let Some(re) = akia_re
            && re.is_match(line)
        {
            violations.push(HygieneViolationJson {
                rule: "ban-secrets".to_owned(),
                path: rel_path.to_owned(),
                line: line_no,
                message: "forbidden AWS AKIA access key marker".to_owned(),
            });
        }
        if let Some(re) = host_path_re
            && re.is_match(line)
        {
            violations.push(HygieneViolationJson {
                rule: "ban-host-paths".to_owned(),
                path: rel_path.to_owned(),
                line: line_no,
                message: "forbidden host user-directory absolute path literal".to_owned(),
            });
        }
        for (rule_idx, (label, re)) in custom_regexes.iter().enumerate() {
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

    for (rule_idx, (label, re)) in custom_regexes.iter().enumerate() {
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

fn parse_hunk_new_start(header: &str) -> Option<usize> {
    let plus_pos = header.find('+')?;
    let after_plus = &header[plus_pos + 1..];
    let num_end = after_plus
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(after_plus.len());
    after_plus[..num_end].parse::<usize>().ok()
}

fn scan_diff_ratchet(
    repo_root: &Path,
    prefix: &str,
    check_clippy: bool,
    check_unsafe: bool,
    clippy_re: &Regex,
    unsafe_re: &Regex,
    exclude_paths: &[String],
    violations: &mut Vec<HygieneViolationJson>,
) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--cached", "-U0", "--", prefix])
        .output()
        .map_err(|error| format!("failed to run git diff --cached for ratchet '{prefix}': {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff --cached -- {prefix} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let diff = String::from_utf8_lossy(&out.stdout);
    let mut current_file = String::new();
    let mut current_line = 0usize;

    for raw_line in diff.lines() {
        if let Some(path) = raw_line.strip_prefix("+++ b/") {
            current_file = path.to_owned();
            current_line = 0;
            continue;
        }
        if raw_line.starts_with("@@ ") {
            current_line = parse_hunk_new_start(raw_line).unwrap_or(1);
            continue;
        }
        if let Some(added) = raw_line.strip_prefix('+')
            && !raw_line.starts_with("+++")
        {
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
                    message: format!("new clippy allow suppression: {trimmed}"),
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
        }
    }
    Ok(())
}

fn run_hygiene(
    args: &PreCommitHygieneArgs,
    fallback_repo: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let repo_root = resolve_repo_root(args.repo.as_deref().or(fallback_repo))?;
    let staged_files = list_staged_files(&repo_root)?;

    let host_path_re = if args.ban_host_paths {
        Some(compile_hygiene_regex(
            "ban-host-paths",
            concat!("/", "home", "/[A-Za-z0-9._-]+|/", "Users", "/[A-Za-z0-9._-]+"),
        )?)
    } else {
        None
    };
    let pem_re = if args.ban_secrets {
        Some(compile_hygiene_regex(
            "ban-secrets:pem",
            concat!("-----BEGIN [A-Z0-9 ]*", "PRIVATE KEY-----"),
        )?)
    } else {
        None
    };
    let akia_re = if args.ban_secrets {
        Some(compile_hygiene_regex(
            "ban-secrets:akia",
            concat!("(?:^|[^A-Za-z0-9])", "AKIA", "[0-9A-Z]{16}(?:[^A-Za-z0-9]|$)"),
        )?)
    } else {
        None
    };

    let mut custom_regexes = Vec::with_capacity(args.ban_regex.len());
    for raw in &args.ban_regex {
        let (label, pattern) = parse_key_value_arg(raw, "--ban-regex")?;
        if pattern.is_empty() {
            return Err(format!("invalid --ban-regex '{raw}': regex pattern must not be empty"));
        }
        custom_regexes.push((label.to_owned(), compile_hygiene_regex(label, pattern)?));
    }

    let mut violations = Vec::new();
    let needs_blob_scan =
        args.ban_host_paths || args.ban_lock_ssh || args.ban_secrets || !custom_regexes.is_empty();

    if needs_blob_scan {
        for rel in &staged_files {
            if is_excluded_path(rel, &args.exclude_paths) || is_binary_extension(rel) {
                continue;
            }
            let bytes = read_staged_blob_bytes(&repo_root, rel)?;
            if bytes.contains(&0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            scan_hygiene_blob(
                rel,
                &text,
                host_path_re.as_ref(),
                pem_re.as_ref(),
                akia_re.as_ref(),
                args.ban_lock_ssh,
                &custom_regexes,
                &mut violations,
            );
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
        let clippy_re = compile_hygiene_regex("ratchet-allow-clippy", r"#!?\[allow\s*\(\s*clippy::")?;
        let unsafe_re = compile_hygiene_regex("ratchet-unsafe", r"\bunsafe\s*(\{|fn\b|impl\b)")?;
        for (prefix, (check_clippy, check_unsafe)) in &ratchet_prefixes {
            scan_diff_ratchet(
                &repo_root,
                prefix,
                *check_clippy,
                *check_unsafe,
                &clippy_re,
                &unsafe_re,
                &args.exclude_paths,
                &mut violations,
            )?;
        }
    }

    let passed = violations.is_empty();
    for violation in &violations {
        eprintln!(
            "lattice pre-commit hygiene [FAIL] {}:{} [{}]: {}",
            violation.path, violation.line, violation.rule, violation.message
        );
    }

    if as_json {
        let report = PreCommitHygieneReport {
            schema: PRE_COMMIT_HYGIENE_SCHEMA,
            status: if passed { "pass" } else { "fail" },
            staged_count: staged_files.len(),
            violations,
        };
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize hygiene JSON: {error}"))?;
        println!("{text}");
    } else if passed {
        println!(
            "lattice pre-commit hygiene: PASS ({} staged file(s))",
            staged_files.len()
        );
    }

    Ok(passed)
}

fn resolve_head_tree_oid(repo_root: &Path, explicit: Option<&str>) -> Result<String, String> {
    if let Some(tree) = explicit {
        let trimmed = tree.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
            || !trimmed.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err(format!("invalid --tree OID '{tree}'"));
        }
        return Ok(trimmed.to_owned());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "HEAD^{tree}"])
        .output()
        .map_err(|error| format!("failed to resolve HEAD^{{tree}}: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse HEAD^{{tree}} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn emit_verify_receipt_report(as_json: bool, report: &PreCommitVerifyReceiptReport) -> Result<(), String> {
    if as_json {
        let text = serde_json::to_string_pretty(report)
            .map_err(|error| format!("failed to serialize verify-receipt JSON: {error}"))?;
        println!("{text}");
        return Ok(());
    }
    if report.verified {
        println!(
            "lattice pre-commit verify-receipt: PASS (tree={}, age={}s, passed_nodes={})",
            report.tree_oid,
            report.age_secs.unwrap_or(0),
            report.passed_nodes.len()
        );
    } else {
        eprintln!(
            "lattice pre-commit verify-receipt: FAIL (tree={}): {}",
            report.tree_oid,
            report.reason.as_deref().unwrap_or("receipt verification failed")
        );
    }
    Ok(())
}

fn verify_receipt_failure(
    as_json: bool,
    tree_oid: String,
    receipt_path: &Path,
    age_secs: Option<u64>,
    passed_nodes: Vec<String>,
    skipped_nodes: Vec<String>,
    reason: String,
) -> Result<bool, String> {
    let report = PreCommitVerifyReceiptReport {
        schema: PRE_COMMIT_VERIFY_RECEIPT_SCHEMA,
        verified: false,
        tree_oid,
        receipt_path: receipt_path.display().to_string(),
        age_secs,
        reason: Some(reason),
        passed_nodes,
        skipped_nodes,
    };
    emit_verify_receipt_report(as_json, &report)?;
    Ok(false)
}

fn run_verify_receipt(
    args: &PreCommitVerifyReceiptArgs,
    fallback_repo: Option<&Path>,
    fallback_cache_dir: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let repo_root = resolve_repo_root(args.repo.as_deref().or(fallback_repo))?;
    let tree_oid = resolve_head_tree_oid(&repo_root, args.tree.as_deref())?;
    let cache_dir = resolve_pre_commit_cache_dir(&repo_root, args.cache_dir.as_deref().or(fallback_cache_dir))?;
    let receipt_path = cache_dir.join("receipts").join(format!("{tree_oid}.json"));

    if !receipt_path.is_file() {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            None,
            Vec::new(),
            Vec::new(),
            format!("receipt not found at {}", receipt_path.display()),
        );
    }

    let raw = match fs::read_to_string(&receipt_path) {
        Ok(text) => text,
        Err(error) => {
            return verify_receipt_failure(
                as_json,
                tree_oid,
                &receipt_path,
                None,
                Vec::new(),
                Vec::new(),
                format!("failed to read receipt: {error}"),
            );
        }
    };
    let receipt: PreCommitReceipt = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return verify_receipt_failure(
                as_json,
                tree_oid,
                &receipt_path,
                None,
                Vec::new(),
                Vec::new(),
                format!("invalid receipt JSON: {error}"),
            );
        }
    };

    if receipt.schema != PRE_COMMIT_RECEIPT_SCHEMA {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            format!("unexpected receipt schema '{}'", receipt.schema),
        );
    }
    if receipt.tree_oid != tree_oid {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            format!("receipt tree_oid '{}' does not match requested tree", receipt.tree_oid),
        );
    }
    if !receipt.succeeded {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            "receipt indicates pre-commit workflow did not succeed".to_owned(),
        );
    }

    let now_secs = current_epoch_secs();
    if receipt.timestamp_epoch_secs > now_secs.saturating_add(RECEIPT_FUTURE_SKEW_SECS) {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            "receipt timestamp is in the future".to_owned(),
        );
    }
    let age_secs = now_secs.saturating_sub(receipt.timestamp_epoch_secs);
    if age_secs > args.max_age_secs {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            format!("receipt expired: age {}s exceeds max_age_secs {}s", age_secs, args.max_age_secs),
        );
    }

    let wf_path = match &args.workflow {
        Some(explicit) if explicit.is_absolute() => explicit.clone(),
        Some(explicit) => repo_root.join(explicit),
        None if !receipt.workflow_path.trim().is_empty() => repo_root.join(&receipt.workflow_path),
        None => repo_root.join(DEFAULT_PRE_COMMIT_WORKFLOW),
    };
    let on_disk_wf = match load_workflow_from_nickel_file(&wf_path) {
        Ok(wf) => wf,
        Err(error) => {
            return verify_receipt_failure(
                as_json,
                tree_oid,
                &receipt_path,
                Some(age_secs),
                receipt.passed_nodes,
                receipt.skipped_nodes,
                format!("failed to load on-disk workflow {}: {error}", wf_path.display()),
            );
        }
    };
    let current_rev = workflow_revision(&on_disk_wf)
        .map(|rev| rev.content_hash.as_str().to_owned())
        .unwrap_or_default();
    if current_rev.is_empty() || current_rev != receipt.workflow_revision {
        return verify_receipt_failure(
            as_json,
            tree_oid,
            &receipt_path,
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            format!(
                "workflow_revision drift: receipt '{}' != on-disk '{}'",
                receipt.workflow_revision, current_rev
            ),
        );
    }

    for gate in &args.gates {
        if !receipt.passed_nodes.iter().any(|node| node == gate) {
            return verify_receipt_failure(
                as_json,
                tree_oid,
                &receipt_path,
                Some(age_secs),
                receipt.passed_nodes,
                receipt.skipped_nodes,
                format!("required gate '{gate}' not present in receipt passed_nodes"),
            );
        }
    }

    let report = PreCommitVerifyReceiptReport {
        schema: PRE_COMMIT_VERIFY_RECEIPT_SCHEMA,
        verified: true,
        tree_oid,
        receipt_path: receipt_path.display().to_string(),
        age_secs: Some(age_secs),
        reason: None,
        passed_nodes: receipt.passed_nodes,
        skipped_nodes: receipt.skipped_nodes,
    };
    emit_verify_receipt_report(as_json, &report)?;
    Ok(true)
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

    #[test]
    fn classify_spec_supports_prefix_suffix_glob_and_comma_clauses() {
        assert!(path_matches_classify_spec("workflows/pre-commit.ncl", "workflows/:.ncl"));
        assert!(!path_matches_classify_spec("workflows/README.md", "workflows/:.ncl"));
        assert!(path_matches_classify_spec("crates/core/src/lib.rs", "crates/core/src/:*.rs"));
        assert!(path_matches_classify_spec("src/lib.rs", "*.rs"));
        assert!(!path_matches_classify_spec("src/lib.toml", "*.rs"));
        assert!(path_matches_classify_spec("tools/guest/src/main.rs", "tools/guest/"));
        assert!(path_matches_classify_spec(
            "crates/sec/src/a.rs",
            "crates/core/src/sec:.rs,crates/sec/:.rs"
        ));
        assert!(path_matches_classify_spec(
            "crates/core/src/sec.rs",
            "crates/core/src/sec:.rs,crates/sec/:.rs"
        ));
        assert!(path_matches_classify_spec("src/pre_commit.rs", "src/pre_commit.rs"));
        assert!(!path_matches_classify_spec("src/pre_commit.rs.bak", "src/pre_commit.rs"));
    }

    #[test]
    fn split_scope_paths_normalizes_and_deduplicates() {
        assert_eq!(
            split_scope_paths(" ./crates/b/ , crates/a , crates/b "),
            vec!["crates/a".to_owned(), "crates/b".to_owned()]
        );
    }

    #[test]
    fn excluded_path_matches_file_and_directory_prefixes() {
        let excludes = vec!["tests/".to_owned(), "fixtures/legacy".to_owned()];
        assert!(is_excluded_path("tests/unit.rs", &excludes));
        assert!(is_excluded_path("fixtures/legacy", &excludes));
        assert!(is_excluded_path("fixtures/legacy/a.rs", &excludes));
        assert!(!is_excluded_path("fixtures/legacy_v2/a.rs", &excludes));
        assert!(!is_excluded_path("src/lib.rs", &excludes));
    }

    #[test]
    fn parse_hunk_new_start_handles_single_and_multi_line_hunks() {
        assert_eq!(parse_hunk_new_start("@@ -10,0 +42,3 @@ fn foo()"), Some(42));
        assert_eq!(parse_hunk_new_start("@@ -0,0 +1 @@"), Some(1));
        assert_eq!(parse_hunk_new_start("invalid"), None);
    }
}
