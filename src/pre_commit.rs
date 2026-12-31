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
use std::collections::HashSet;
use std::fs;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use clap::Parser as _;
use clap::Subcommand;
use parking_lot::RwLock;
use serde::Serialize;

use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;
use crate::pre_commit_cas::PRE_COMMIT_CAS_ENV;
use crate::pre_commit_cas::SharedPreCommitCas;
use crate::pre_commit_cas::resolve_repo_identity;
use crate::pre_commit_cas::resolve_shared_cas_dir;
use crate::pre_commit_cas::resolve_shared_cas_dir_with_env;
use crate::pre_commit_cas::run_cas_export;
use crate::pre_commit_cas::run_cas_import;
use crate::pre_commit_daemon::DaemonCache;
use crate::pre_commit_daemon::DaemonPreCommitRequest;
use crate::pre_commit_daemon::DaemonPreCommitResponse;
use crate::pre_commit_daemon::DaemonStaticFileKey;
use crate::pre_commit_daemon::PRE_COMMIT_DAEMON_SCHEMA;
use crate::pre_commit_daemon::daemon_client_read_timeout;
use crate::pre_commit_daemon::discover_daemon_socket;
use crate::pre_commit_daemon::parse_builtin_pre_commit_command;
use crate::pre_commit_daemon::run_pre_commit_daemon;
use crate::pre_commit_daemon::try_run_via_daemon;
use crate::pre_commit_fleet::run_pre_commit_fleet_sync;
use crate::pre_commit_fleet::run_pre_commit_mneme_ingest;
use crate::pre_commit_fleet::run_pre_commit_prelude;
use crate::pre_commit_mesh::BAO_CHUNK_BYTES;
use crate::pre_commit_mesh::LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_KEY_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_KEY_LEDGER_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_SIGNER_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_TRUST_ROOT_ENV;
use crate::pre_commit_mesh::LATTICE_MANTLE_FAILURE_INGEST_ENV;
use crate::pre_commit_mesh::LATTICE_TRUSTED_PUBKEYS_ENV;
use crate::pre_commit_mesh::ensure_dir_0700 as mesh_ensure_dir_0700;
use crate::pre_commit_mesh::write_bao_evidence_for_file_with_env;
use crate::pre_commit_remediation::RemediationViolation;
use crate::pre_commit_remediation::parse_node_violations;
use crate::pre_commit_remediation::write_mneme_lab_bundle;
use crate::pre_commit_semantic::evaluate_claim_fence_with_env;
use crate::pre_commit_semantic::evaluate_schema_diff_with_env;
use crate::pre_commit_semantic::run_claim_fence;
use crate::pre_commit_semantic::run_commit_msg_trailer;
use crate::pre_commit_semantic::run_impact_tests;
use crate::pre_commit_semantic::run_schema_diff;
use crate::pre_commit_shadow::PRE_COMMIT_REAL_REPO_ROOT_ENV;
use crate::pre_commit_shadow::StagedShadowWorktree;
use crate::shift_left::load_workflow_from_nickel_source;

mod classify;
mod git;
mod hygiene;
mod nickel;
mod receipt;
#[cfg(test)]
mod tests;
mod types;
mod workflow;

use classify::CapturedBuiltinOutput;
use classify::execute_builtin_pre_commit_in_process;
use classify::parse_key_value_arg;
use classify::run_classify;
use git::INDEX_MATERIALIZE_PATTERNS;
use git::install_hook;
use git::list_indexed_ncl_files_with_env;
use git::list_staged_blob_files_with_env;
use git::list_staged_classify_files_with_env;
use git::load_workflow_from_tree;
use git::materialize_patterns_with_git_env;
use git::materialize_staged_nickel_index_with_env;
pub use git::merge_hook_content;
use git::parse_nul_paths;
use git::posix_shell_quote;
use git::read_staged_blob_with_env;
use git::resolve_repo_root;
use git::resolve_repo_root_with_env;
use hygiene::execute_hygiene_captured;
use hygiene::run_hygiene;
use nickel::execute_nickel_check_captured;
use nickel::is_helper_module_path;
use nickel::is_invalid_fixture_path;
use nickel::is_nickel_file;
use nickel::matching_workflow_dir;
use nickel::normalized_workflow_dirs;
use nickel::run_nickel_check;
use nickel::source_needs_filesystem_context;
pub use receipt::compute_proof_attest_blake3;
use receipt::run_cas_pull_command;
use receipt::run_cas_share_command;
use receipt::run_proof_attest;
use receipt::run_verify_receipt;
pub use types::*;
use workflow::evaluate_loaded_workflow;
use workflow::execute_pre_commit_workflow;
use workflow::load_snapshot_workflow;
use workflow::reject_operation_pack_in_pre_commit;
use workflow::workflow_contains_operation_pack;
use workflow::workflow_source_uses_operation_pack;

const HOOK_BEGIN_MARKER: &str = "# BEGIN LATTICE-PRE-COMMIT-HOOK";
const HOOK_END_MARKER: &str = "# END LATTICE-PRE-COMMIT-HOOK";
const DEFAULT_PRE_COMMIT_WORKFLOW: &str = "workflows/pre-commit.ncl";
const PRE_COMMIT_ACTIVE_ENV: &str = "LATTICE_PRE_COMMIT_ACTIVE";
const PRE_COMMIT_REPO_ENV: &str = "LATTICE_PRE_COMMIT_REPO";
const PRE_COMMIT_STAGED_KEY_ENV: &str = "LATTICE_STAGED_KEY";
const PRE_COMMIT_CACHE_SCOPE_ENV: &str = "LATTICE_CACHE_SCOPE";
const PRE_COMMIT_FIX_ENV: &str = "LATTICE_PRE_COMMIT_FIX";
const PRE_COMMIT_INDEX_ONLY_ENV: &str = "LATTICE_INDEX_ONLY";
const MAX_PRE_COMMIT_CACHE_ENTRIES: usize = 4_096;
const DEFAULT_RECEIPT_MAX_AGE_SECS: u64 = 900;
const RECEIPT_FUTURE_SKEW_SECS: u64 = 60;
const GIT_ENV_KEYS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
];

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

struct PreCommitPassOutcome {
    file_reports: Vec<PreCommitFileReport>,
    workflow_run: Option<PreCommitWorkflowRunReport>,
    static_failed_count: usize,
    restaged_during_fix: bool,
    daemon_cache_hit: bool,
}

const CALLER_PASSTHROUGH_ENV_KEYS: &[&str] = &[
    "HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "PKG_CONFIG_PATH",
    "LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "RUSTUP_TOOLCHAIN",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "CARGO_INCREMENTAL",
    "RUSTC_WRAPPER",
    "KILN_MANTLE_RUST_CACHE_SOCKET",
    "KILN_MANTLE_STORE",
    "KILN_MANTLE_STATE",
    "KILN_MANTLE_STORE_PREFIX",
    "MANTLE_RUST_CACHE_POLICY",
    "MANTLE_RUSTC_MANIFEST",
    "MANTLE_RUSTC_MANIFEST_DIR",
    "MANTLE_RUST_CACHE_SOCKET",
    "LATTICE_RUST_CACHE",
    "LATTICE_NO_RUST_CACHE",
    "LATTICE_NO_MANTLE_CAS",
    "LATTICE_MANTLE_CAS",
    LATTICE_MANTLE_FAILURE_INGEST_ENV,
    LATTICE_TRUSTED_PUBKEYS_ENV,
    "LATTICE_ASPEN_SIGN",
    LATTICE_ASPEN_KEY_ENV,
    LATTICE_ASPEN_KEY_LEDGER_ENV,
    LATTICE_ASPEN_TRUST_ROOT_ENV,
    LATTICE_ASPEN_SIGNER_ENV,
    LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV,
    "LATTICE_SIGN_RECEIPTS",
    "MNEME_VAULT",
    "LATTICE_NO_SHARED_CAS",
    PRE_COMMIT_CAS_ENV,
    "LATTICE_MNEME_INGEST",
    "KILN_CLAIM_SCOPES",
    "KILN_SESSION_ID",
    "CARGO_TARGET_DIR",
];

const CALLER_PRESERVE_EMPTY_ENV_KEYS: &[&str] = &["RUSTC_WRAPPER"];

fn daemon_scrub_env_keys() -> Vec<String> {
    let mut keys: Vec<String> =
        CALLER_PASSTHROUGH_ENV_KEYS.iter().filter(|&&k| k != "HOME").map(|&k| k.to_owned()).collect();
    for git_key in GIT_ENV_KEYS {
        keys.push(git_key.to_owned());
    }
    keys
}

fn absolutize_colon_paths(raw: &str, base_dir: &Path) -> String {
    raw.split(':')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let p = PathBuf::from(part);
            let abs = if p.is_absolute() { p } else { base_dir.join(p) };
            abs.display().to_string()
        })
        .collect::<Vec<_>>()
        .join(":")
}

fn collect_caller_env(repo_root: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in [
        "PATH",
        "HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "PKG_CONFIG_PATH",
        "LIBRARY_PATH",
        "LD_LIBRARY_PATH",
        "RUSTUP_TOOLCHAIN",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "CARGO_INCREMENTAL",
        "KILN_MANTLE_RUST_CACHE_SOCKET",
        "KILN_MANTLE_STORE",
        "KILN_MANTLE_STATE",
        "KILN_MANTLE_STORE_PREFIX",
        "MANTLE_RUST_CACHE_POLICY",
        "MANTLE_RUSTC_MANIFEST",
        "MANTLE_RUSTC_MANIFEST_DIR",
        "MANTLE_RUST_CACHE_SOCKET",
        "LATTICE_RUST_CACHE",
        "LATTICE_NO_RUST_CACHE",
        "LATTICE_NO_MANTLE_CAS",
        "LATTICE_MANTLE_CAS",
        LATTICE_MANTLE_FAILURE_INGEST_ENV,
        LATTICE_TRUSTED_PUBKEYS_ENV,
        "LATTICE_ASPEN_SIGN",
        LATTICE_ASPEN_KEY_ENV,
        LATTICE_ASPEN_KEY_LEDGER_ENV,
        LATTICE_ASPEN_TRUST_ROOT_ENV,
        LATTICE_ASPEN_SIGNER_ENV,
        LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV,
        "LATTICE_SIGN_RECEIPTS",
        "MNEME_VAULT",
        "LATTICE_NO_SHARED_CAS",
        PRE_COMMIT_CAS_ENV,
        "LATTICE_MNEME_INGEST",
        "KILN_CLAIM_SCOPES",
        "KILN_SESSION_ID",
        PRE_COMMIT_ACTIVE_ENV,
    ] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    for key in CALLER_PRESERVE_EMPTY_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            env.insert((*key).to_owned(), val);
        }
    }
    if let Ok(val) = std::env::var("CARGO_TARGET_DIR")
        && !val.is_empty()
    {
        let p = PathBuf::from(&val);
        let abs = if p.is_absolute() { p } else { repo_root.join(p) };
        env.insert("CARGO_TARGET_DIR".to_owned(), abs.display().to_string());
    }
    let cwd_base = std::env::current_dir().unwrap_or_else(|_| repo_root.to_path_buf());
    for git_key in GIT_ENV_KEYS {
        if let Ok(val) = std::env::var(git_key)
            && !val.is_empty()
        {
            let resolved = if git_key == "GIT_ALTERNATE_OBJECT_DIRECTORIES" {
                absolutize_colon_paths(&val, &cwd_base)
            } else {
                let p = PathBuf::from(&val);
                let abs = if p.is_absolute() { p } else { cwd_base.join(p) };
                abs.display().to_string()
            };
            if !resolved.is_empty() {
                env.insert(git_key.to_owned(), resolved);
            }
        }
    }
    env
}

fn collect_process_git_env() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in GIT_ENV_KEYS {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            out.insert(key.to_owned(), val);
        }
    }
    out
}

fn extract_git_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in GIT_ENV_KEYS {
        if let Some(val) = env.get(key).filter(|v| !v.is_empty()) {
            out.insert(key.to_owned(), val.clone());
        }
    }
    out
}

fn apply_git_env(cmd: &mut Command, git_env: &BTreeMap<String, String>) {
    for key in GIT_ENV_KEYS {
        cmd.env_remove(key);
    }
    for (k, v) in git_env {
        cmd.env(k, v);
    }
}

/// Handle a single `lattice-guardd` RPC request inside the resident daemon.
pub async fn handle_daemon_pre_commit_request(
    req: DaemonPreCommitRequest,
    daemon_cache: Arc<RwLock<DaemonCache>>,
) -> DaemonPreCommitResponse {
    let args = PreCommitCommandArgs {
        subcommand: None,
        repo: Some(req.repo_root.clone()),
        workflow_dirs: req.workflow_dirs,
        workflow: req.workflow,
        no_run_workflow: req.no_run_workflow,
        no_sim: req.no_sim,
        fix: req.fix,
        cache_dir: req.cache_dir,
        no_cache: req.no_cache,
        staged_sandbox: req.staged_sandbox,
        daemon_socket: None,
        no_daemon: true,
        shared_cas: req.shared_cas,
        no_shared_cas: req.no_shared_cas,
        jobs: req.jobs,
        no_strict: req.no_strict,
        install: false,
        json: true,
    };

    match run_pre_commit_report(&req.repo_root, &args, &req.caller_env, Some(&daemon_cache), true).await {
        Ok((passed, report)) => {
            let cache_hit = report.daemon_cache_hit.unwrap_or(false);
            DaemonPreCommitResponse {
                schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                ok: true,
                passed,
                report: Some(report),
                error: None,
                daemon_cache_hit: cache_hit,
            }
        }
        Err(error) => DaemonPreCommitResponse {
            schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
            ok: false,
            passed: false,
            report: None,
            error: Some(error),
            daemon_cache_hit: false,
        },
    }
}

async fn run_pre_commit_inner(args: &PreCommitCommandArgs) -> Result<bool, String> {
    if let Some(subcommand) = &args.subcommand {
        return match subcommand {
            PreCommitSubcommand::Classify(sub) => run_classify(sub, args.repo.as_deref()),
            PreCommitSubcommand::Hygiene(sub) => run_hygiene(sub, args.repo.as_deref(), args.json),
            PreCommitSubcommand::VerifyReceipt(sub) => run_verify_receipt(
                sub,
                args.repo.as_deref(),
                args.cache_dir.as_deref(),
                args.workflow.as_deref(),
                args.shared_cas.as_deref(),
                args.no_shared_cas,
                args.json,
            ),
            PreCommitSubcommand::NickelCheck(sub) => run_nickel_check(sub, args.repo.as_deref(), args.json),
            PreCommitSubcommand::Daemon(sub) => run_pre_commit_daemon(sub).await,
            PreCommitSubcommand::Prelude(sub) => {
                let mut forwarded = sub.clone();
                forwarded.json = forwarded.json || args.json;
                run_pre_commit_prelude(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::FleetSync(sub) => {
                let mut forwarded = sub.clone();
                forwarded.json = forwarded.json || args.json;
                run_pre_commit_fleet_sync(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::SchemaDiff(sub) => {
                let mut forwarded = sub.clone();
                if forwarded.repo.is_none() {
                    forwarded.repo = args.repo.clone();
                }
                forwarded.json = forwarded.json || args.json;
                run_schema_diff(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::ClaimFence(sub) => {
                let mut forwarded = sub.clone();
                if forwarded.repo.is_none() {
                    forwarded.repo = args.repo.clone();
                }
                forwarded.json = forwarded.json || args.json;
                run_claim_fence(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::CommitMsg(sub) => {
                let mut forwarded = sub.clone();
                if forwarded.repo.is_none() {
                    forwarded.repo = args.repo.clone();
                }
                if forwarded.cache_dir.is_none() {
                    forwarded.cache_dir = args.cache_dir.clone();
                }
                if forwarded.shared_cas.is_none() && !args.no_shared_cas {
                    forwarded.shared_cas = resolve_shared_cas_dir(args.shared_cas.as_deref(), false, None);
                }
                run_commit_msg_trailer(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::ImpactTests(sub) => {
                let mut forwarded = sub.clone();
                if forwarded.repo.is_none() {
                    forwarded.repo = args.repo.clone();
                }
                forwarded.json = forwarded.json || args.json;
                run_impact_tests(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::MnemeIngest(sub) => {
                let mut forwarded = sub.clone();
                if forwarded.repo.is_none() {
                    forwarded.repo = args.repo.clone();
                }
                if forwarded.store.is_none() {
                    forwarded.store = args.cache_dir.clone();
                }
                forwarded.json = forwarded.json || args.json;
                run_pre_commit_mneme_ingest(&forwarded).map(|code| code == 0).map_err(|err| err.to_string())
            }
            PreCommitSubcommand::CasExport(sub) => run_cas_export(sub, args.shared_cas.as_deref(), args.json),
            PreCommitSubcommand::CasImport(sub) => run_cas_import(sub, args.shared_cas.as_deref(), args.json),
            PreCommitSubcommand::CasShare(sub) => run_cas_share_command(sub, args.shared_cas.as_deref(), args.json),
            PreCommitSubcommand::CasPull(sub) => run_cas_pull_command(sub, args.shared_cas.as_deref(), args.json),
            PreCommitSubcommand::ProofAttest(sub) => run_proof_attest(
                sub,
                args.repo.as_deref(),
                args.cache_dir.as_deref(),
                args.workflow.as_deref(),
                args.shared_cas.as_deref(),
                args.no_shared_cas,
                args.json,
            ),
        };
    }

    let repo_root = resolve_repo_root(args.repo.as_deref())?;

    if args.install {
        install_hook(&repo_root, args)?;
        return Ok(true);
    }

    let caller_env = collect_caller_env(&repo_root);
    let recursion_active = caller_env.get(PRE_COMMIT_ACTIVE_ENV).is_some_and(|v| !v.is_empty());

    // Auto-discover resident `lattice-guardd` daemon unless `--no-daemon` or recursion is active.
    if !args.no_daemon
        && !recursion_active
        && let Some(socket_path) = discover_daemon_socket(args.daemon_socket.as_deref(), args.no_daemon)
    {
        let req = DaemonPreCommitRequest {
            schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
            repo_root: repo_root.clone(),
            workflow_dirs: args.workflow_dirs.clone(),
            workflow: args.workflow.clone(),
            no_run_workflow: args.no_run_workflow,
            no_sim: args.no_sim,
            fix: args.fix,
            cache_dir: args.cache_dir.clone(),
            no_cache: args.no_cache,
            jobs: args.jobs,
            no_strict: args.no_strict,
            staged_sandbox: args.staged_sandbox,
            shared_cas: args.shared_cas.clone(),
            no_shared_cas: args.no_shared_cas,
            caller_env: caller_env.clone(),
        };
        if let Ok(resp) = try_run_via_daemon(&socket_path, &req, daemon_client_read_timeout(args.no_run_workflow)).await
        {
            if resp.ok {
                let mut report =
                    resp.report.ok_or_else(|| "lattice-guardd returned ok response without report".to_owned())?;
                report.used_daemon = true;
                emit_report(args.json, &report)?;
                return Ok(resp.passed);
            }
            return Err(resp.error.unwrap_or_else(|| "lattice-guardd reported an unspecified error".to_owned()));
        }
    }

    let (passed, report) = run_pre_commit_report(&repo_root, args, &caller_env, None, false).await?;
    emit_report(args.json, &report)?;
    Ok(passed)
}

struct PreCommitExecContext<'a> {
    repo_root: &'a Path,
    workflow_dirs: &'a [String],
    args: &'a PreCommitCommandArgs,
    strict: bool,
    run_sim: bool,
    fix_mode: bool,
    caller_env: &'a BTreeMap<String, String>,
    daemon_cache: Option<&'a Arc<RwLock<DaemonCache>>>,
}

async fn run_pre_commit_report(
    repo_root: &Path,
    args: &PreCommitCommandArgs,
    caller_env: &BTreeMap<String, String>,
    daemon_cache: Option<&Arc<RwLock<DaemonCache>>>,
    used_daemon: bool,
) -> Result<(bool, PreCommitReport), String> {
    let started = Instant::now();
    let workflow_dirs = normalized_workflow_dirs(&args.workflow_dirs);
    let strict = !args.no_strict;
    let run_sim = !args.no_sim;

    let mut pass = run_pre_commit_pass(&PreCommitExecContext {
        repo_root,
        workflow_dirs: &workflow_dirs,
        args,
        strict,
        run_sim,
        fix_mode: args.fix,
        caller_env,
        daemon_cache,
    })
    .await?;
    if args.fix && pass.restaged_during_fix {
        // Fixer mutated the staged index (T_old -> T_new). Re-run Step 1 + Step 2 cleanly
        // with fix=false against the new staged index so only verified T_new receives a receipt.
        pass = run_pre_commit_pass(&PreCommitExecContext {
            repo_root,
            workflow_dirs: &workflow_dirs,
            args,
            strict,
            run_sim,
            fix_mode: false,
            caller_env,
            daemon_cache,
        })
        .await?;
    }

    let workflow_failed = pass.workflow_run.as_ref().is_some_and(|run| !run.succeeded);
    let failed_count = pass.static_failed_count + usize::from(workflow_failed);
    let elapsed_ms = elapsed_millis(started);
    let report = PreCommitReport {
        schema: PRE_COMMIT_SCHEMA.to_owned(),
        mode: "pre-commit".to_owned(),
        repo: repo_root.display().to_string(),
        status: if failed_count == 0 {
            "pass".to_owned()
        } else {
            "fail".to_owned()
        },
        strict,
        used_daemon,
        daemon_cache_hit: used_daemon.then_some(pass.daemon_cache_hit),
        files_checked: pass.file_reports.len(),
        failed_count,
        elapsed_ms,
        files: pass.file_reports,
        workflow_run: pass.workflow_run,
    };
    Ok((failed_count == 0, report))
}

async fn run_pre_commit_pass(ctx: &PreCommitExecContext<'_>) -> Result<PreCommitPassOutcome, String> {
    let PreCommitExecContext {
        repo_root,
        workflow_dirs,
        args,
        strict,
        run_sim,
        fix_mode: _,
        caller_env,
        daemon_cache,
    } = *ctx;
    let git_env = extract_git_env(caller_env);
    let staged_files = list_staged_blob_files_with_env(repo_root, &git_env)?;

    let mut target_workflows: BTreeSet<String> = BTreeSet::new();
    let mut staged_helpers: BTreeSet<String> = BTreeSet::new();
    let mut fanout_dirs: BTreeSet<String> = BTreeSet::new();

    for rel in &staged_files {
        if !is_nickel_file(rel) || is_invalid_fixture_path(rel) {
            continue;
        }
        if let Some(matched_dir) = matching_workflow_dir(rel, workflow_dirs) {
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
        for tracked in list_indexed_ncl_files_with_env(repo_root, &git_env)? {
            if is_invalid_fixture_path(&tracked) || is_helper_module_path(&tracked) {
                continue;
            }
            if let Some(dir) = matching_workflow_dir(&tracked, workflow_dirs)
                && fanout_dirs.contains(dir)
            {
                target_workflows.insert(tracked);
            }
        }
    }

    let mut file_reports: Vec<PreCommitFileReport> = Vec::new();
    let mut any_daemon_cache_hit = false;

    if !target_workflows.is_empty() || !staged_helpers.is_empty() {
        let mut staged_sources: Vec<(String, String)> = Vec::with_capacity(target_workflows.len());
        let mut needs_index_snapshot = !staged_helpers.is_empty();
        for rel in &target_workflows {
            let Some(src) = read_staged_blob_with_env(repo_root, rel, &git_env)? else {
                return Err(format!("staged workflow {rel} is not valid UTF-8"));
            };
            if source_needs_filesystem_context(&src) {
                needs_index_snapshot = true;
            }
            staged_sources.push((rel.clone(), src));
        }

        // Materialize ONLY index-tracked `.ncl`/`.md`/`.json`/`.toml`/`.yaml` blobs into a temp
        // directory when relative Nickel `import`s or Markdown agent prompt files are referenced.
        let snapshot_dir = if needs_index_snapshot {
            Some(materialize_staged_nickel_index_with_env(repo_root, &git_env)?)
        } else {
            None
        };

        // Typecheck any staged helper/prelude library module first (record contracts like
        // `Workflow = { meta | Meta, ... }` are intentionally abstract until imported by a
        // concrete workflow, so `typecheck_file` validates syntax/types without falsely failing
        // on missing concrete contract fields).
        for helper_rel in &staged_helpers {
            let check_res: Result<(), String> = match snapshot_dir.as_ref() {
                Some(dir) => crate::nickel::typecheck_file(&dir.path().join(helper_rel), Some(dir.path())),
                None => Err("missing staged Nickel snapshot for helper validation".to_owned()),
            };
            if let Err(err) = check_res {
                file_reports.push(PreCommitFileReport {
                    rel_path: helper_rel.clone(),
                    workflow_name: None,
                    workflow_revision: None,
                    passed: false,
                    fatal_count: 1,
                    warning_count: 0,
                    error: Some(format!("helper Nickel typecheck failed: {err}")),
                    diagnostics: Vec::new(),
                    sim_scenarios_run: None,
                    sim_deadlocked_scenarios: None,
                    plan_waves: None,
                });
            }
        }

        for (rel, src) in &staged_sources {
            let uses_fs_context = source_needs_filesystem_context(src) || !staged_helpers.is_empty();
            let cache_key = if daemon_cache.is_some() && !uses_fs_context {
                Some(DaemonStaticFileKey {
                    rel_path: rel.clone(),
                    source_digest: blake3::hash(src.as_bytes()).to_hex().to_string(),
                    strict,
                    run_sim,
                })
            } else {
                None
            };
            if let (Some(cache), Some(key)) = (daemon_cache, cache_key.as_ref())
                && let Some(cached_report) = cache.read().get_static_file(key)
            {
                any_daemon_cache_hit = true;
                file_reports.push(cached_report);
                continue;
            }

            let workflow_result = match snapshot_dir.as_ref() {
                Some(dir) if uses_fs_context => load_snapshot_workflow(repo_root, &dir.path().join(rel), rel),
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
            if let (Some(cache), Some(key)) = (daemon_cache, cache_key) {
                cache.write().put_static_file(key, report.clone());
            }
            file_reports.push(report);
        }
    }

    let static_failed_count = file_reports.iter().filter(|r| !r.passed).count();
    if static_failed_count > 0 {
        if let Ok(cache_dir) = resolve_pre_commit_cache_dir_with_env(repo_root, args.cache_dir.as_deref(), &git_env) {
            let shared_cas =
                resolve_shared_cas_dir_with_env(args.shared_cas.as_deref(), args.no_shared_cas, caller_env).map(
                    |dir| {
                        let repo_id = resolve_repo_identity(repo_root, &git_env);
                        SharedPreCommitCas::for_repo_and_env(dir, repo_id, caller_env)
                    },
                );
            let staged_identity = compute_staged_index_identity_with_env(repo_root, &git_env).ok();
            let (tree_oid, staged_key) = match staged_identity {
                Some(id) => {
                    remove_stale_receipt(&cache_dir, shared_cas.as_ref(), &id.tree_oid, None, None);
                    (id.tree_oid, id.staged_key)
                }
                None => ("unknown".to_owned(), "unknown".to_owned()),
            };
            let mut failed_nodes = Vec::new();
            let mut primary_path = DEFAULT_PRE_COMMIT_WORKFLOW.to_owned();
            for (idx, file) in file_reports.iter().filter(|r| !r.passed).enumerate() {
                if idx == 0 {
                    primary_path = file.rel_path.clone();
                }
                let mut parts = Vec::with_capacity(file.diagnostics.len().saturating_add(1));
                if let Some(err) = &file.error {
                    parts.push(err.clone());
                }
                for diag in &file.diagnostics {
                    if diag.severity == "fatal" {
                        parts.push(format!("[{}] {}", diag.code, diag.message));
                    }
                }
                let detail = if parts.is_empty() {
                    "static workflow validation failed".to_owned()
                } else {
                    parts.join("; ")
                };
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: 0,
                    label: format!("step1:{}", file.rel_path),
                    error: detail,
                });
            }
            if let Err(incident_err) = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
                tree_oid,
                staged_key,
                workflow_path: primary_path,
                workflow_name: "step1-static-validation".to_owned(),
                workflow_revision: String::new(),
                run_id: 0,
                failed_nodes,
                violations: Vec::new(),
                raw_logs: None,
                replay_hint: "lattice pre-commit --no-run-workflow --json".to_owned(),
            }) {
                tracing::warn!(error = %incident_err, "failed to persist step1 pre-commit failure incident");
            }
        }
        return Ok(PreCommitPassOutcome {
            file_reports,
            workflow_run: None,
            static_failed_count,
            restaged_during_fix: false,
            daemon_cache_hit: any_daemon_cache_hit,
        });
    }

    let recursion_active = caller_env.get(PRE_COMMIT_ACTIVE_ENV).is_some_and(|v| !v.is_empty());

    // Step 2: Execute the repository's declarative pre-commit workflow DAG (explicit `--workflow`
    // or auto-discovered `workflows/pre-commit.ncl`) if static checks passed and recursion guard
    // is not active.
    let (workflow_run, restaged_during_fix, step2_cache_hit) = if !args.no_run_workflow
        && !recursion_active
        && let Some(wf_target) =
            resolve_pre_commit_workflow_target_with_env(repo_root, args.workflow.as_deref(), &git_env)?
    {
        let (run, restaged, hit) = execute_pre_commit_workflow(ctx, &wf_target, &staged_files, &git_env).await?;
        (Some(run), restaged, hit)
    } else {
        (None, false, false)
    };

    Ok(PreCommitPassOutcome {
        file_reports,
        workflow_run,
        static_failed_count: 0,
        restaged_during_fix,
        daemon_cache_hit: any_daemon_cache_hit || step2_cache_hit,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorkflowTarget {
    RepoRelative(String),
    External(PathBuf),
}

impl WorkflowTarget {
    fn display_path(&self) -> String {
        match self {
            Self::RepoRelative(rel) => rel.clone(),
            Self::External(abs) => abs.display().to_string(),
        }
    }
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.is_absolute() {
                    out.push(Component::ParentDir);
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_to_posix_string(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            Component::Prefix(_) | Component::RootDir | Component::CurDir | Component::ParentDir => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn classify_workflow_target(repo_root: &Path, explicit: Option<&Path>) -> WorkflowTarget {
    let Some(raw) = explicit else {
        return WorkflowTarget::RepoRelative(DEFAULT_PRE_COMMIT_WORKFLOW.to_owned());
    };
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        repo_root.join(raw)
    };
    let abs = normalize_lexical_path(&joined);
    let norm_root = normalize_lexical_path(repo_root);
    if let Ok(rel) = abs.strip_prefix(&norm_root) {
        let rel_str = path_to_posix_string(rel);
        if !rel_str.is_empty() {
            return WorkflowTarget::RepoRelative(rel_str);
        }
    }
    if let (Ok(canon_root), Ok(canon_abs)) = (fs::canonicalize(repo_root), fs::canonicalize(&abs))
        && let Ok(rel) = canon_abs.strip_prefix(&canon_root)
    {
        let rel_str = path_to_posix_string(rel);
        if !rel_str.is_empty() {
            return WorkflowTarget::RepoRelative(rel_str);
        }
    }
    WorkflowTarget::External(abs)
}

fn is_tracked_in_index_with_env(
    repo_root: &Path,
    rel_path: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<bool, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["ls-files", "--error-unmatch", "--", rel_path]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd
        .output()
        .map_err(|error| format!("failed to check git index tracking for {rel_path}: {error}"))?;
    Ok(output.status.success())
}

fn resolve_pre_commit_workflow_target_with_env(
    repo_root: &Path,
    explicit: Option<&Path>,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<WorkflowTarget>, String> {
    if let Some(path) = explicit {
        let target = classify_workflow_target(repo_root, Some(path));
        let exists = match &target {
            WorkflowTarget::RepoRelative(rel) => {
                repo_root.join(rel).is_file() || is_tracked_in_index_with_env(repo_root, rel, git_env)?
            }
            WorkflowTarget::External(abs) => abs.is_file(),
        };
        if !exists {
            return Err(format!("pre-commit workflow not found: {}", target.display_path()));
        }
        return Ok(Some(target));
    }
    let default_rel = DEFAULT_PRE_COMMIT_WORKFLOW;
    if repo_root.join(default_rel).is_file() || is_tracked_in_index_with_env(repo_root, default_rel, git_env)? {
        Ok(Some(WorkflowTarget::RepoRelative(default_rel.to_owned())))
    } else {
        Ok(None)
    }
}

fn resolve_pre_commit_cache_dir(repo_root: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
    let git_env = collect_process_git_env();
    resolve_pre_commit_cache_dir_with_env(repo_root, explicit, &git_env)
}

fn resolve_pre_commit_cache_dir_with_env(
    repo_root: &Path,
    explicit: Option<&Path>,
    git_env: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            repo_root.join(dir)
        });
    }
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["rev-parse", "--git-path", "lattice-precommit-store"]);
    apply_git_env(&mut cmd, git_env);
    let out = cmd.output().map_err(|error| format!("failed to resolve git pre-commit cache dir: {error}"))?;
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

fn compute_staged_index_identity_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<StagedIndexIdentity, String> {
    let mut head_cmd = Command::new("git");
    head_cmd.arg("-C").arg(repo_root).args(["rev-parse", "--verify", "-q", "HEAD"]);
    apply_git_env(&mut head_cmd, git_env);
    let head_out = head_cmd.output().map_err(|error| format!("failed to query git HEAD: {error}"))?;
    let head = if head_out.status.success() {
        String::from_utf8_lossy(&head_out.stdout).trim().to_owned()
    } else {
        "unborn".to_owned()
    };
    let mut tree_cmd = Command::new("git");
    tree_cmd.arg("-C").arg(repo_root).arg("write-tree");
    apply_git_env(&mut tree_cmd, git_env);
    let tree_out = tree_cmd
        .output()
        .map_err(|error| format!("failed to compute git write-tree for staged index: {error}"))?;
    if !tree_out.status.success() {
        return Err(format!("git write-tree failed: {}", String::from_utf8_lossy(&tree_out.stderr).trim()));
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

fn compute_subtree_digest_with_env(
    repo_root: &Path,
    paths: &[String],
    git_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["ls-files", "--stage", "-z", "--"]);
    for path in paths {
        cmd.arg(path);
    }
    apply_git_env(&mut cmd, git_env);
    let out = cmd.output().map_err(|error| format!("failed to run git ls-files --stage -z: {error}"))?;
    if !out.status.success() {
        return Err(format!("git ls-files --stage -z failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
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

fn check_worktree_dirty_for_paths(
    repo_root: &Path,
    paths: &[String],
    check_untracked: bool,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut tracked_dirty = false;
    for chunk in paths.chunks(200) {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(repo_root).args(["diff", "--quiet", "--"]);
        for path in chunk {
            cmd.arg(path);
        }
        apply_git_env(&mut cmd, git_env);
        let status = cmd.status().map_err(|error| format!("failed to check worktree diff: {error}"))?;
        match status.code() {
            Some(0) => {}
            Some(1) => {
                tracked_dirty = true;
                break;
            }
            code => {
                return Err(format!("git diff --quiet failed with exit status {code:?}"));
            }
        }
    }

    let mut untracked_paths: BTreeSet<String> = BTreeSet::new();
    if check_untracked {
        for chunk in paths.chunks(200) {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(repo_root).args(["ls-files", "--others", "--exclude-standard", "-z", "--"]);
            for path in chunk {
                cmd.arg(path);
            }
            apply_git_env(&mut cmd, git_env);
            let out = cmd.output().map_err(|error| format!("failed to check untracked files in scope: {error}"))?;
            if !out.status.success() {
                return Err(format!("git ls-files --others failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            if !out.stdout.is_empty() {
                for rel in parse_nul_paths(&out.stdout)? {
                    untracked_paths.insert(rel);
                }
            }
        }
    }

    if !tracked_dirty && untracked_paths.is_empty() {
        return Ok(None);
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit.dirty-worktree.v1\0");
    if tracked_dirty {
        for chunk in paths.chunks(200) {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(repo_root).args(["diff", "--no-ext-diff", "--no-color", "--binary", "--"]);
            for path in chunk {
                cmd.arg(path);
            }
            apply_git_env(&mut cmd, git_env);
            let out = cmd.output().map_err(|error| format!("failed to hash worktree diff: {error}"))?;
            if !out.status.success() {
                return Err(format!("git diff --binary failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            hasher.update(&out.stdout);
            hasher.update(b"\x1e");
        }
    }
    for rel in &untracked_paths {
        hasher.update(b"untracked:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let full = repo_root.join(rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(target) = fs::read_link(&full) {
                    hasher.update(target.as_os_str().as_encoded_bytes());
                }
            }
            Ok(_) => match fs::read(&full) {
                Ok(bytes) => {
                    hasher.update(&bytes);
                }
                Err(error) => {
                    hasher.update(error.to_string().as_bytes());
                }
            },
            Err(error) => {
                hasher.update(error.to_string().as_bytes());
            }
        }
        hasher.update(b"\x1f");
    }
    Ok(Some(hasher.finalize().to_hex().to_string()))
}

fn prepend_dir_to_path(dir: &Path, existing: Option<&str>) -> String {
    let base_os = existing.map(std::ffi::OsString::from).or_else(|| std::env::var_os("PATH")).unwrap_or_default();
    let mut entries: Vec<PathBuf> = std::env::split_paths(&base_os).collect();
    if entries.first().is_some_and(|first| first == dir) {
        return base_os.to_string_lossy().into_owned();
    }
    entries.insert(0, dir.to_path_buf());
    std::env::join_paths(&entries)
        .map(|joined| joined.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            let base_str = base_os.to_string_lossy();
            if base_str.is_empty() {
                dir.display().to_string()
            } else {
                format!("{}:{base_str}", dir.display())
            }
        })
}

struct ShellContextInput<'a> {
    repo_root: &'a Path,
    staged_key: &'a str,
    staged_files: &'a [String],
    fix_mode: bool,
    staged_sandbox: bool,
    caller_env: &'a BTreeMap<String, String>,
    git_env: &'a BTreeMap<String, String>,
}

fn env_str_truthy(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn detect_mantle_rustc_wrapper_in(path_env: Option<&str>, home_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(raw_path) = path_env {
        for dir in std::env::split_paths(raw_path) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join("mantle-rustc-wrapper");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = home_dir {
        let fallback = home.join(".local").join("bin").join("mantle-rustc-wrapper");
        if is_executable_file(&fallback) {
            return Some(fallback);
        }
    }
    None
}

fn command_targets_cargo(command: &str) -> bool {
    if parse_builtin_pre_commit_command(command).is_some() {
        return false;
    }
    command
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '/' || c == '.'))
        .any(|tok| {
            let base = tok.rsplit('/').next().unwrap_or(tok);
            matches!(
                base,
                "cargo" | "rustc" | "cargo-serial.sh" | "cargo-clippy" | "cargo-nextest" | "cargo-miri" | "cargo-hack"
            )
        })
}

fn node_uses_shadow_worktree(env: &HashMap<String, String>, staged_sandbox: bool, fix_mode: bool) -> bool {
    // Suppress global `--staged-sandbox` during `--fix` so non-annotated fixer nodes still
    // run in the real working tree and can mutate/re-stage files, while ALWAYS honoring
    // explicit per-node `LATTICE_STAGED_WORKTREE=1` isolation in both fix and verify passes.
    (!fix_mode && staged_sandbox) || StagedShadowWorktree::node_requests_shadow(env)
}

fn workflow_needs_shadow_worktree(workflow: &Workflow, staged_sandbox: bool, fix_mode: bool) -> bool {
    workflow.graph.nodes().any(|n| {
        matches!(
            workflow.node_config(n.id),
            Some(NodeConfig::Shell { env, .. }) if node_uses_shadow_worktree(env, staged_sandbox, fix_mode)
        )
    })
}

fn node_is_index_only(command: &str, env: &HashMap<String, String>) -> bool {
    if parse_builtin_pre_commit_command(command).is_some() {
        return true;
    }
    if env.get(PRE_COMMIT_INDEX_ONLY_ENV).is_some_and(|raw| {
        let trimmed = raw.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    }) {
        return true;
    }
    command.lines().any(|line| line.trim() == "# lattice:index-only")
}

fn inject_pre_commit_shell_context(
    workflow: &mut Workflow,
    input: &ShellContextInput<'_>,
) -> Result<HashSet<NodeId>, String> {
    let repo_root = input.repo_root;
    let staged_key = input.staged_key;
    let staged_files = input.staged_files;
    let fix_mode = input.fix_mode;
    let repo_str = repo_root.display().to_string();
    let current_exe_dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    let caller_path = input.caller_env.get("PATH").map(String::as_str);
    let caller_no_rust_cache = input.caller_env.get("LATTICE_NO_RUST_CACHE").is_some_and(|v| env_str_truthy(v));
    let caller_rust_cache_enabled = input.caller_env.get("LATTICE_RUST_CACHE").is_some_and(|v| env_str_truthy(v))
        || input.caller_env.get("MANTLE_RUSTC_MANIFEST").is_some_and(|v| !v.trim().is_empty())
        || input.caller_env.get("MANTLE_RUSTC_MANIFEST_DIR").is_some_and(|v| !v.trim().is_empty());
    let home_dir = input.caller_env.get("HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut detected_mantle_wrapper: Option<Option<String>> = None;
    let node_ids: Vec<_> = workflow.graph.nodes().map(|n| n.id).collect();
    let mut subtree_cache: HashMap<String, String> = HashMap::new();
    let mut scope_dirty_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut staged_files_dirty_checked = false;
    let mut staged_files_dirty: Option<String> = None;
    let mut dirty_nodes: HashSet<NodeId> = HashSet::new();

    for node_id in node_ids {
        if let Some(NodeConfig::Shell {
            command,
            cwd,
            mut env,
            timeout_secs,
            pipe_stdin,
        }) = workflow.node_config(node_id).cloned()
        {
            let use_shadow = node_uses_shadow_worktree(&env, input.staged_sandbox, fix_mode);
            let is_clean_index_only = use_shadow || node_is_index_only(&command, &env);

            let node_staged_key = match env.get(PRE_COMMIT_CACHE_SCOPE_ENV).cloned() {
                Some(scope) if !scope.trim().is_empty() => {
                    let scope_paths = split_scope_paths(&scope);
                    if scope_paths.is_empty() {
                        if is_clean_index_only {
                            staged_key.to_owned()
                        } else {
                            if !staged_files_dirty_checked {
                                staged_files_dirty =
                                    check_worktree_dirty_for_paths(repo_root, staged_files, false, input.git_env)?;
                                staged_files_dirty_checked = true;
                            }
                            if let Some(dirty_hash) = &staged_files_dirty {
                                dirty_nodes.insert(node_id);
                                format!("{staged_key}:dirty:{dirty_hash}")
                            } else {
                                staged_key.to_owned()
                            }
                        }
                    } else {
                        let canonical_scope = scope_paths.join(",");
                        let digest = match subtree_cache.get(&canonical_scope) {
                            Some(cached) => cached.clone(),
                            None => {
                                let computed = compute_subtree_digest_with_env(repo_root, &scope_paths, input.git_env)?;
                                subtree_cache.insert(canonical_scope.clone(), computed.clone());
                                computed
                            }
                        };
                        if is_clean_index_only {
                            format!("subtree:{digest}")
                        } else {
                            let dirty_opt = match scope_dirty_cache.get(&canonical_scope) {
                                Some(cached) => cached.clone(),
                                None => {
                                    let computed =
                                        check_worktree_dirty_for_paths(repo_root, &scope_paths, true, input.git_env)?;
                                    scope_dirty_cache.insert(canonical_scope, computed.clone());
                                    computed
                                }
                            };
                            if let Some(dirty_hash) = dirty_opt {
                                dirty_nodes.insert(node_id);
                                format!("subtree:{digest}:dirty:{dirty_hash}")
                            } else {
                                format!("subtree:{digest}")
                            }
                        }
                    }
                }
                _ => {
                    if is_clean_index_only {
                        staged_key.to_owned()
                    } else {
                        if !staged_files_dirty_checked {
                            staged_files_dirty =
                                check_worktree_dirty_for_paths(repo_root, staged_files, false, input.git_env)?;
                            staged_files_dirty_checked = true;
                        }
                        if let Some(dirty_hash) = &staged_files_dirty {
                            dirty_nodes.insert(node_id);
                            format!("{staged_key}:dirty:{dirty_hash}")
                        } else {
                            staged_key.to_owned()
                        }
                    }
                }
            };

            // Propagate relevant caller env vars (important when running inside `lattice-guardd`).
            for passthrough_key in CALLER_PASSTHROUGH_ENV_KEYS {
                if !env.contains_key(*passthrough_key)
                    && let Some(val) = input.caller_env.get(*passthrough_key)
                {
                    env.insert((*passthrough_key).to_owned(), val.clone());
                }
            }

            // Auto-inject `mantle-rustc-wrapper` (`crunch-rust-cache`) ONLY for actual cargo/rustc
            // build nodes when explicitly opted in via `LATTICE_RUST_CACHE=1` or active
            // `MANTLE_RUSTC_MANIFEST` / `MANTLE_RUSTC_MANIFEST_DIR`, unless disabled via
            // `LATTICE_NO_RUST_CACHE=1` or caller/node already defined `RUSTC_WRAPPER` (including `""`).
            let node_no_rust_cache =
                caller_no_rust_cache || env.get("LATTICE_NO_RUST_CACHE").is_some_and(|v| env_str_truthy(v));
            let node_rust_cache_enabled = caller_rust_cache_enabled
                || env.get("LATTICE_RUST_CACHE").is_some_and(|v| env_str_truthy(v))
                || env.get("MANTLE_RUSTC_MANIFEST").is_some_and(|v| !v.trim().is_empty())
                || env.get("MANTLE_RUSTC_MANIFEST_DIR").is_some_and(|v| !v.trim().is_empty());
            if node_rust_cache_enabled
                && !node_no_rust_cache
                && !env.contains_key("RUSTC_WRAPPER")
                && command_targets_cargo(&command)
                && parse_builtin_pre_commit_command(&command).is_none()
            {
                let wrapper_path = detected_mantle_wrapper.get_or_insert_with(|| {
                    detect_mantle_rustc_wrapper_in(caller_path, home_dir.as_deref()).map(|p| p.display().to_string())
                });
                if let Some(wrapper) = wrapper_path {
                    env.insert("RUSTC_WRAPPER".to_owned(), wrapper.clone());
                }
            }

            if let Some(exe_dir) = &current_exe_dir {
                let base_path = env.get("PATH").map(String::as_str).or(caller_path);
                let updated_path = prepend_dir_to_path(exe_dir, base_path);
                env.insert("PATH".to_owned(), updated_path);
            } else if !env.contains_key("PATH")
                && let Some(path_val) = caller_path
            {
                env.insert("PATH".to_owned(), path_val.to_owned());
            }

            env.insert(PRE_COMMIT_ACTIVE_ENV.to_owned(), "1".to_owned());
            env.insert(PRE_COMMIT_REPO_ENV.to_owned(), repo_str.clone());
            env.insert(PRE_COMMIT_STAGED_KEY_ENV.to_owned(), node_staged_key);
            if fix_mode {
                env.insert(PRE_COMMIT_FIX_ENV.to_owned(), "1".to_owned());
            } else {
                env.insert(PRE_COMMIT_FIX_ENV.to_owned(), "0".to_owned());
            }

            for (k, v) in input.git_env {
                if !env.contains_key(k) {
                    env.insert(k.clone(), v.clone());
                }
            }

            // For shadow-isolated nodes, keep the cache-key CWD rooted at `repo_root` so
            // `Executor::normalized_pre_commit_cwd` produces `<repo>` without touching disk.
            // Actual shadow sync & CWD/GIT_WORK_TREE rebasing happen lazily on cache miss!
            let effective_cwd = if use_shadow {
                env.insert(PRE_COMMIT_REAL_REPO_ROOT_ENV.to_owned(), repo_str.clone());
                if !env.contains_key("CARGO_TARGET_DIR") {
                    env.insert("CARGO_TARGET_DIR".to_owned(), repo_root.join("target").display().to_string());
                }
                match cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    None => Some(repo_str.clone()),
                    Some(raw) => {
                        let p = Path::new(raw);
                        if p.is_absolute() {
                            Some(raw.to_owned())
                        } else {
                            Some(repo_root.join(p).display().to_string())
                        }
                    }
                }
            } else {
                cwd.or_else(|| Some(repo_str.clone()))
            };

            workflow.set_node_config(node_id, NodeConfig::Shell {
                command,
                cwd: effective_cwd,
                env,
                timeout_secs,
                pipe_stdin,
            });
        }
    }
    Ok(dirty_nodes)
}

fn current_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_secs()).unwrap_or(0)
}

fn scrub_secret_markers(text: &str) -> String {
    crate::pre_commit_remediation::scrub_secret_markers(text)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    write_json_atomic_with_mode(path, value, None)
}

fn write_bytes_atomic_with_mode(path: &Path, bytes: &[u8], unix_mode: Option<u32>) -> Result<(), String> {
    use std::io::Write as _;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create directory {}: {error}", parent.display()))?;
    }
    static ATOMIC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = ATOMIC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        if let Some(mode) = unix_mode {
            open_opts.mode(mode);
        }
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = open_opts
        .open(&tmp_path)
        .map_err(|error| format!("failed to create {}: {error}", tmp_path.display()))?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {error}", tmp_path.display()));
    }
    drop(file);
    #[cfg(unix)]
    if let Some(mode) = unix_mode {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(error) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to chmod {:o} {}: {error}", mode, tmp_path.display()));
        }
    }
    #[cfg(not(unix))]
    let _ = unix_mode;
    if let Err(error) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to rename {} to {}: {error}", tmp_path.display(), path.display()));
    }
    Ok(())
}

fn write_json_atomic_with_mode<T: Serialize>(path: &Path, value: &T, unix_mode: Option<u32>) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("failed to serialize JSON for {}: {error}", path.display()))?;
    write_bytes_atomic_with_mode(path, &bytes, unix_mode)
}

fn push_line(buf: &mut String, line: impl AsRef<str>) {
    buf.push_str(line.as_ref());
    buf.push('\n');
}

fn remove_stale_receipt(
    cache_dir: &Path,
    shared_cas: Option<&SharedPreCommitCas>,
    tree_oid: &str,
    workflow_path: Option<&str>,
    workflow_revision: Option<&str>,
) {
    let receipt_path = cache_dir.join("receipts").join(format!("{tree_oid}.json"));
    if let Err(error) = fs::remove_file(&receipt_path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %receipt_path.display(), %error, "failed to remove stale pre-commit receipt");
    }
    if let Some(cas) = shared_cas {
        cas.remove_receipt(tree_oid, workflow_path, workflow_revision);
    }
}

struct FailureIncidentInput {
    tree_oid: String,
    staged_key: String,
    workflow_path: String,
    workflow_name: String,
    workflow_revision: String,
    run_id: u64,
    failed_nodes: Vec<PreCommitFailedNodeJson>,
    violations: Vec<RemediationViolation>,
    raw_logs: Option<String>,
    replay_hint: String,
}

fn write_failure_incident(
    cache_dir: &Path,
    caller_env: &BTreeMap<String, String>,
    input: FailureIncidentInput,
) -> Result<(PathBuf, Option<String>), String> {
    let scrubbed_nodes: Vec<PreCommitFailedNodeJson> = input
        .failed_nodes
        .into_iter()
        .map(|node| PreCommitFailedNodeJson {
            node_id: node.node_id,
            label: scrub_secret_markers(&node.label),
            error: scrub_secret_markers(&node.error),
        })
        .collect();
    let violations = if input.violations.is_empty() {
        scrubbed_nodes
            .iter()
            .flat_map(|node| parse_node_violations(&node.label, "", "", &node.error, scrub_secret_markers))
            .collect()
    } else {
        input.violations
    };
    let incidents_dir = cache_dir.join("incidents");
    mesh_ensure_dir_0700(&incidents_dir)
        .map_err(|error| format!("failed to prepare 0700 incidents dir {}: {error}", incidents_dir.display()))?;
    let incident_path = incidents_dir.join("last-failure.json");

    // Materialize a scrubbed 0600 failure log artifact and attach 16 KiB Bao-tree evidence
    // (using BAO_CHUNK_BYTES=16384 so `preview_slice_range` ALWAYS passes `verify_bao_slice`).
    let log_body = match input.raw_logs.filter(|s| !s.trim().is_empty()) {
        Some(raw) => scrub_secret_markers(&raw),
        None => {
            let mut summary = String::new();
            for node in &scrubbed_nodes {
                push_line(&mut summary, format!("[node {} {}] {}", node.node_id, node.label, node.error));
            }
            summary
        }
    };
    let bao_evidence = if !log_body.is_empty() {
        let log_path = incidents_dir.join("last-failure.log");
        if write_bytes_atomic_with_mode(&log_path, log_body.as_bytes(), Some(0o600)).is_ok() {
            write_bao_evidence_for_file_with_env(cache_dir, &log_path, BAO_CHUNK_BYTES, Some(caller_env)).ok()
        } else {
            None
        }
    } else {
        None
    };

    let mut incident = PreCommitIncidentReport {
        schema: PRE_COMMIT_INCIDENT_SCHEMA,
        tree_oid: input.tree_oid,
        staged_key: input.staged_key,
        workflow_path: input.workflow_path,
        workflow_name: input.workflow_name,
        workflow_revision: input.workflow_revision,
        run_id: input.run_id,
        timestamp_epoch_secs: current_epoch_secs(),
        failed_nodes: scrubbed_nodes,
        violations,
        mneme_bundle_path: None,
        bao_evidence,
        replay_hint: input.replay_hint,
    };
    let mut mneme_bundle_path_str = None;
    if let Ok(incident_json) = serde_json::to_value(&incident)
        && let Ok(bundle_path) = write_mneme_lab_bundle(cache_dir, &incident_json)
    {
        let display = bundle_path.display().to_string();
        incident.mneme_bundle_path = Some(display.clone());
        mneme_bundle_path_str = Some(display);
    }
    write_json_atomic_with_mode(&incident_path, &incident, Some(0o600))?;
    Ok((incident_path, mneme_bundle_path_str))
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
            eprintln!("lattice pre-commit [{level}] {} [{}]: {}", file.rel_path, diag.code, diag.message);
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
            println!("lattice pre-commit: PASS ({} staged workflow(s), {}ms)", report.files_checked, report.elapsed_ms);
        }
    } else {
        eprintln!(
            "lattice pre-commit: FAIL ({} failure(s), {} staged workflow(s) checked in {}ms)",
            report.failed_count, report.files_checked, report.elapsed_ms
        );
    }
    Ok(())
}

fn elapsed_millis(started: Instant) -> u64 {
    let elapsed = started.elapsed();
    elapsed.as_secs().saturating_mul(1_000).saturating_add(u64::from(elapsed.subsec_millis()))
}
