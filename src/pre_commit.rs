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
use std::collections::VecDeque;
use std::fs;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use clap::Args;
use clap::Parser as _;
use clap::Subcommand;
use parking_lot::RwLock;
use regex::Regex;
use serde::Deserialize;
use serde::Serialize;

use crate::engine::effect::execution::RunContextProvider as _;
use crate::engine::executor::Executor;
use crate::engine::executor::NodeStatus;
use crate::engine::executor::ShellSpawnContext;
use crate::engine::value::Value;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;
use crate::headless::local_authority::LocalExactWorkflowAuthorityProvider;
use crate::orchestration::workflow_revision;
use crate::pre_commit_cas::CasImportReport;
use crate::pre_commit_cas::PRE_COMMIT_CAS_ENV;
use crate::pre_commit_cas::PreCommitCasExportArgs;
use crate::pre_commit_cas::PreCommitCasImportArgs;
use crate::pre_commit_cas::SharedPreCommitCas;
use crate::pre_commit_cas::export_shared_cas_bundle;
use crate::pre_commit_cas::import_shared_cas_bundle_value;
use crate::pre_commit_cas::resolve_repo_identity;
use crate::pre_commit_cas::resolve_shared_cas_dir;
use crate::pre_commit_cas::resolve_shared_cas_dir_with_env;
use crate::pre_commit_cas::run_cas_export;
use crate::pre_commit_cas::run_cas_import;
use crate::pre_commit_daemon::CachedEvaluatedWorkflow;
use crate::pre_commit_daemon::DaemonCache;
use crate::pre_commit_daemon::DaemonPreCommitRequest;
use crate::pre_commit_daemon::DaemonPreCommitResponse;
use crate::pre_commit_daemon::DaemonStaticFileKey;
use crate::pre_commit_daemon::DaemonWorkflowKey;
use crate::pre_commit_daemon::PRE_COMMIT_DAEMON_SCHEMA;
use crate::pre_commit_daemon::PreCommitDaemonArgs;
use crate::pre_commit_daemon::daemon_client_read_timeout;
use crate::pre_commit_daemon::discover_daemon_socket;
use crate::pre_commit_daemon::parse_builtin_pre_commit_command;
use crate::pre_commit_daemon::run_pre_commit_daemon;
use crate::pre_commit_daemon::try_run_via_daemon;
use crate::pre_commit_fleet::PreCommitFleetSyncArgs;
use crate::pre_commit_fleet::PreCommitMnemeIngestArgs;
use crate::pre_commit_fleet::PreCommitPreludeArgs;
use crate::pre_commit_fleet::run_pre_commit_fleet_sync;
use crate::pre_commit_fleet::run_pre_commit_mneme_ingest;
use crate::pre_commit_fleet::run_pre_commit_prelude;
use crate::pre_commit_mesh::AspenOptions;
use crate::pre_commit_mesh::BAO_CHUNK_BYTES;
use crate::pre_commit_mesh::CasPullVerification;
use crate::pre_commit_mesh::FailureBaoEvidence;
use crate::pre_commit_mesh::LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_KEY_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_KEY_LEDGER_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_SIGNER_ENV;
use crate::pre_commit_mesh::LATTICE_ASPEN_TRUST_ROOT_ENV;
use crate::pre_commit_mesh::LATTICE_MANTLE_FAILURE_INGEST_ENV;
use crate::pre_commit_mesh::LATTICE_TRUSTED_PUBKEYS_ENV;
use crate::pre_commit_mesh::PRE_COMMIT_CAS_PULL_SCHEMA;
use crate::pre_commit_mesh::PreCommitCasPullArgs;
use crate::pre_commit_mesh::PreCommitCasShareArgs;
use crate::pre_commit_mesh::SignedProofEnvelope;
use crate::pre_commit_mesh::SignedReceiptInput;
use crate::pre_commit_mesh::ensure_dir_0700 as mesh_ensure_dir_0700;
use crate::pre_commit_mesh::is_key_security_error;
use crate::pre_commit_mesh::pull_cas_bundle;
use crate::pre_commit_mesh::resolve_effective_trusted_pubkeys;
use crate::pre_commit_mesh::run_cas_share_with_bundle;
use crate::pre_commit_mesh::sign_payload_with_aspen;
use crate::pre_commit_mesh::sign_proof_payload_with_options;
use crate::pre_commit_mesh::sign_receipt_ed25519;
use crate::pre_commit_mesh::unwrap_signed_cas_bundle_value;
use crate::pre_commit_mesh::verify_signed_receipt_payload;
use crate::pre_commit_mesh::write_bao_evidence_for_file_with_env;
use crate::pre_commit_remediation::RemediationViolation;
use crate::pre_commit_remediation::parse_node_violations;
use crate::pre_commit_remediation::write_mneme_lab_bundle;
use crate::pre_commit_semantic::PreCommitClaimFenceArgs;
use crate::pre_commit_semantic::PreCommitCommitMsgArgs;
use crate::pre_commit_semantic::PreCommitImpactTestsArgs;
use crate::pre_commit_semantic::PreCommitSchemaDiffArgs;
use crate::pre_commit_semantic::evaluate_claim_fence_with_env;
use crate::pre_commit_semantic::evaluate_schema_diff_with_env;
use crate::pre_commit_semantic::run_claim_fence;
use crate::pre_commit_semantic::run_commit_msg_trailer;
use crate::pre_commit_semantic::run_impact_tests;
use crate::pre_commit_semantic::run_schema_diff;
use crate::pre_commit_shadow::LazyShadowWorktree;
use crate::pre_commit_shadow::PRE_COMMIT_REAL_REPO_ROOT_ENV;
use crate::pre_commit_shadow::PRE_COMMIT_SHADOW_DIR_ENV;
use crate::pre_commit_shadow::StagedShadowWorktree;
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

/// Wire schema identifier for `lattice pre-commit nickel-check --json`.
pub const PRE_COMMIT_NICKEL_CHECK_SCHEMA: &str = "lattice.pre-commit-nickel-check.v1";

/// Wire schema identifier for `lattice pre-commit proof-attest --json`.
pub const PRE_COMMIT_PROOF_ATTEST_SCHEMA: &str = "lattice.pre-commit-proof-attest.v1";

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

/// Native zero-Python helper subcommands under `lattice pre-commit`.
#[derive(Subcommand, Debug, Clone)]
pub enum PreCommitSubcommand {
    /// Classify staged files against rule patterns and compute deterministic subtree BLAKE3
    /// digests.
    Classify(PreCommitClassifyArgs),
    /// Scan exact staged blobs and added diff lines for secrets, vault policy violations, host path
    /// leaks, lockfile SSH URLs, custom regexes, and ratchets.
    Hygiene(PreCommitHygieneArgs),
    /// Verify a tree-attested pre-commit receipt (`HEAD^{tree}` or `--tree`) for commit-to-push
    /// handoff.
    VerifyReceipt(PreCommitVerifyReceiptArgs),
    /// In-process Nickel typecheck and evaluation over exact staged git index snapshots (zero
    /// external `nickel` binary).
    NickelCheck(PreCommitNickelCheckArgs),
    /// Run the resident `lattice-guardd` Unix socket daemon holding compiled pre-commit workflows
    /// warm in RAM.
    Daemon(PreCommitDaemonArgs),
    /// Print, write (`--write`), or drift-check (`--check`) the canonical Fleet Nickel Prelude for
    /// pre-commit DAGs.
    Prelude(PreCommitPreludeArgs),
    /// Discover git repositories and audit/sync hooks, pre-commit workflows, and live guard daemons
    /// across the fleet.
    FleetSync(PreCommitFleetSyncArgs),
    /// Detect breaking JSON Schema mutations in staged `*.schema.json` files against `HEAD`.
    SchemaDiff(PreCommitSchemaDiffArgs),
    /// Enforce active Kiln claim-scope fences against all staged files.
    ClaimFence(PreCommitClaimFenceArgs),
    /// Idempotently append a `Lattice-Receipt:` attestation trailer to a git commit message file.
    CommitMsg(PreCommitCommitMsgArgs),
    /// Analyze staged Rust diffs (`-U0`) to emit deterministic minimal `cargo test` filters.
    ImpactTests(PreCommitImpactTestsArgs),
    /// Ingest pending Mneme pre-commit observation bundles via `mneme lab ingest`.
    MnemeIngest(PreCommitMnemeIngestArgs),
    /// Export clean shared CAS node outputs and verified receipts as a self-verifying BLAKE3 JSON
    /// bundle.
    CasExport(PreCommitCasExportArgs),
    /// Verify and atomically import a BLAKE3 CAS bundle into the local shared CAS.
    CasImport(PreCommitCasImportArgs),
    /// Build 16 KiB Bao manifest, optionally sign (Ed25519/Aspen), ingest into Mantle CA store /
    /// Aspen lease-pin, and share CAS bundle over Iroh P2P QUIC.
    CasShare(PreCommitCasShareArgs),
    /// Pull a CAS bundle over live Iroh P2P QUIC (`mantle pull`) or from disk, verify Bao + Ed25519
    /// signatures fail-closed, and import into local shared CAS.
    CasPull(PreCommitCasPullArgs),
    /// Verify a tree receipt and emit a canonical BLAKE3 proof attestation
    /// (`lattice.pre-commit-proof-attest.v1`) for Kiln/CI.
    ProofAttest(PreCommitProofAttestArgs),
}

/// CLI arguments for `lattice pre-commit classify`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitClassifyArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Classification rule `NAME=SPEC` (repeatable; SPEC supports comma-separated prefixes,
    /// `*suffix`, globs with `*`/`**`, or `prefix:suffix`).
    #[arg(long = "rule", value_name = "NAME=SPEC")]
    pub rules: Vec<String>,

    /// Subtree digest `NAME=DIR[,DIR...]` computed deterministically from `git ls-files --stage -z`
    /// (repeatable).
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

    /// Reject PEM/PGP private key markers, AWS AKIA/ASIA access keys, Slack tokens, and Age private
    /// keys in staged text blobs.
    #[arg(long)]
    pub ban_secrets: bool,

    /// Enforce offline vault/SOPS/SecretSpec/workflow `secret_env` policy on staged blobs.
    #[arg(long)]
    pub check_vault_policy: bool,

    /// Custom forbidden regex rule `LABEL=REGEX` applied to staged text blobs (repeatable).
    #[arg(long = "ban-regex", value_name = "LABEL=REGEX")]
    pub ban_regex: Vec<String>,

    /// Reject newly added `#[allow(clippy::...)]` lines in staged diff under PREFIX (repeatable).
    #[arg(long = "ratchet-allow-clippy", value_name = "PREFIX")]
    pub ratchet_allow_clippy: Vec<String>,

    /// Reject newly added `unsafe {` / `unsafe fn` / `unsafe impl` lines in staged diff under
    /// PREFIX (repeatable).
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

    /// Persistent store directory containing `receipts/<tree_oid>.json` (defaults to
    /// `<git-dir>/lattice-precommit-store`).
    #[arg(long, value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,

    /// Expected pre-commit workflow path to verify `workflow_path` and `workflow_revision` against
    /// (defaults to `workflows/pre-commit.ncl`; repo-relative workflows are loaded from
    /// `<tree_oid>`).
    #[arg(long, value_name = "PATH")]
    pub workflow: Option<PathBuf>,

    /// Shared cross-worktree proof CAS directory fallback for verified receipts
    /// (defaults to `$LATTICE_PRECOMMIT_CAS`, `$XDG_CACHE_HOME/lattice/precommit-cas`, or
    /// `~/.cache/lattice/precommit-cas`).
    #[arg(long, env = PRE_COMMIT_CAS_ENV, value_name = "DIR")]
    pub shared_cas: Option<PathBuf>,

    /// Disable shared cross-worktree proof CAS lookup for this verification.
    #[arg(long)]
    pub no_shared_cas: bool,

    /// Fail closed unless the receipt carries a valid cryptographic Ed25519 signature.
    #[arg(long)]
    pub require_signed: bool,

    /// Trusted Ed25519 signer public key hex (repeatable; fail closed if signer not in allowlist).
    #[arg(long = "trusted-pubkey", value_name = "HEX")]
    pub trusted_pubkeys: Vec<String>,

    /// Also verify the embedded Aspen signed receipt via `aspen receipts verify-signed`.
    #[arg(long)]
    pub verify_aspen: bool,

    /// Explicit Aspen verification key (overrides `LATTICE_ASPEN_KEY`).
    #[arg(long, value_name = "KEY")]
    pub aspen_key: Option<String>,

    /// Explicit Aspen key ledger path for verification (overrides `LATTICE_ASPEN_KEY_LEDGER`).
    #[arg(long, value_name = "PATH")]
    pub aspen_key_ledger: Option<PathBuf>,

    /// Explicit Aspen trust root for verification (overrides `LATTICE_ASPEN_TRUST_ROOT`).
    #[arg(long, value_name = "TRUST_ROOT")]
    pub aspen_trust_root: Option<String>,

    /// Explicit Aspen signer identity for verification (overrides `LATTICE_ASPEN_SIGNER`).
    #[arg(long, value_name = "SIGNER")]
    pub aspen_signer: Option<String>,

    /// Emit machine-readable JSON (`lattice.pre-commit-verify-receipt.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit nickel-check`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitNickelCheckArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Repo-relative Nickel file to typecheck in-process (`TypecheckMode::Walk`, repeatable).
    #[arg(long = "typecheck", value_name = "REL_PATH")]
    pub typecheck: Vec<String>,

    /// Repo-relative Nickel file to fully evaluate in-process (repeatable).
    #[arg(long = "eval", value_name = "REL_PATH")]
    pub eval: Vec<String>,

    /// Additional staged asset glob or path to materialize alongside `*.ncl` (repeatable, e.g.
    /// `cairn-policy/generated/*.json`).
    #[arg(long = "include-asset", value_name = "GLOB_OR_PATH")]
    pub include_assets: Vec<String>,

    /// Emit machine-readable JSON (`lattice.pre-commit-nickel-check.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit proof-attest`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitProofAttestArgs {
    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Git tree OID to attest (defaults to `git rev-parse HEAD^{tree}`).
    #[arg(long, value_name = "OID")]
    pub tree: Option<String>,

    /// Required gate node label that must appear in the receipt's `passed_nodes` (repeatable).
    #[arg(long = "gate", value_name = "LABEL")]
    pub gates: Vec<String>,

    /// Maximum allowed receipt age in seconds (default: 900).
    #[arg(long, default_value_t = DEFAULT_RECEIPT_MAX_AGE_SECS, value_name = "N")]
    pub max_age_secs: u64,

    /// Persistent store directory containing `receipts/<tree_oid>.json` (defaults to
    /// `<git-dir>/lattice-precommit-store`).
    #[arg(long, value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,

    /// Expected pre-commit workflow path to verify `workflow_path` and `workflow_revision` against
    /// (defaults to `workflows/pre-commit.ncl`).
    #[arg(long, value_name = "PATH")]
    pub workflow: Option<PathBuf>,

    /// Shared cross-worktree proof CAS directory fallback for verified receipts.
    #[arg(long, env = PRE_COMMIT_CAS_ENV, value_name = "DIR")]
    pub shared_cas: Option<PathBuf>,

    /// Disable shared cross-worktree proof CAS lookup for this attestation.
    #[arg(long)]
    pub no_shared_cas: bool,

    /// Sign the proof attestation with the local Ed25519 host signing key
    /// (`lattice.pre-commit-signed-proof.v1`).
    #[arg(long)]
    pub sign: bool,

    /// Also co-sign the proof attestation with Aspen (`aspen receipts sign --purpose
    /// pre-commit-proof`).
    #[arg(long)]
    pub aspen_sign: bool,

    /// Optional explicit path to the Ed25519 signing key (defaults to
    /// `$XDG_STATE_HOME/lattice/precommit-signing-key.ed25519`).
    #[arg(long, value_name = "PATH")]
    pub key: Option<PathBuf>,

    /// Fail closed unless the underlying receipt carries a valid cryptographic Ed25519 signature.
    #[arg(long)]
    pub require_signed: bool,

    /// Trusted Ed25519 signer public key hex for receipt verification (repeatable).
    #[arg(long = "trusted-pubkey", value_name = "HEX")]
    pub trusted_pubkeys: Vec<String>,

    /// Also verify the underlying receipt's Aspen signed envelope.
    #[arg(long)]
    pub verify_aspen: bool,

    /// Explicit Aspen signing/verification key (overrides `LATTICE_ASPEN_KEY`).
    #[arg(long, value_name = "KEY")]
    pub aspen_key: Option<String>,

    /// Explicit Aspen key ledger path for verification (overrides `LATTICE_ASPEN_KEY_LEDGER`).
    #[arg(long, value_name = "PATH")]
    pub aspen_key_ledger: Option<PathBuf>,

    /// Explicit Aspen trust root for signing/verification (overrides `LATTICE_ASPEN_TRUST_ROOT`).
    #[arg(long, value_name = "TRUST_ROOT")]
    pub aspen_trust_root: Option<String>,

    /// Explicit Aspen signer identity for signing/verification (overrides `LATTICE_ASPEN_SIGNER`).
    #[arg(long, value_name = "SIGNER")]
    pub aspen_signer: Option<String>,

    /// Emit machine-readable JSON (`lattice.pre-commit-proof-attest.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitCommandArgs {
    /// Optional native helper subcommand (`classify`, `hygiene`, `verify-receipt`, `nickel-check`).
    #[command(subcommand)]
    pub subcommand: Option<PreCommitSubcommand>,

    /// Repository directory (defaults to enclosing git worktree root or `.`).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,

    /// Repository-relative workflow directory prefix to validate (repeatable; defaults to
    /// `workflows`).
    #[arg(long = "workflow-dir", value_name = "DIR")]
    pub workflow_dirs: Vec<String>,

    /// Explicit Nickel workflow file to execute as the repository's pre-commit DAG
    /// (defaults to auto-discovering `workflows/pre-commit.ncl` when present).
    #[arg(long, value_name = "PATH")]
    pub workflow: Option<PathBuf>,

    /// Skip executing `workflows/pre-commit.ncl` (run static staged-workflow validation only).
    #[arg(long)]
    pub no_run_workflow: bool,

    /// Skip in-process exhaustive branch simulation (`--sim`) and execution plan verification
    /// during Step 1.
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

    /// Execute workflow shell nodes inside a persistent staged-index shadow worktree
    /// (`<git-dir>/lattice-precommit-worktree`) isolated from unstaged working-tree edits.
    #[arg(long)]
    pub staged_sandbox: bool,

    /// Explicit `lattice-guardd` Unix socket path to connect to (overrides auto-discovery).
    #[arg(long, value_name = "PATH")]
    pub daemon_socket: Option<PathBuf>,

    /// Disable `lattice-guardd` daemon auto-discovery and execute strictly in-process.
    #[arg(long)]
    pub no_daemon: bool,

    /// Shared cross-worktree proof CAS directory for clean node outputs and verified receipts
    /// (defaults to `$LATTICE_PRECOMMIT_CAS`, `$XDG_CACHE_HOME/lattice/precommit-cas`, or
    /// `~/.cache/lattice/precommit-cas`).
    #[arg(long, env = PRE_COMMIT_CAS_ENV, value_name = "DIR")]
    pub shared_cas: Option<PathBuf>,

    /// Disable shared cross-worktree proof CAS reads and writes for this run.
    #[arg(long)]
    pub no_shared_cas: bool,

    /// Maximum concurrent ready-frontier nodes when executing the pre-commit workflow.
    #[arg(long, default_value_t = 4)]
    pub jobs: u32,

    /// Do not promote shell-injection and strict lint warnings to fatal errors (strict is enabled
    /// by default).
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitDiagnosticJson {
    pub severity: String,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitFileReport {
    pub rel_path: String,
    pub workflow_name: Option<String>,
    pub workflow_revision: Option<String>,
    pub passed: bool,
    pub fatal_count: usize,
    pub warning_count: usize,
    pub error: Option<String>,
    pub diagnostics: Vec<PreCommitDiagnosticJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sim_scenarios_run: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sim_deadlocked_scenarios: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_waves: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitFailedNodeJson {
    pub node_id: u64,
    pub label: String,
    pub error: String,
}

/// Tree-attested pre-commit receipt written to
/// `<git-dir>/lattice-precommit-store/receipts/<tree_oid>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitReceipt {
    pub schema: String,
    pub tree_oid: String,
    pub workflow_path: String,
    pub workflow_revision: String,
    pub succeeded: bool,
    #[serde(default)]
    pub strict: bool,
    #[serde(default)]
    pub run_sim: bool,
    #[serde(default)]
    pub worktree_clean: bool,
    pub passed_nodes: Vec<String>,
    pub skipped_nodes: Vec<String>,
    pub timestamp_epoch_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_alg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_pubkey_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519_signature_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bao_root_blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_at_epoch_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspen_signed_path: Option<String>,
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
    violations: Vec<RemediationViolation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mneme_bundle_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bao_evidence: Option<FailureBaoEvidence>,
    replay_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitWorkflowRunReport {
    pub path: String,
    pub workflow_name: String,
    pub run_id: u64,
    pub succeeded: bool,
    pub nodes_completed: usize,
    pub nodes_skipped: usize,
    pub nodes_failed: usize,
    pub cache_hits: usize,
    pub elapsed_ms: u64,
    pub failed_nodes: Vec<PreCommitFailedNodeJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incident_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mneme_bundle_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreCommitReport {
    pub schema: String,
    pub mode: String,
    pub repo: String,
    pub status: String,
    pub strict: bool,
    pub used_daemon: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_cache_hit: Option<bool>,
    pub files_checked: usize,
    pub failed_count: usize,
    pub elapsed_ms: u64,
    pub files: Vec<PreCommitFileReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_run: Option<PreCommitWorkflowRunReport>,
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
    signed: bool,
    signature_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    signer_pubkey_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bao_root_blake3: Option<String>,
}

/// Machine-readable attestation emitted by `lattice pre-commit proof-attest --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreCommitProofAttestReport {
    pub schema: String,
    pub verified: bool,
    pub tree_oid: String,
    pub workflow_path: String,
    pub workflow_revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof_blake3: Option<String>,
    pub passed_nodes: Vec<String>,
    pub skipped_nodes: Vec<String>,
    pub receipt_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_envelope: Option<SignedProofEnvelope>,
}

#[derive(Debug, Serialize)]
struct PreCommitCasPullReport {
    schema: &'static str,
    cas_dir: String,
    verification: CasPullVerification,
    #[serde(skip_serializing_if = "Option::is_none")]
    import: Option<CasImportReport>,
}

#[derive(Debug, Serialize)]
struct NickelCheckItemJson {
    mode: &'static str,
    path: String,
    passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    elapsed_ms: u64,
}

#[derive(Debug, Serialize)]
struct PreCommitNickelCheckReport {
    schema: &'static str,
    status: &'static str,
    checked: usize,
    failed: usize,
    elapsed_ms: u64,
    results: Vec<NickelCheckItemJson>,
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

    let mut pre_materialized_snapshot: Option<StagedSnapshotDir> = None;
    if !fanout_dirs.is_empty() {
        let dir = materialize_staged_nickel_index_with_env(repo_root, &git_env)?;
        let affected = collect_helper_fanout_workflows_with_env(
            repo_root,
            workflow_dirs,
            &fanout_dirs,
            &staged_helpers,
            &dir,
            &git_env,
        )?;
        target_workflows.extend(affected);
        pre_materialized_snapshot = Some(dir);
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
        let snapshot_dir = if let Some(dir) = pre_materialized_snapshot {
            Some(dir)
        } else if needs_index_snapshot {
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
                let mut parts = Vec::new();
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
            let _ = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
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
            });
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
            _ => None,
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

fn remove_stale_receipt(
    cache_dir: &Path,
    shared_cas: Option<&SharedPreCommitCas>,
    tree_oid: &str,
    workflow_path: Option<&str>,
    workflow_revision: Option<&str>,
) {
    let receipt_path = cache_dir.join("receipts").join(format!("{tree_oid}.json"));
    let _ = fs::remove_file(receipt_path);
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
                use std::fmt::Write as _;
                let _ = writeln!(summary, "[node {} {}] {}", node.node_id, node.label, node.error);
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

fn compute_step2_workflow_source_digest(
    repo_root: &Path,
    wf_target: &WorkflowTarget,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    match wf_target {
        WorkflowTarget::RepoRelative(rel) => {
            if is_tracked_in_index_with_env(repo_root, rel, git_env)? {
                let Some(staged_src) = read_staged_blob_with_env(repo_root, rel, git_env)? else {
                    return Err(format!("staged pre-commit workflow {rel} is not valid UTF-8"));
                };
                let mut hasher = blake3::Hasher::new();
                hasher.update(b"lattice.step2.staged.v2\0");
                hasher.update(rel.as_bytes());
                hasher.update(b"\0");
                hasher.update(staged_src.as_bytes());
                if source_needs_filesystem_context(&staged_src) {
                    let patterns: Vec<String> = INDEX_MATERIALIZE_PATTERNS.iter().map(|p| (*p).to_owned()).collect();
                    let imports_digest = compute_subtree_digest_with_env(repo_root, &patterns, git_env)?;
                    hasher.update(b"\0imports:");
                    hasher.update(imports_digest.as_bytes());
                }
                Ok(Some(hasher.finalize().to_hex().to_string()))
            } else {
                let full = repo_root.join(rel);
                let src =
                    fs::read_to_string(&full).map_err(|error| format!("failed to read {}: {error}", full.display()))?;
                if source_needs_filesystem_context(&src) {
                    Ok(None)
                } else {
                    Ok(Some(blake3::hash(src.as_bytes()).to_hex().to_string()))
                }
            }
        }
        WorkflowTarget::External(abs) => {
            let src = fs::read_to_string(abs).map_err(|error| format!("failed to read {}: {error}", abs.display()))?;
            if source_needs_filesystem_context(&src) {
                Ok(None)
            } else {
                Ok(Some(blake3::hash(src.as_bytes()).to_hex().to_string()))
            }
        }
    }
}

fn workflow_source_uses_operation_pack(src: &str) -> bool {
    src.contains("\"operation_pack\"") || src.contains("operation_pack =") || src.contains("operation_pack=")
}

fn workflow_contains_operation_pack(workflow: &Workflow) -> bool {
    workflow
        .graph
        .nodes()
        .any(|node| matches!(workflow.node_config(node.id), Some(NodeConfig::OperationPack(_))))
}

fn reject_operation_pack_in_pre_commit(rel_path: &str) -> String {
    format!(
        "pre-commit workflow {rel_path} contains operation_pack nodes; staged/tree pre-commit execution refuses mutable operation-pack content (run operation packs through the normal runtime instead)"
    )
}

fn load_snapshot_workflow(repo_root: &Path, snapshot_path: &Path, rel_path: &str) -> Result<Workflow, String> {
    let staged_source = fs::read_to_string(snapshot_path)
        .map_err(|error| format!("failed to read staged workflow snapshot {}: {error}", snapshot_path.display()))?;
    if workflow_source_uses_operation_pack(&staged_source) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    // Resolve operation-pack paths against the staged snapshot directory, never the mutable
    // working tree, and fail closed if a dynamically constructed operation_pack config appears.
    let operation_pack_root = snapshot_path.parent().unwrap_or(repo_root);
    let workflow =
        crate::shift_left::load_workflow_from_nickel_file_with_operation_pack_root(snapshot_path, operation_pack_root)?;
    if workflow_contains_operation_pack(&workflow) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    Ok(workflow)
}

fn load_step2_workflow(
    repo_root: &Path,
    wf_target: &WorkflowTarget,
    git_env: &BTreeMap<String, String>,
) -> Result<Workflow, String> {
    let workflow = match wf_target {
        WorkflowTarget::RepoRelative(rel) => {
            // Whenever the workflow is tracked in the git index, ALWAYS load from the staged
            // index so unstaged working-tree edits never silently leak into Step 2 execution.
            if is_tracked_in_index_with_env(repo_root, rel, git_env)? {
                let Some(staged_src) = read_staged_blob_with_env(repo_root, rel, git_env)? else {
                    return Err(format!("staged pre-commit workflow {rel} is not valid UTF-8"));
                };
                if source_needs_filesystem_context(&staged_src) {
                    let snap = materialize_staged_nickel_index_with_env(repo_root, git_env)?;
                    load_snapshot_workflow(repo_root, &snap.path().join(rel), rel)
                } else {
                    load_workflow_from_nickel_source(&staged_src)
                }
            } else {
                load_workflow_from_nickel_file(&repo_root.join(rel))
            }
        }
        WorkflowTarget::External(abs) => load_workflow_from_nickel_file(abs),
    }?;
    if workflow_contains_operation_pack(&workflow) {
        return Err(reject_operation_pack_in_pre_commit(&wf_target.display_path()));
    }
    Ok(workflow)
}

fn shell_outputs_exit_zero(workflow: &Workflow, node_id: NodeId, outputs: &HashMap<PortId, Value>) -> bool {
    if !matches!(workflow.node_config(node_id), Some(NodeConfig::Shell { .. })) {
        return true;
    }
    let Some(node) = workflow.graph.node(node_id) else {
        return false;
    };
    let Some(exit_port) = node.output_ports.iter().find(|p| p.label == "exit") else {
        return true;
    };
    matches!(outputs.get(&exit_port.id).map(|v| &v.data), Some(crate::engine::value::ValueData::ExitCode(0)))
}

async fn execute_pre_commit_workflow(
    ctx: &PreCommitExecContext<'_>,
    wf_target: &WorkflowTarget,
    staged_files: &[String],
    git_env: &BTreeMap<String, String>,
) -> Result<(PreCommitWorkflowRunReport, bool, bool), String> {
    let PreCommitExecContext {
        repo_root,
        args,
        strict,
        run_sim,
        fix_mode,
        caller_env,
        daemon_cache,
        ..
    } = *ctx;
    let started = Instant::now();
    let rel_display = wf_target.display_path();
    let staged_identity = compute_staged_index_identity_with_env(repo_root, git_env)?;
    let cache_dir = resolve_pre_commit_cache_dir_with_env(repo_root, args.cache_dir.as_deref(), git_env)?;
    let shared_cas =
        resolve_shared_cas_dir_with_env(args.shared_cas.as_deref(), args.no_shared_cas, caller_env).map(|dir| {
            let repo_identity = resolve_repo_identity(repo_root, git_env);
            SharedPreCommitCas::for_repo_and_env(dir, repo_identity, caller_env)
        });
    let replay_hint = format!("lattice pre-commit --no-cache --workflow {}", posix_shell_quote(&rel_display));

    let daemon_key = if daemon_cache.is_some() {
        compute_step2_workflow_source_digest(repo_root, wf_target, git_env)?.map(|source_digest| DaemonWorkflowKey {
            repo_root: repo_root.to_path_buf(),
            workflow_path: rel_display.clone(),
            source_digest,
            strict,
            run_sim,
        })
    } else {
        None
    };

    let cached_wf = if let (Some(cache), Some(key)) = (daemon_cache, daemon_key.as_ref()) {
        cache.write().get_workflow(key)
    } else {
        None
    };

    let (mut workflow, check, daemon_cache_hit) = if let Some(hit) = cached_wf {
        (hit.workflow, hit.check, true)
    } else {
        let wf = match load_step2_workflow(repo_root, wf_target, git_env) {
            Ok(wf) => wf,
            Err(error) => {
                remove_stale_receipt(
                    &cache_dir,
                    shared_cas.as_ref(),
                    &staged_identity.tree_oid,
                    Some(&rel_display),
                    None,
                );
                let _ = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
                    tree_oid: staged_identity.tree_oid,
                    staged_key: staged_identity.staged_key,
                    workflow_path: rel_display.clone(),
                    workflow_name: "step2-static-load".to_owned(),
                    workflow_revision: String::new(),
                    run_id: 0,
                    failed_nodes: vec![PreCommitFailedNodeJson {
                        node_id: 0,
                        label: format!("step2-load:{rel_display}"),
                        error: error.clone(),
                    }],
                    violations: Vec::new(),
                    raw_logs: None,
                    replay_hint,
                });
                return Err(error);
            }
        };
        let check = evaluate_loaded_workflow(&rel_display, &wf, strict, run_sim);
        if let (Some(cache), Some(key)) = (daemon_cache, daemon_key)
            && check.passed
        {
            cache.write().put_workflow(key, CachedEvaluatedWorkflow {
                workflow: wf.clone(),
                check: check.clone(),
            });
        }
        (wf, check, false)
    };

    if !check.passed {
        let detail = check
            .diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        let msg = format!("pre-commit workflow {rel_display} failed static validation: {detail}");
        let rev_for_cleanup = check.workflow_revision.clone();
        remove_stale_receipt(
            &cache_dir,
            shared_cas.as_ref(),
            &staged_identity.tree_oid,
            Some(&rel_display),
            rev_for_cleanup.as_deref(),
        );
        let _ = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
            tree_oid: staged_identity.tree_oid,
            staged_key: staged_identity.staged_key,
            workflow_path: rel_display.clone(),
            workflow_name: check.workflow_name.unwrap_or_else(|| workflow.meta.name.clone()),
            workflow_revision: check.workflow_revision.unwrap_or_default(),
            run_id: 0,
            failed_nodes: vec![PreCommitFailedNodeJson {
                node_id: 0,
                label: format!("step2-static:{rel_display}"),
                error: msg.clone(),
            }],
            violations: Vec::new(),
            raw_logs: None,
            replay_hint,
        });
        return Err(msg);
    }

    // Compute workflow revision BEFORE injecting dynamic shell env so `verify-receipt` can
    // deterministically compare against the committed workflow blob in `<tree_oid>`.
    let raw_workflow_revision = check.workflow_revision.unwrap_or_default();

    // Prepare a LAZY on-demand staged-index shadow worktree guard whenever any node runs in
    // shadow mode (global `--staged-sandbox` when `!fix_mode`, or explicit per-node
    // `LATTICE_STAGED_WORKTREE=1` in both `--fix` and verify passes).
    // ZERO disk I/O or git commands happen unless a shadow-isolated shell node actually misses
    // cache and is about to spawn!
    let lazy_shadow = if workflow_needs_shadow_worktree(&workflow, args.staged_sandbox, fix_mode) {
        Some(Arc::new(LazyShadowWorktree::new(
            repo_root.to_path_buf(),
            staged_identity.tree_oid.clone(),
            git_env.clone(),
        )))
    } else {
        None
    };

    let dirty_nodes = inject_pre_commit_shell_context(&mut workflow, &ShellContextInput {
        repo_root,
        staged_key: &staged_identity.staged_key,
        staged_files,
        fix_mode,
        staged_sandbox: args.staged_sandbox,
        caller_env,
        git_env,
    })?;

    fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("failed to create pre-commit cache dir {}: {error}", cache_dir.display()))?;
    let store_path = crate::config::store_path(&cache_dir);
    let store = Store::new(&store_path).map_err(|error| format!("failed to open pre-commit store: {error}"))?;
    let run_id = store.next_run_id().map_err(|error| format!("failed to allocate pre-commit run id: {error}"))?;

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
    let abs_cache_dir = if cache_dir.is_absolute() {
        cache_dir.clone()
    } else {
        fs::canonicalize(&cache_dir).unwrap_or_else(|_| cache_dir.clone())
    };
    let op_pack_app_config = crate::config::AppConfig {
        data_dir: abs_cache_dir,
        ..crate::config::AppConfig::default()
    };
    let subworkflow_shell = crate::engine::RepositorySubworkflowRunnerShell::product(workflow_catalog)
        .with_local_effect_authority(store.clone(), local_roots)
        .with_required_shell_success()
        .with_operation_pack_app_config(op_pack_app_config.clone())
        .with_operation_pack_store(store.clone());

    let slots = args.jobs.max(1);
    let frontier_policy = lattice_core::scheduling::CapacityPolicy {
        total_slots: slots,
        lane_slots: crate::engine::frontier::uniform_lane_limits(slots),
    };
    let mut executor = Executor::new()
        .with_frontier_policy(frontier_policy)
        .map_err(|error| format!("invalid pre-commit frontier policy: {error:?}"))?
        .with_required_shell_success()
        .with_subworkflow_runner_shell(Box::new(subworkflow_shell))
        .with_operation_pack_app_config(op_pack_app_config)
        .with_operation_pack_store(store.clone())
        .with_in_process_shell_hook(Arc::new(execute_builtin_pre_commit_in_process));

    // When executing inside `lattice-guardd`, scrub caller-passthrough and git/Mantle/Lattice
    // env keys from the daemon's ambient environment whenever absent from the node's own env map.
    if daemon_cache.is_some() {
        executor = executor.with_shell_env_remove(daemon_scrub_env_keys());
    }

    if let Some(lazy) = lazy_shadow.clone() {
        let shadow_repo_root = repo_root.to_path_buf();
        let staged_sandbox = args.staged_sandbox;
        executor = executor
            .with_exclusive_shell_predicate(Arc::new(move |env| {
                node_uses_shadow_worktree(env, staged_sandbox, fix_mode)
            }))
            .with_pre_spawn_shell_hook(Arc::new(move |cwd, env| {
                if !node_uses_shadow_worktree(env, staged_sandbox, fix_mode) {
                    return Ok(None);
                }
                let paths = lazy.ensure_synced_and_clean()?;
                let rebased_cwd = StagedShadowWorktree::rebase_node_cwd_onto(&paths.shadow_dir, &shadow_repo_root, cwd);
                let mut updated_env = env.clone();
                updated_env.insert(PRE_COMMIT_SHADOW_DIR_ENV.to_owned(), paths.shadow_dir.display().to_string());
                updated_env.insert("GIT_DIR".to_owned(), paths.git_dir.display().to_string());
                updated_env.insert("GIT_INDEX_FILE".to_owned(), paths.git_index_file.display().to_string());
                updated_env.insert("GIT_WORK_TREE".to_owned(), paths.shadow_dir.display().to_string());
                Ok(Some(ShellSpawnContext {
                    cwd: Some(rebased_cwd),
                    env: updated_env,
                }))
            }));
    }

    // Side-effecting `--fix` passes must NEVER read from or write to the content-addressed cache.
    let disable_cache = args.no_cache || fix_mode;
    let cache = if disable_cache {
        HashMap::new()
    } else {
        if let Some(cas) = shared_cas.clone() {
            let wf_rev = raw_workflow_revision.clone();
            executor =
                executor.with_cache_fallback(Arc::new(move |input_hash| cas.get_node_outputs(&wf_rev, input_hash)));
        }
        store.load_all_cache(MAX_PRE_COMMIT_CACHE_ENTRIES).unwrap_or_default()
    };

    let outcome = executor.run_authorized_until_approval(&workflow, &cache, &authority).await;
    let failed_shell_outputs = executor.take_failed_shell_outputs();
    drop(executor);
    drop(lazy_shadow);

    let mut nodes_completed = 0usize;
    let mut nodes_skipped = 0usize;
    let mut nodes_failed = 0usize;
    let mut cache_hits = 0usize;
    let mut passed_nodes = Vec::new();
    let mut skipped_nodes = Vec::new();
    let mut failed_nodes = Vec::new();
    let mut executed_node_dirty = false;
    let mut executed_scope_paths: BTreeSet<String> = BTreeSet::new();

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
                if let Some(NodeConfig::Shell { env, .. }) = workflow.node_config(step.node_id)
                    && let Some(scope) = env.get(PRE_COMMIT_CACHE_SCOPE_ENV)
                {
                    for path in split_scope_paths(scope) {
                        executed_scope_paths.insert(path);
                    }
                }
                let node_is_dirty = dirty_nodes.contains(&step.node_id);
                if node_is_dirty {
                    executed_node_dirty = true;
                }
                if *cached {
                    cache_hits += 1;
                } else if !disable_cache && !node_is_dirty {
                    let _ = store.put_cache(&step.input_hash, outputs);
                    if let Some(cas) = &shared_cas
                        && shell_outputs_exit_zero(&workflow, step.node_id, outputs)
                    {
                        let _ = cas.put_node_outputs(&raw_workflow_revision, &step.input_hash, outputs);
                    }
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

    let expected_nodes = workflow.graph.node_count();
    let all_nodes_accounted = expected_nodes == 0 || (outcome.results.len() == expected_nodes && nodes_completed > 0);
    if !all_nodes_accounted && failed_nodes.is_empty() {
        nodes_failed += 1;
        failed_nodes.push(PreCommitFailedNodeJson {
            node_id: 0,
            label: workflow.meta.name.clone(),
            error: format!(
                "workflow execution did not evaluate all graph nodes (evaluated {} of {}, completed {})",
                outcome.results.len(),
                expected_nodes,
                nodes_completed
            ),
        });
    }

    let succeeded = nodes_failed == 0 && outcome.suspension.is_none() && all_nodes_accounted;

    // In `--fix` mode, detect whether any fixer re-staged files (changing the index tree OID).
    // Never write a passing receipt for stale `T_old`; let the caller re-run cleanly on `T_new`.
    let restaged_during_fix = if fix_mode {
        let post_identity = compute_staged_index_identity_with_env(repo_root, git_env)?;
        post_identity.tree_oid != staged_identity.tree_oid
    } else {
        false
    };

    let now_secs = current_epoch_secs();
    let mut receipt_path_str = None;
    let mut incident_path_str = None;
    let mut mneme_bundle_path_str = None;

    if restaged_during_fix {
        remove_stale_receipt(
            &cache_dir,
            shared_cas.as_ref(),
            &staged_identity.tree_oid,
            Some(&rel_display),
            Some(&raw_workflow_revision),
        );
    } else if succeeded {
        let post_fix_dirty = if fix_mode {
            let staged_dirty = check_worktree_dirty_for_paths(repo_root, staged_files, false, git_env)?.is_some();
            let scope_dirty = if !staged_dirty && !executed_scope_paths.is_empty() {
                let scope_vec: Vec<String> = executed_scope_paths.into_iter().collect();
                check_worktree_dirty_for_paths(repo_root, &scope_vec, true, git_env)?.is_some()
            } else {
                false
            };
            staged_dirty || scope_dirty
        } else {
            false
        };
        let worktree_clean = !executed_node_dirty && !post_fix_dirty;
        let receipt_path = cache_dir.join("receipts").join(format!("{}.json", staged_identity.tree_oid));
        let tree_oid = staged_identity.tree_oid;
        let require_receipt_signing = caller_env.get("LATTICE_SIGN_RECEIPTS").is_some_and(|v| env_str_truthy(v));
        let want_aspen_sign = caller_env.get("LATTICE_ASPEN_SIGN").is_some_and(|v| env_str_truthy(v));
        let proof_blake3 = compute_proof_attest_blake3(&tree_oid, &rel_display, &raw_workflow_revision, &passed_nodes);

        // ONLY sign receipts when ALL strictness & cleanliness invariants hold (`succeeded && strict
        // && run_sim && worktree_clean`), binding `timestamp_epoch_secs == signed_at_epoch_secs` and
        // separating native Ed25519 signing from optional Aspen co-signing.
        let (
            signature_alg,
            signer_pubkey_hex,
            ed25519_signature_hex,
            bao_root_blake3,
            signed_at_epoch_secs,
            aspen_signed_path,
        ) = if strict && run_sim && worktree_clean {
            let receipt_sig_input = SignedReceiptInput {
                tree_oid: &tree_oid,
                workflow_path: &rel_display,
                workflow_revision: &raw_workflow_revision,
                succeeded: true,
                strict,
                run_sim,
                worktree_clean,
                passed_nodes: &passed_nodes,
                skipped_nodes: &skipped_nodes,
                timestamp_epoch_secs: now_secs,
                proof_blake3: &proof_blake3,
                signed_at_epoch_secs: now_secs,
            };
            match sign_receipt_ed25519(&receipt_sig_input, None, Some(caller_env)) {
                Ok((sig, payload_bytes)) => {
                    let aspen_path = if want_aspen_sign {
                        let aspen_opts = AspenOptions::from_cli_and_env(None, None, None, None, Some(caller_env));
                        sign_payload_with_aspen(
                            &payload_bytes,
                            &sig.bao_root_blake3,
                            &cache_dir.join("aspen-receipts"),
                            &aspen_opts,
                            Some(caller_env),
                        )
                        .map_err(|error| format!("failed to Aspen co-sign pre-commit receipt: {error}"))?
                    } else {
                        None
                    };
                    (
                        Some(sig.signature_alg),
                        Some(sig.signer_pubkey_hex),
                        Some(sig.ed25519_signature_hex),
                        Some(sig.bao_root_blake3),
                        Some(sig.signed_at_epoch_secs),
                        aspen_path,
                    )
                }
                Err(error) => {
                    if require_receipt_signing || want_aspen_sign || is_key_security_error(&error) {
                        return Err(format!("failed to Ed25519-sign pre-commit receipt: {error}"));
                    }
                    eprintln!("lattice pre-commit: warning: skipping best-effort receipt signing: {error}");
                    (None, None, None, None, None, None)
                }
            }
        } else {
            (None, None, None, None, None, None)
        };
        let receipt = PreCommitReceipt {
            schema: PRE_COMMIT_RECEIPT_SCHEMA.to_owned(),
            tree_oid: tree_oid.clone(),
            workflow_path: rel_display.clone(),
            workflow_revision: raw_workflow_revision.clone(),
            succeeded: true,
            strict,
            run_sim,
            worktree_clean,
            passed_nodes,
            skipped_nodes,
            timestamp_epoch_secs: now_secs,
            signature_alg,
            signer_pubkey_hex,
            ed25519_signature_hex,
            bao_root_blake3,
            signed_at_epoch_secs,
            aspen_signed_path,
        };
        write_json_atomic(&receipt_path, &receipt)?;
        if strict
            && run_sim
            && worktree_clean
            && let Some(cas) = &shared_cas
        {
            let _ = cas.put_keyed_receipt(&tree_oid, &rel_display, &raw_workflow_revision, &receipt);
        }
        receipt_path_str = Some(receipt_path.display().to_string());
    } else {
        remove_stale_receipt(
            &cache_dir,
            shared_cas.as_ref(),
            &staged_identity.tree_oid,
            Some(&rel_display),
            Some(&raw_workflow_revision),
        );
        let mut parsed_violations = Vec::new();
        let mut combined_logs = String::new();
        for failed in &failed_nodes {
            let (stdout, stderr) = failed_shell_outputs
                .get(&NodeId(failed.node_id))
                .map(|(out, err)| (out.as_str(), err.as_str()))
                .unwrap_or(("", ""));
            if !stdout.is_empty() || !stderr.is_empty() {
                use std::fmt::Write as _;
                let _ = writeln!(combined_logs, "=== node {} ({}) ===", failed.node_id, failed.label);
                if !stdout.is_empty() {
                    let _ = writeln!(combined_logs, "--- stdout ---\n{stdout}");
                }
                if !stderr.is_empty() {
                    let _ = writeln!(combined_logs, "--- stderr ---\n{stderr}");
                }
            }
            parsed_violations.extend(parse_node_violations(
                &failed.label,
                stdout,
                stderr,
                &failed.error,
                scrub_secret_markers,
            ));
        }
        let (incident_path, bundle_path) = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
            tree_oid: staged_identity.tree_oid,
            staged_key: staged_identity.staged_key,
            workflow_path: rel_display.clone(),
            workflow_name: workflow.meta.name.clone(),
            workflow_revision: raw_workflow_revision,
            run_id: run_id.0,
            failed_nodes: failed_nodes.clone(),
            violations: parsed_violations,
            raw_logs: (!combined_logs.is_empty()).then_some(combined_logs),
            replay_hint,
        })?;
        incident_path_str = Some(incident_path.display().to_string());
        mneme_bundle_path_str = bundle_path;
    }

    Ok((
        PreCommitWorkflowRunReport {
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
            mneme_bundle_path: mneme_bundle_path_str,
        },
        restaged_during_fix,
        daemon_cache_hit,
    ))
}

fn evaluate_loaded_workflow(
    rel_path: &str,
    workflow: &crate::engine::workflow::Workflow,
    strict: bool,
    run_sim: bool,
) -> PreCommitFileReport {
    let validation_diags = validate_workflow(workflow);
    let lint_report = lint_workflow_with_options(workflow, LintOptions { strict });
    let revision = workflow_revision(workflow).ok().map(|rev| rev.content_hash.as_str().to_owned());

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

        let sim = simulate_workflow(workflow, SimulationMode::AllBranches {
            max_scenarios: DEFAULT_MAX_SCENARIOS,
        });
        sim_scenarios_run = Some(sim.scenarios_run);
        sim_deadlocked_scenarios = Some(sim.deadlocked_scenarios);
        if sim.deadlocked_scenarios > 0 {
            let deadlocked_nodes: BTreeSet<String> =
                sim.scenarios.iter().flat_map(|scenario| scenario.deadlocked_nodes.iter().cloned()).collect();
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

fn path_matches_classify_glob(path: &str, pattern: &str) -> bool {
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

fn path_matches_classify_clause(path: &str, clause: &str) -> bool {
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

fn path_matches_classify_spec(path: &str, spec: &str) -> bool {
    spec.split(',').any(|clause| path_matches_classify_clause(path, clause))
}

struct CapturedBuiltinOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

#[derive(clap::Parser, Debug)]
#[command(name = "pre-commit", no_binary_name = false)]
struct BuiltinPreCommitCli {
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

fn execute_schema_diff_captured(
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
        use std::fmt::Write as _;
        for change in report.changes.iter().filter(|c| c.breaking) {
            let _ = writeln!(
                stderr,
                "lattice pre-commit schema-diff [FAIL] {} {} [{}]: {}",
                change.file, change.pointer, change.kind, change.detail
            );
        }
    } else {
        use std::fmt::Write as _;
        let _ = writeln!(
            stdout,
            "lattice pre-commit schema-diff: {} ({} file(s), {} breaking, {} non-breaking)",
            report.status.to_uppercase(),
            report.checked_files.len(),
            report.breaking_count,
            report.non_breaking_count
        );
    }
    Ok(CapturedBuiltinOutput {
        stdout,
        stderr,
        exit_code: if failed { 1 } else { 0 },
    })
}

fn execute_claim_fence_captured(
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
        use std::fmt::Write as _;
        if let Some(note) = &report.note {
            let _ = writeln!(stdout, "lattice pre-commit claim-fence: INACTIVE ({note})");
        } else {
            stdout.push_str("lattice pre-commit claim-fence: INACTIVE (no scopes or KILN_SESSION_ID set)\n");
        }
    } else if report.passed {
        use std::fmt::Write as _;
        let _ = writeln!(
            stdout,
            "lattice pre-commit claim-fence: PASS ({} staged file(s) inside {} scope(s))",
            report.staged_count,
            report.scopes.len()
        );
    } else {
        use std::fmt::Write as _;
        for path in &report.outside_fence {
            let _ =
                writeln!(stderr, "lattice pre-commit claim-fence [FAIL]: staged file outside claimed fence: {path}");
        }
    }
    Ok(CapturedBuiltinOutput {
        stdout,
        stderr,
        exit_code: if report.passed { 0 } else { 1 },
    })
}

fn execute_builtin_pre_commit_in_process(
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

fn run_classify(args: &PreCommitClassifyArgs, fallback_repo: Option<&Path>) -> Result<bool, String> {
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

fn execute_classify_captured(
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

fn read_staged_blob_bytes_with_env(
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

fn compile_hygiene_regex(label: &str, pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|error| format!("invalid regex for '{label}': {error}"))
}

struct HygieneCompiledRules {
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

fn byte_offset_to_line(text: &str, offset: usize) -> usize {
    let clamped = offset.min(text.len());
    text.as_bytes()[..clamped].iter().filter(|&&b| b == b'\n').count() + 1
}

fn is_placeholder_secret_value(raw: &str) -> bool {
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

fn is_plaintext_vault_keyfile_path(rel_path: &str) -> bool {
    let lower_name = Path::new(rel_path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if !lower_name.ends_with(".key") {
        return false;
    }
    if lower_name.contains(".sops.") || lower_name.contains(".enc.") || lower_name.contains(".age.") {
        return false;
    }
    lower_name.contains("aspen") || lower_name.contains("vault")
}

fn find_toml_key_line(text: &str, key: &str) -> usize {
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

fn walk_secretspec_value(rel_path: &str, text: &str, value: &toml::Value, violations: &mut Vec<HygieneViolationJson>) {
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

fn scan_secretspec_toml(rel_path: &str, text: &str, violations: &mut Vec<HygieneViolationJson>) {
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

fn is_nickel_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn skip_nickel_ws_and_comments(bytes: &[u8], idx: &mut usize, line: &mut usize) {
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

fn try_skip_nickel_multiline_string(bytes: &[u8], idx: &mut usize, line: &mut usize) -> bool {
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

fn skip_nickel_quoted_string(bytes: &[u8], idx: &mut usize, line: &mut usize) -> String {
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

fn is_field_assignment_ahead(bytes: &[u8], mut idx: usize, mut line: usize) -> bool {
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

fn scan_workflow_secret_env(rel_path: &str, text: &str, violations: &mut Vec<HygieneViolationJson>) {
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
            let start = idx;
            while idx < bytes.len() && is_nickel_ident_byte(bytes[idx]) {
                idx += 1;
            }
            let ident = &text[start..idx];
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
                                    let key_start = idx;
                                    while idx < bytes.len() && is_nickel_ident_byte(bytes[idx]) {
                                        idx += 1;
                                    }
                                    let field_ident = &text[key_start..idx];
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

fn scan_hygiene_blob(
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

fn parse_hunk_range(token: &str) -> Option<(usize, usize)> {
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
fn parse_hunk_header(header: &str) -> Option<(usize, usize, usize)> {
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

struct DiffRatchetConfig<'a> {
    repo_root: &'a Path,
    git_env: &'a BTreeMap<String, String>,
    prefix: &'a str,
    check_clippy: bool,
    check_unsafe: bool,
    clippy_re: &'a Regex,
    unsafe_re: &'a Regex,
    exclude_paths: &'a [String],
}

fn scan_diff_ratchet(cfg: &DiffRatchetConfig<'_>, violations: &mut Vec<HygieneViolationJson>) -> Result<(), String> {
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

fn run_hygiene(args: &PreCommitHygieneArgs, fallback_repo: Option<&Path>, parent_json: bool) -> Result<bool, String> {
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

fn execute_hygiene_captured(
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
        use std::fmt::Write as _;
        let _ = writeln!(
            stderr,
            "lattice pre-commit hygiene [FAIL] {}:{} [{}]: {}",
            violation.path, violation.line, violation.rule, violation.message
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
        return Err(format!("git rev-parse HEAD^{{tree}} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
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
    signed: bool,
    signer_pubkey_hex: Option<String>,
    bao_root_blake3: Option<String>,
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
        signed,
        signature_verified: false,
        signer_pubkey_hex,
        bao_root_blake3,
    };
    emit_verify_receipt_report(as_json, &report)?;
    Ok(false)
}

struct VerifyReceiptInput<'a> {
    repo: Option<&'a Path>,
    tree: Option<&'a str>,
    gates: &'a [String],
    max_age_secs: u64,
    cache_dir: Option<&'a Path>,
    workflow: Option<&'a Path>,
    shared_cas: Option<&'a Path>,
    no_shared_cas: bool,
    require_signed: bool,
    trusted_pubkeys: &'a [String],
    verify_aspen: bool,
    aspen_opts: &'a AspenOptions,
}

struct VerifiedReceiptOutcome {
    verified: bool,
    tree_oid: String,
    workflow_path: String,
    workflow_revision: String,
    receipt_path: PathBuf,
    age_secs: Option<u64>,
    reason: Option<String>,
    passed_nodes: Vec<String>,
    skipped_nodes: Vec<String>,
    signed: bool,
    signature_verified: bool,
    signer_pubkey_hex: Option<String>,
    bao_root_blake3: Option<String>,
}

/// Compute canonical `blake3:<64hex>` proof attestation over
/// `(tree_oid, workflow_path, workflow_revision, sorted passed_nodes)`.
#[must_use]
pub fn compute_proof_attest_blake3(
    tree_oid: &str,
    workflow_path: &str,
    workflow_revision: &str,
    passed_nodes: &[String],
) -> String {
    let mut canonical_nodes: Vec<&str> = passed_nodes.iter().map(String::as_str).collect();
    canonical_nodes.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit-proof-attest.v1\0");
    hasher.update(tree_oid.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(workflow_path.trim().trim_start_matches("./").as_bytes());
    hasher.update(b"\0");
    hasher.update(workflow_revision.trim().as_bytes());
    hasher.update(b"\0");
    for node in canonical_nodes {
        hasher.update(node.as_bytes());
        hasher.update(b"\0");
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn read_regular_nofollow_string(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    Ok(content)
}

#[allow(clippy::too_many_arguments)]
fn verify_single_receipt_path(
    receipt_path: &Path,
    tree_oid: &str,
    expected_workflow_path: &str,
    target_wf_err: Option<&str>,
    expected_rev: &str,
    input: &VerifyReceiptInput<'_>,
    effective_trusted_pubkeys: &[String],
    must_be_signed: bool,
) -> VerifiedReceiptOutcome {
    let fail_with = |age_secs: Option<u64>,
                     passed_nodes: Vec<String>,
                     skipped_nodes: Vec<String>,
                     wf_rev: String,
                     reason: String| {
        VerifiedReceiptOutcome {
            verified: false,
            tree_oid: tree_oid.to_owned(),
            workflow_path: expected_workflow_path.to_owned(),
            workflow_revision: wf_rev,
            receipt_path: receipt_path.to_path_buf(),
            age_secs,
            reason: Some(reason),
            passed_nodes,
            skipped_nodes,
            signed: false,
            signature_verified: false,
            signer_pubkey_hex: None,
            bao_root_blake3: None,
        }
    };

    if !receipt_path.is_file() {
        return fail_with(
            None,
            Vec::new(),
            Vec::new(),
            expected_rev.to_owned(),
            format!("receipt not found at {}", receipt_path.display()),
        );
    }

    let raw = match read_regular_nofollow_string(receipt_path) {
        Ok(text) => text,
        Err(error) => {
            return fail_with(
                None,
                Vec::new(),
                Vec::new(),
                expected_rev.to_owned(),
                format!("failed to read receipt: {error}"),
            );
        }
    };
    let receipt: PreCommitReceipt = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            return fail_with(
                None,
                Vec::new(),
                Vec::new(),
                expected_rev.to_owned(),
                format!("invalid receipt JSON: {error}"),
            );
        }
    };

    if receipt.schema != PRE_COMMIT_RECEIPT_SCHEMA {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("unexpected receipt schema '{}'", receipt.schema),
        );
    }
    if receipt.tree_oid != tree_oid {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("receipt tree_oid '{}' does not match requested tree", receipt.tree_oid),
        );
    }
    if !receipt.succeeded {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt indicates pre-commit workflow did not succeed".to_owned(),
        );
    }
    if !receipt.strict {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt was generated without strict validation (--no-strict)".to_owned(),
        );
    }
    if !receipt.run_sim {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt was generated without branch simulation (--no-sim)".to_owned(),
        );
    }
    if !receipt.worktree_clean {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt was generated against a dirty working tree in a checked scope".to_owned(),
        );
    }

    let now_secs = current_epoch_secs();
    if receipt.timestamp_epoch_secs > now_secs.saturating_add(RECEIPT_FUTURE_SKEW_SECS) {
        return fail_with(
            None,
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt timestamp is in the future".to_owned(),
        );
    }
    let age_secs = now_secs.saturating_sub(receipt.timestamp_epoch_secs);
    if age_secs > input.max_age_secs {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("receipt expired: age {}s exceeds max_age_secs {}s", age_secs, input.max_age_secs),
        );
    }

    let receipt_workflow_path = receipt.workflow_path.trim().trim_start_matches("./");
    if receipt_workflow_path != expected_workflow_path {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!(
                "receipt workflow_path '{}' does not match expected '{}'",
                receipt.workflow_path, expected_workflow_path
            ),
        );
    }

    if let Some(error) = target_wf_err {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            format!("failed to load target workflow '{expected_workflow_path}': {error}"),
        );
    }
    if expected_rev.is_empty() || expected_rev != receipt.workflow_revision {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision.clone(),
            format!("workflow_revision drift: receipt '{}' != target tree '{expected_rev}'", receipt.workflow_revision),
        );
    }

    for gate in input.gates {
        if !receipt.passed_nodes.iter().any(|node| node == gate) {
            return fail_with(
                Some(age_secs),
                receipt.passed_nodes,
                receipt.skipped_nodes,
                receipt.workflow_revision,
                format!("required gate '{gate}' not present in receipt passed_nodes"),
            );
        }
    }

    // Cryptographic signature verification: ALWAYS verify fail-closed whenever signature metadata
    // is present on the receipt, and fail closed on unsigned receipts when `--require-signed`,
    // `--trusted-pubkey`, or `--verify-aspen` is requested.
    let has_any_sig = receipt.signature_alg.is_some()
        || receipt.signer_pubkey_hex.is_some()
        || receipt.ed25519_signature_hex.is_some()
        || receipt.bao_root_blake3.is_some()
        || receipt.signed_at_epoch_secs.is_some()
        || receipt.aspen_signed_path.is_some();

    let (signed, signature_verified, signer_pubkey_hex, bao_root_blake3) = if has_any_sig {
        let (Some(sig_alg), Some(pubkey_hex), Some(sig_hex), Some(bao_root), Some(signed_at)) = (
            receipt.signature_alg.clone(),
            receipt.signer_pubkey_hex.clone(),
            receipt.ed25519_signature_hex.clone(),
            receipt.bao_root_blake3.clone(),
            receipt.signed_at_epoch_secs,
        ) else {
            return fail_with(
                Some(age_secs),
                receipt.passed_nodes,
                receipt.skipped_nodes,
                receipt.workflow_revision,
                "receipt contains incomplete cryptographic signature metadata".to_owned(),
            );
        };
        if receipt.timestamp_epoch_secs != signed_at {
            return VerifiedReceiptOutcome {
                verified: false,
                tree_oid: tree_oid.to_owned(),
                workflow_path: expected_workflow_path.to_owned(),
                workflow_revision: receipt.workflow_revision,
                receipt_path: receipt_path.to_path_buf(),
                age_secs: Some(age_secs),
                reason: Some(
                    "receipt timestamp_epoch_secs does not match signed_at_epoch_secs (tampered timestamp)".to_owned(),
                ),
                passed_nodes: receipt.passed_nodes,
                skipped_nodes: receipt.skipped_nodes,
                signed: true,
                signature_verified: false,
                signer_pubkey_hex: Some(pubkey_hex),
                bao_root_blake3: Some(bao_root),
            };
        }
        let proof_blake3 = compute_proof_attest_blake3(
            &receipt.tree_oid,
            &receipt.workflow_path,
            &receipt.workflow_revision,
            &receipt.passed_nodes,
        );
        let sig_input = SignedReceiptInput {
            tree_oid: &receipt.tree_oid,
            workflow_path: &receipt.workflow_path,
            workflow_revision: &receipt.workflow_revision,
            succeeded: receipt.succeeded,
            strict: receipt.strict,
            run_sim: receipt.run_sim,
            worktree_clean: receipt.worktree_clean,
            passed_nodes: &receipt.passed_nodes,
            skipped_nodes: &receipt.skipped_nodes,
            timestamp_epoch_secs: receipt.timestamp_epoch_secs,
            proof_blake3: &proof_blake3,
            signed_at_epoch_secs: signed_at,
        };
        match verify_signed_receipt_payload(
            &sig_input,
            &sig_alg,
            &pubkey_hex,
            &sig_hex,
            &bao_root,
            receipt.aspen_signed_path.as_deref(),
            effective_trusted_pubkeys,
            input.verify_aspen,
            input.aspen_opts,
            None,
        ) {
            Ok(true) => (true, true, Some(pubkey_hex), Some(bao_root)),
            Ok(false) => {
                return VerifiedReceiptOutcome {
                    verified: false,
                    tree_oid: tree_oid.to_owned(),
                    workflow_path: expected_workflow_path.to_owned(),
                    workflow_revision: receipt.workflow_revision,
                    receipt_path: receipt_path.to_path_buf(),
                    age_secs: Some(age_secs),
                    reason: Some("receipt Ed25519/Aspen cryptographic signature verification failed".to_owned()),
                    passed_nodes: receipt.passed_nodes,
                    skipped_nodes: receipt.skipped_nodes,
                    signed: true,
                    signature_verified: false,
                    signer_pubkey_hex: Some(pubkey_hex),
                    bao_root_blake3: Some(bao_root),
                };
            }
            Err(error) => {
                return VerifiedReceiptOutcome {
                    verified: false,
                    tree_oid: tree_oid.to_owned(),
                    workflow_path: expected_workflow_path.to_owned(),
                    workflow_revision: receipt.workflow_revision,
                    receipt_path: receipt_path.to_path_buf(),
                    age_secs: Some(age_secs),
                    reason: Some(format!("receipt cryptographic verification error: {error}")),
                    passed_nodes: receipt.passed_nodes,
                    skipped_nodes: receipt.skipped_nodes,
                    signed: true,
                    signature_verified: false,
                    signer_pubkey_hex: Some(pubkey_hex),
                    bao_root_blake3: Some(bao_root),
                };
            }
        }
    } else if must_be_signed {
        return fail_with(
            Some(age_secs),
            receipt.passed_nodes,
            receipt.skipped_nodes,
            receipt.workflow_revision,
            "receipt is unsigned but cryptographic signature verification was required".to_owned(),
        );
    } else {
        (false, false, None, None)
    };

    VerifiedReceiptOutcome {
        verified: true,
        tree_oid: tree_oid.to_owned(),
        workflow_path: expected_workflow_path.to_owned(),
        workflow_revision: receipt.workflow_revision,
        receipt_path: receipt_path.to_path_buf(),
        age_secs: Some(age_secs),
        reason: None,
        passed_nodes: receipt.passed_nodes,
        skipped_nodes: receipt.skipped_nodes,
        signed,
        signature_verified,
        signer_pubkey_hex,
        bao_root_blake3,
    }
}

fn verify_receipt_core(input: &VerifyReceiptInput<'_>) -> Result<VerifiedReceiptOutcome, String> {
    let repo_root = resolve_repo_root(input.repo)?;
    let tree_oid = resolve_head_tree_oid(&repo_root, input.tree)?;
    let cache_dir = resolve_pre_commit_cache_dir(&repo_root, input.cache_dir)?;

    let expected_target = classify_workflow_target(&repo_root, input.workflow);
    let expected_workflow_path = expected_target.display_path();
    let target_wf_res = match &expected_target {
        WorkflowTarget::RepoRelative(rel) => load_workflow_from_tree(&repo_root, &tree_oid, rel),
        WorkflowTarget::External(abs) => load_workflow_from_nickel_file(abs),
    };
    let expected_rev = target_wf_res
        .as_ref()
        .ok()
        .and_then(|wf| workflow_revision(wf).ok())
        .map(|rev| rev.content_hash.as_str().to_owned())
        .unwrap_or_default();
    let target_wf_err = target_wf_res.as_ref().err().map(String::as_str);

    let local_receipt_path = cache_dir.join("receipts").join(format!("{tree_oid}.json"));
    let local_matches_workflow = local_receipt_path.is_file()
        && read_regular_nofollow_string(&local_receipt_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PreCommitReceipt>(&raw).ok())
            .is_some_and(|r| r.workflow_path.trim().trim_start_matches("./") == expected_workflow_path);

    let cas_candidate = resolve_shared_cas_dir(input.shared_cas, input.no_shared_cas, None)
        .map(SharedPreCommitCas::new)
        .and_then(|cas| {
            if !expected_rev.is_empty() {
                cas.get_keyed_receipt_path_if_exists(&tree_oid, &expected_workflow_path, &expected_rev)
            } else {
                cas.get_receipt_path_if_exists(&tree_oid)
            }
        });

    let must_be_signed = input.require_signed || !input.trusted_pubkeys.is_empty() || input.verify_aspen;
    let effective_trusted_pubkeys = if must_be_signed {
        let resolved =
            resolve_effective_trusted_pubkeys(input.trusted_pubkeys, None, None).map_err(|error| error.to_string())?;
        if resolved.is_empty() {
            let primary_path = if local_matches_workflow {
                local_receipt_path
            } else {
                cas_candidate.unwrap_or(local_receipt_path)
            };
            return Ok(VerifiedReceiptOutcome {
                verified: false,
                tree_oid,
                workflow_path: expected_workflow_path,
                workflow_revision: expected_rev,
                receipt_path: primary_path,
                age_secs: None,
                reason: Some(format!(
                    "cryptographic signature verification required (--require-signed / --verify-aspen) but no trusted Ed25519 keys are configured (pass --trusted-pubkey, set {LATTICE_TRUSTED_PUBKEYS_ENV}, or initialize a local host signing key)"
                )),
                passed_nodes: Vec::new(),
                skipped_nodes: Vec::new(),
                signed: false,
                signature_verified: false,
                signer_pubkey_hex: None,
                bao_root_blake3: None,
            });
        }
        resolved
    } else {
        Vec::new()
    };

    if local_matches_workflow {
        let local_outcome = verify_single_receipt_path(
            &local_receipt_path,
            &tree_oid,
            &expected_workflow_path,
            target_wf_err,
            &expected_rev,
            input,
            &effective_trusted_pubkeys,
            must_be_signed,
        );
        if local_outcome.verified {
            return Ok(local_outcome);
        }
        if let Some(cas_path) = cas_candidate.as_deref()
            && cas_path != local_receipt_path
        {
            let cas_outcome = verify_single_receipt_path(
                cas_path,
                &tree_oid,
                &expected_workflow_path,
                target_wf_err,
                &expected_rev,
                input,
                &effective_trusted_pubkeys,
                must_be_signed,
            );
            if cas_outcome.verified {
                return Ok(cas_outcome);
            }
        }
        return Ok(local_outcome);
    }

    if let Some(cas_path) = cas_candidate.as_deref() {
        return Ok(verify_single_receipt_path(
            cas_path,
            &tree_oid,
            &expected_workflow_path,
            target_wf_err,
            &expected_rev,
            input,
            &effective_trusted_pubkeys,
            must_be_signed,
        ));
    }

    Ok(verify_single_receipt_path(
        &local_receipt_path,
        &tree_oid,
        &expected_workflow_path,
        target_wf_err,
        &expected_rev,
        input,
        &effective_trusted_pubkeys,
        must_be_signed,
    ))
}

fn run_verify_receipt(
    args: &PreCommitVerifyReceiptArgs,
    fallback_repo: Option<&Path>,
    fallback_cache_dir: Option<&Path>,
    fallback_workflow: Option<&Path>,
    fallback_shared_cas: Option<&Path>,
    parent_no_shared_cas: bool,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let aspen_opts = AspenOptions::from_cli_and_env(
        args.aspen_key.as_deref(),
        args.aspen_key_ledger.as_deref(),
        args.aspen_trust_root.as_deref(),
        args.aspen_signer.as_deref(),
        None,
    );
    let outcome = verify_receipt_core(&VerifyReceiptInput {
        repo: args.repo.as_deref().or(fallback_repo),
        tree: args.tree.as_deref(),
        gates: &args.gates,
        max_age_secs: args.max_age_secs,
        cache_dir: args.cache_dir.as_deref().or(fallback_cache_dir),
        workflow: args.workflow.as_deref().or(fallback_workflow),
        shared_cas: args.shared_cas.as_deref().or(fallback_shared_cas),
        no_shared_cas: args.no_shared_cas || parent_no_shared_cas,
        require_signed: args.require_signed,
        trusted_pubkeys: &args.trusted_pubkeys,
        verify_aspen: args.verify_aspen,
        aspen_opts: &aspen_opts,
    })?;

    if !outcome.verified {
        return verify_receipt_failure(
            as_json,
            outcome.tree_oid,
            &outcome.receipt_path,
            outcome.age_secs,
            outcome.passed_nodes,
            outcome.skipped_nodes,
            outcome.signed,
            outcome.signer_pubkey_hex,
            outcome.bao_root_blake3,
            outcome.reason.unwrap_or_else(|| "receipt verification failed".to_owned()),
        );
    }

    let report = PreCommitVerifyReceiptReport {
        schema: PRE_COMMIT_VERIFY_RECEIPT_SCHEMA,
        verified: true,
        tree_oid: outcome.tree_oid,
        receipt_path: outcome.receipt_path.display().to_string(),
        age_secs: outcome.age_secs,
        reason: None,
        passed_nodes: outcome.passed_nodes,
        skipped_nodes: outcome.skipped_nodes,
        signed: outcome.signed,
        signature_verified: outcome.signature_verified,
        signer_pubkey_hex: outcome.signer_pubkey_hex,
        bao_root_blake3: outcome.bao_root_blake3,
    };
    emit_verify_receipt_report(as_json, &report)?;
    Ok(true)
}

fn run_proof_attest(
    args: &PreCommitProofAttestArgs,
    fallback_repo: Option<&Path>,
    fallback_cache_dir: Option<&Path>,
    fallback_workflow: Option<&Path>,
    fallback_shared_cas: Option<&Path>,
    parent_no_shared_cas: bool,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let aspen_opts = AspenOptions::from_cli_and_env(
        args.aspen_key.as_deref(),
        args.aspen_key_ledger.as_deref(),
        args.aspen_trust_root.as_deref(),
        args.aspen_signer.as_deref(),
        None,
    );
    let outcome = verify_receipt_core(&VerifyReceiptInput {
        repo: args.repo.as_deref().or(fallback_repo),
        tree: args.tree.as_deref(),
        gates: &args.gates,
        max_age_secs: args.max_age_secs,
        cache_dir: args.cache_dir.as_deref().or(fallback_cache_dir),
        workflow: args.workflow.as_deref().or(fallback_workflow),
        shared_cas: args.shared_cas.as_deref().or(fallback_shared_cas),
        no_shared_cas: args.no_shared_cas || parent_no_shared_cas,
        require_signed: args.require_signed,
        trusted_pubkeys: &args.trusted_pubkeys,
        verify_aspen: args.verify_aspen,
        aspen_opts: &aspen_opts,
    })?;

    let proof_blake3 = outcome.verified.then(|| {
        compute_proof_attest_blake3(
            &outcome.tree_oid,
            &outcome.workflow_path,
            &outcome.workflow_revision,
            &outcome.passed_nodes,
        )
    });

    let want_aspen_sign = args.aspen_sign || std::env::var("LATTICE_ASPEN_SIGN").is_ok_and(|v| env_str_truthy(&v));
    let want_sign = args.sign
        || want_aspen_sign
        || args.key.is_some()
        || std::env::var("LATTICE_SIGN_RECEIPTS").is_ok_and(|v| env_str_truthy(&v));

    let signed_envelope = if let Some(proof_hash) = proof_blake3.as_deref()
        && want_sign
    {
        let aspen_out_dir = outcome
            .receipt_path
            .parent()
            .and_then(Path::parent)
            .map(|store_dir| store_dir.join("aspen-receipts"));
        let env = sign_proof_payload_with_options(
            &outcome.tree_oid,
            &outcome.workflow_path,
            &outcome.workflow_revision,
            &outcome.passed_nodes,
            proof_hash,
            args.key.as_deref(),
            want_aspen_sign,
            aspen_out_dir.as_deref(),
            &aspen_opts,
            None,
        )
        .map_err(|error| format!("failed to sign proof attestation: {error}"))?;
        Some(env)
    } else {
        None
    };

    let report = PreCommitProofAttestReport {
        schema: PRE_COMMIT_PROOF_ATTEST_SCHEMA.to_owned(),
        verified: outcome.verified,
        tree_oid: outcome.tree_oid,
        workflow_path: outcome.workflow_path,
        workflow_revision: outcome.workflow_revision,
        proof_blake3,
        passed_nodes: outcome.passed_nodes,
        skipped_nodes: outcome.skipped_nodes,
        receipt_path: outcome.receipt_path.display().to_string(),
        age_secs: outcome.age_secs,
        reason: outcome.reason,
        signed_envelope,
    };

    if as_json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize proof-attest JSON: {error}"))?;
        println!("{text}");
    } else if report.verified {
        let sig_note = match &report.signed_envelope {
            Some(env) => format!(
                ", signed={} ({})",
                env.signature_alg,
                &env.signer_pubkey_hex[..env.signer_pubkey_hex.len().min(12)]
            ),
            None => String::new(),
        };
        println!(
            "lattice pre-commit proof-attest: PASS (tree={}, proof={}, passed_nodes={}{sig_note})",
            report.tree_oid,
            report.proof_blake3.as_deref().unwrap_or(""),
            report.passed_nodes.len()
        );
    } else {
        eprintln!(
            "lattice pre-commit proof-attest: FAIL (tree={}): {}",
            report.tree_oid,
            report.reason.as_deref().unwrap_or("proof attestation failed")
        );
    }

    Ok(report.verified)
}

fn run_cas_share_command(
    args: &PreCommitCasShareArgs,
    fallback_shared_cas: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let mut forwarded = args.clone();
    forwarded.json = forwarded.json || parent_json;

    let resolved_cas = resolve_shared_cas_dir(args.cas_dir.as_deref().or(fallback_shared_cas), false, None);
    if forwarded.cas_dir.is_none() {
        forwarded.cas_dir = resolved_cas.clone();
    }

    let bundle_path = match &args.bundle {
        Some(existing) => existing.clone(),
        None => {
            let cas_dir = resolved_cas
                .ok_or_else(|| "unable to resolve shared CAS directory (pass --cas-dir or --bundle)".to_owned())?;
            let out_path = args.out.clone().unwrap_or_else(|| cas_dir.join("bundles").join("shared-cas-bundle.json"));
            export_shared_cas_bundle(&cas_dir, &out_path)?;
            out_path
        }
    };

    run_cas_share_with_bundle(&forwarded, &bundle_path)
        .map(|code| code == 0)
        .map_err(|error| error.to_string())
}

fn run_cas_pull_command(
    args: &PreCommitCasPullArgs,
    fallback_shared_cas: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let as_json = args.json || parent_json;
    let cas_dir = resolve_shared_cas_dir(args.cas_dir.as_deref().or(fallback_shared_cas), false, None)
        .ok_or_else(|| "unable to resolve shared CAS directory (pass --cas-dir)".to_owned())?;

    let mut forwarded = args.clone();
    forwarded.json = as_json;
    if forwarded.cas_dir.is_none() {
        forwarded.cas_dir = Some(cas_dir.clone());
    }

    let (bundle_path, verification) = pull_cas_bundle(&forwarded).map_err(|error| error.to_string())?;

    let import = if args.range.is_none() {
        let inner_bundle = unwrap_signed_cas_bundle_value(&bundle_path).map_err(|error| error.to_string())?;
        Some(import_shared_cas_bundle_value(&cas_dir, &bundle_path, inner_bundle)?)
    } else {
        None
    };

    if as_json {
        let report = PreCommitCasPullReport {
            schema: PRE_COMMIT_CAS_PULL_SCHEMA,
            cas_dir: cas_dir.display().to_string(),
            verification,
            import,
        };
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize cas-pull JSON: {error}"))?;
        println!("{text}");
    } else if let Some(imp) = import {
        println!(
            "lattice pre-commit cas-pull: PASS (bao={}, signed={}, imported {} node(s), {} receipt(s) into {})",
            &verification.bao_root_blake3[..verification.bao_root_blake3.len().min(16)],
            verification.signed,
            imp.imported_nodes,
            imp.imported_receipts,
            imp.cas_dir
        );
    } else {
        println!(
            "lattice pre-commit cas-pull: PASS (range slice {} bytes, bao={}, signed={})",
            verification.total_bytes,
            &verification.bao_root_blake3[..verification.bao_root_blake3.len().min(16)],
            verification.signed
        );
    }

    Ok(true)
}

fn normalize_repo_rel_path(raw: &str, flag_name: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("invalid {flag_name} '{raw}': path must not be empty"));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(format!("invalid {flag_name} '{raw}': expected repo-relative path"));
    }
    let mut parts = Vec::new();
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

fn run_nickel_check(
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

fn execute_nickel_check_captured(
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
                use std::fmt::Write as _;
                failed += 1;
                let _ = writeln!(stderr, "lattice pre-commit nickel-check [FAIL] {rel} (typecheck): {err}");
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
                use std::fmt::Write as _;
                failed += 1;
                let _ = writeln!(stderr, "lattice pre-commit nickel-check [FAIL] {rel} (eval): {err}");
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

fn normalized_workflow_dirs(explicit: &[String]) -> Vec<String> {
    if explicit.is_empty() {
        return vec!["workflows".to_owned()];
    }
    explicit.iter().map(|d| d.trim().trim_matches('/').to_owned()).filter(|d| !d.is_empty()).collect()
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
    let file_name = Path::new(rel_path).file_name().and_then(|n| n.to_str()).unwrap_or("");
    matches!(
        file_name,
        "shared.ncl" | "common.ncl" | "lib.ncl" | "helpers.ncl" | "prelude.ncl" | "pre-commit-prelude.ncl"
    ) || rel_path.contains("/lib/")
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
    static IMPORT_RE: OnceLock<Regex> = OnceLock::new();
    let import_re = IMPORT_RE.get_or_init(|| Regex::new(r#"\bimport\s*""#).expect("valid import regex"));
    import_re.is_match(source) || source.contains("agent_prompt_file") || source.contains("operation_pack")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NickelStringMode {
    DoubleQuoted,
    Multiline { percents: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NickelInterpFrame {
    mode: NickelStringMode,
    brace_depth: usize,
}

fn is_nickel_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'\'')
}

fn match_nickel_multiline_open(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    if bytes.get(index) != Some(&b'm') {
        return None;
    }
    let mut cursor = index + 1;
    let mut percents = 0usize;
    while bytes.get(cursor) == Some(&b'%') {
        percents += 1;
        cursor += 1;
    }
    if percents > 0 && bytes.get(cursor) == Some(&b'"') {
        Some((percents, cursor + 1))
    } else {
        None
    }
}

fn bytes_have_repeated(bytes: &[u8], start: usize, count: usize, expected: u8) -> bool {
    bytes
        .get(start..start.saturating_add(count))
        .is_some_and(|slice| slice.len() == count && slice.iter().all(|&b| b == expected))
}

fn scan_double_quoted_segment(bytes: &[u8], mut index: usize) -> (usize, bool) {
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = (index + 2).min(bytes.len()),
            b'"' => return (index + 1, false),
            b'%' if bytes.get(index + 1) == Some(&b'{') => return (index + 2, true),
            _ => index += 1,
        }
    }
    (bytes.len(), false)
}

fn scan_multiline_segment(bytes: &[u8], mut index: usize, percents: usize) -> (usize, bool) {
    while index < bytes.len() {
        if bytes[index] == b'"' && bytes_have_repeated(bytes, index + 1, percents, b'%') {
            return (index + 1 + percents, false);
        }
        if bytes[index] == b'%'
            && bytes_have_repeated(bytes, index, percents, b'%')
            && bytes.get(index + percents) == Some(&b'{')
        {
            return (index + percents + 1, true);
        }
        index += 1;
    }
    (bytes.len(), false)
}

fn advance_into_string(
    bytes: &[u8],
    start: usize,
    mode: NickelStringMode,
    interp_stack: &mut Vec<NickelInterpFrame>,
) -> usize {
    let (next_index, entered_interp) = match mode {
        NickelStringMode::DoubleQuoted => scan_double_quoted_segment(bytes, start),
        NickelStringMode::Multiline { percents } => scan_multiline_segment(bytes, start, percents),
    };
    if entered_interp {
        interp_stack.push(NickelInterpFrame { mode, brace_depth: 0 });
    }
    next_index
}

fn parse_static_double_quoted_string(source: &str, quote_index: usize) -> Option<(String, usize)> {
    let bytes = source.as_bytes();
    if bytes.get(quote_index) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut index = quote_index + 1;
    let mut seg_start = index;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                out.push_str(&source[seg_start..index]);
                return Some((out, index + 1));
            }
            b'%' if bytes.get(index + 1) == Some(&b'{') => return None,
            b'\\' => {
                out.push_str(&source[seg_start..index]);
                let escaped = source[index + 1..].chars().next()?;
                match escaped {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '%' => out.push('%'),
                    other => out.push(other),
                }
                index += 1 + escaped.len_utf8();
                seg_start = index;
            }
            _ => index += 1,
        }
    }
    None
}

fn handle_nickel_closing_brace(
    bytes: &[u8],
    brace_index: usize,
    interp_stack: &mut Vec<NickelInterpFrame>,
) -> (usize, u8) {
    let Some(top) = interp_stack.last_mut() else {
        return (brace_index + 1, b'}');
    };
    if top.brace_depth > 0 {
        top.brace_depth -= 1;
        return (brace_index + 1, b'}');
    }
    let mode = top.mode;
    interp_stack.pop();
    let next_index = advance_into_string(bytes, brace_index + 1, mode, interp_stack);
    (next_index, b'"')
}

fn scan_nickel_ident_or_import(
    source: &str,
    start: usize,
    prev_sig_byte: Option<u8>,
    imports: &mut Vec<String>,
) -> (usize, u8) {
    let bytes = source.as_bytes();
    let mut end = start + 1;
    while end < bytes.len() && is_nickel_ident_char(bytes[end]) {
        end += 1;
    }
    let ident = &source[start..end];
    if ident == "import" && !matches!(prev_sig_byte, Some(b'.' | b'\'')) {
        let mut lookahead = end;
        let mut line = 1usize;
        skip_nickel_ws_and_comments(bytes, &mut lookahead, &mut line);
        if let Some((raw_path, next_index)) = parse_static_double_quoted_string(source, lookahead) {
            if !raw_path.is_empty() {
                imports.push(raw_path);
            }
            return (next_index, b'"');
        }
    }
    (end, b'a')
}

/// Extract static `import "..."` string literals from Nickel source text while skipping
/// `#` comments, string literals, multiline `m%"..."%` strings, and non-keyword identifiers.
fn extract_nickel_relative_imports(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut imports = Vec::new();
    let mut interp_stack: Vec<NickelInterpFrame> = Vec::new();
    let mut index = 0usize;
    let mut prev_sig_byte: Option<u8> = None;

    while index < bytes.len() {
        let b = bytes[index];
        if b.is_ascii_whitespace() {
            index += 1;
        } else if b == b'#' {
            let mut line = 1usize;
            skip_nickel_ws_and_comments(bytes, &mut index, &mut line);
        } else if b == b'"' {
            index = advance_into_string(bytes, index + 1, NickelStringMode::DoubleQuoted, &mut interp_stack);
            prev_sig_byte = Some(b'"');
        } else if let Some((percents, content_start)) = match_nickel_multiline_open(bytes, index) {
            index = advance_into_string(
                bytes,
                content_start,
                NickelStringMode::Multiline { percents },
                &mut interp_stack,
            );
            prev_sig_byte = Some(b'"');
        } else if b == b'{' {
            if let Some(top) = interp_stack.last_mut() {
                top.brace_depth += 1;
            }
            prev_sig_byte = Some(b'{');
            index += 1;
        } else if b == b'}' {
            let (next_index, sig) = handle_nickel_closing_brace(bytes, index, &mut interp_stack);
            index = next_index;
            prev_sig_byte = Some(sig);
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let (next_index, sig) = scan_nickel_ident_or_import(source, index, prev_sig_byte, &mut imports);
            index = next_index;
            prev_sig_byte = Some(sig);
        } else {
            prev_sig_byte = Some(b);
            index += 1;
        }
    }

    imports
}

fn normalize_repo_relative_segments(raw_path: &str) -> Option<Vec<String>> {
    if raw_path.is_empty()
        || raw_path.starts_with('/')
        || raw_path.starts_with('\\')
        || Path::new(raw_path).is_absolute()
    {
        return None;
    }
    let mut segments: Vec<String> = Vec::new();
    for component in Path::new(raw_path).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(seg) => segments.push(seg.to_str()?.to_owned()),
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(segments)
}

fn resolve_relative_nickel_import(importer_rel_path: &str, import_literal: &str) -> Option<String> {
    if import_literal.is_empty()
        || import_literal.starts_with('/')
        || import_literal.starts_with('\\')
        || Path::new(import_literal).is_absolute()
    {
        return None;
    }
    let mut segments = normalize_repo_relative_segments(importer_rel_path)?;
    segments.pop()?;
    for component in Path::new(import_literal).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(seg) => segments.push(seg.to_str()?.to_owned()),
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments.join("/"))
}

fn canonical_repo_relative_path(raw_path: &str) -> String {
    normalize_repo_relative_segments(raw_path)
        .filter(|segments| !segments.is_empty())
        .map_or_else(|| raw_path.to_owned(), |segments| segments.join("/"))
}

/// Pure reverse transitive-closure fan-out resolver for staged Nickel helper modules.
///
/// Takes readable indexed `(rel_path, source)` `.ncl` pairs within `fanout_dirs` (including
/// intermediate helper modules) and `staged_helpers`, and returns only the non-helper,
/// non-invalid-fixture workflows that import any staged helper directly or transitively.
fn resolve_transitive_helper_fanout_workflows(
    indexed_ncl_sources: &[(String, String)],
    staged_helpers: &BTreeSet<String>,
) -> BTreeSet<String> {
    if staged_helpers.is_empty() || indexed_ncl_sources.is_empty() {
        return BTreeSet::new();
    }

    let mut importers_by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut canonical_to_original: BTreeMap<String, String> = BTreeMap::new();

    for (rel_path, source) in indexed_ncl_sources {
        let canonical = canonical_repo_relative_path(rel_path);
        canonical_to_original.entry(canonical.clone()).or_insert_with(|| rel_path.clone());
        for raw_import in extract_nickel_relative_imports(source) {
            if let Some(resolved_target) = resolve_relative_nickel_import(&canonical, &raw_import) {
                importers_by_target.entry(resolved_target).or_default().insert(canonical.clone());
            }
        }
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for helper in staged_helpers {
        let canonical_helper = canonical_repo_relative_path(helper);
        if visited.insert(canonical_helper.clone()) {
            queue.push_back(canonical_helper);
        }
    }

    while let Some(target) = queue.pop_front() {
        if let Some(importers) = importers_by_target.get(&target) {
            for importer in importers {
                if visited.insert(importer.clone()) {
                    queue.push_back(importer.clone());
                }
            }
        }
    }

    let mut affected_workflows = BTreeSet::new();
    for canonical in visited {
        if let Some(original_rel) = canonical_to_original.get(&canonical)
            && !is_helper_module_path(original_rel)
            && !is_invalid_fixture_path(original_rel)
        {
            affected_workflows.insert(original_rel.clone());
        }
    }
    affected_workflows
}

fn read_snapshot_or_staged_ncl_with_env(
    repo_root: &Path,
    snapshot_dir: &StagedSnapshotDir,
    rel_path: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    let snap_path = snapshot_dir.path().join(rel_path);
    let is_symlink = fs::symlink_metadata(&snap_path).is_ok_and(|meta| meta.file_type().is_symlink());
    if is_symlink {
        return read_staged_blob_with_env(repo_root, rel_path, git_env);
    }
    match fs::read_to_string(&snap_path) {
        Ok(src) => Ok(Some(src)),
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => Ok(None),
        Err(_) => read_staged_blob_with_env(repo_root, rel_path, git_env),
    }
}

fn collect_helper_fanout_workflows_with_env(
    repo_root: &Path,
    workflow_dirs: &[String],
    fanout_dirs: &BTreeSet<String>,
    staged_helpers: &BTreeSet<String>,
    snapshot_dir: &StagedSnapshotDir,
    git_env: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>, String> {
    let mut indexed_sources: Vec<(String, String)> = Vec::new();
    let mut fail_closed_workflows: BTreeSet<String> = BTreeSet::new();

    for tracked in list_indexed_ncl_files_with_env(repo_root, git_env)? {
        if is_invalid_fixture_path(&tracked) {
            continue;
        }
        let Some(dir) = matching_workflow_dir(&tracked, workflow_dirs) else {
            continue;
        };
        if !fanout_dirs.contains(dir) {
            continue;
        }
        match read_snapshot_or_staged_ncl_with_env(repo_root, snapshot_dir, &tracked, git_env)? {
            Some(src) => indexed_sources.push((tracked, src)),
            None if !is_helper_module_path(&tracked) => {
                // Fail closed: non-UTF-8 workflows in fanout_dirs stay in target_workflows so
                // validation reports the UTF-8 error cleanly.
                fail_closed_workflows.insert(tracked);
            }
            None => {}
        }
    }

    let mut affected = resolve_transitive_helper_fanout_workflows(&indexed_sources, staged_helpers);
    affected.extend(fail_closed_workflows);
    Ok(affected)
}

fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn resolve_repo_root(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let git_env = collect_process_git_env();
    resolve_repo_root_with_env(explicit, &git_env)
}

fn resolve_repo_root_with_env(explicit: Option<&Path>, git_env: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    let base = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().map_err(|error| format!("failed to resolve current directory: {error}"))?,
    };
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&base).args(["rev-parse", "--show-toplevel"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to invoke git: {error}"))?;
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

fn posix_shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'@'))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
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
            parts.push(posix_shell_quote(cleaned));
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct StagedDiffEntry {
    new_mode: String,
    path: String,
}

fn parse_raw_diff_z(bytes: &[u8]) -> Result<Vec<StagedDiffEntry>, String> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut tokens = bytes.split(|&b| b == 0).peekable();
    let mut entries = Vec::new();
    while let Some(meta_bytes) = tokens.next() {
        if meta_bytes.is_empty() {
            continue;
        }
        let meta = std::str::from_utf8(meta_bytes)
            .map_err(|_| "git diff --raw metadata header is not valid UTF-8".to_owned())?;
        let trimmed_meta = meta.strip_prefix(':').unwrap_or(meta);
        let mut fields = trimmed_meta.split_whitespace();
        let _old_mode = fields.next().ok_or_else(|| format!("malformed git diff --raw metadata: '{meta}'"))?;
        let new_mode = fields.next().ok_or_else(|| format!("malformed git diff --raw metadata: '{meta}'"))?.to_owned();
        let _old_oid = fields.next();
        let _new_oid = fields.next();
        let status = fields.next().unwrap_or("");
        let path_bytes =
            tokens.next().ok_or_else(|| format!("missing path after git diff --raw metadata: '{meta}'"))?;
        let path = std::str::from_utf8(path_bytes)
            .map_err(|_| format!("staged path is not valid UTF-8: {:?}", String::from_utf8_lossy(path_bytes)))?
            .to_owned();
        entries.push(StagedDiffEntry {
            new_mode: new_mode.clone(),
            path,
        });
        if (status.starts_with('R') || status.starts_with('C'))
            && let Some(dst_bytes) = tokens.next()
            && !dst_bytes.is_empty()
        {
            let dst_path = std::str::from_utf8(dst_bytes)
                .map_err(|_| {
                    format!("staged destination path is not valid UTF-8: {:?}", String::from_utf8_lossy(dst_bytes))
                })?
                .to_owned();
            entries.push(StagedDiffEntry {
                new_mode,
                path: dst_path,
            });
        }
    }
    Ok(entries)
}

fn list_staged_entries_with_env(
    repo_root: &Path,
    diff_filter: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<StagedDiffEntry>, String> {
    let filter_arg = format!("--diff-filter={diff_filter}");
    let mut cmd = Command::new("git");
    cmd.args(["-c", "diff.renames=false"]).arg("-C").arg(repo_root).args([
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-renames",
        &filter_arg,
    ]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to list staged files: {error}"))?;
    if !output.status.success() {
        return Err(format!("git diff --cached failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    parse_raw_diff_z(&output.stdout)
}

/// List staged files whose blobs exist in the index (Added, Copied, Modified, Type-changed;
/// renames appear as Deleted + Added because `--no-renames` is set), skipping gitlink submodules
/// (mode `160000`) which cannot be read via `git show :<path>`.
fn list_staged_blob_files_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let entries = list_staged_entries_with_env(repo_root, "ACMT", git_env)?;
    Ok(entries.into_iter().filter(|entry| entry.new_mode != "160000").map(|entry| entry.path).collect())
}

/// List all staged file paths for rule classification, including Deleted (`D`), Type-changed (`T`),
/// and both source and destination of renames (`--no-renames`).
fn list_staged_classify_files_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let entries = list_staged_entries_with_env(repo_root, "ACMTD", git_env)?;
    Ok(entries.into_iter().map(|entry| entry.path).collect())
}

fn list_indexed_ncl_files_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["ls-files", "-z", "--", "*.ncl"]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to list indexed Nickel files: {error}"))?;
    if !output.status.success() {
        return Err(format!("git ls-files failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    parse_nul_paths(&output.stdout)
}

fn parse_nul_paths(bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for slice in bytes.split(|&b| b == 0) {
        if slice.is_empty() {
            continue;
        }
        let path = std::str::from_utf8(slice)
            .map_err(|_| format!("git path is not valid UTF-8: {:?}", String::from_utf8_lossy(slice)))?;
        out.push(path.to_owned());
    }
    Ok(out)
}

fn read_staged_blob_with_env(
    repo_root: &Path,
    rel_path: &str,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    let spec = format!(":{rel_path}");
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(["show", &spec]);
    apply_git_env(&mut cmd, git_env);
    let output = cmd.output().map_err(|error| format!("failed to read staged blob {rel_path}: {error}"))?;
    if !output.status.success() {
        return Err(format!("git show {spec} failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8(output.stdout).ok())
}

fn read_tree_blob(repo_root: &Path, tree_oid: &str, rel_path: &str) -> Result<Option<String>, String> {
    let spec = format!("{tree_oid}:{rel_path}");
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show", &spec])
        .output()
        .map_err(|error| format!("failed to read tree blob {spec}: {error}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    String::from_utf8(output.stdout)
        .map(Some)
        .map_err(|_| format!("workflow {spec} is not valid UTF-8"))
}

fn load_workflow_from_tree(repo_root: &Path, tree_oid: &str, rel_path: &str) -> Result<Workflow, String> {
    let Some(src) = read_tree_blob(repo_root, tree_oid, rel_path)? else {
        return Err(format!("workflow '{rel_path}' not found in tree {tree_oid}"));
    };
    if workflow_source_uses_operation_pack(&src) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    let workflow = if source_needs_filesystem_context(&src) {
        let snap = materialize_tree_nickel_files(repo_root, tree_oid)?;
        load_snapshot_workflow(repo_root, &snap.path().join(rel_path), rel_path)
    } else {
        load_workflow_from_nickel_source(&src)
    }?;
    if workflow_contains_operation_pack(&workflow) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    Ok(workflow)
}

struct StagedSnapshotDir {
    path: PathBuf,
}

impl StagedSnapshotDir {
    fn new() -> Result<Self, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("lattice-pre-commit-snapshot-{}-{seq}", std::process::id()));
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

const INDEX_MATERIALIZE_PATTERNS: &[&str] = &["*.ncl", "*.md", "*.json", "*.toml", "*.yaml", "*.yml"];

fn materialize_patterns_with_git_env(
    repo_root: &Path,
    git_index_file: Option<&Path>,
    git_env: &BTreeMap<String, String>,
    patterns: &[&str],
) -> Result<StagedSnapshotDir, String> {
    use std::io::Write as _;
    use std::process::Stdio;

    let tmp = StagedSnapshotDir::new()?;
    let mut list_cmd = Command::new("git");
    list_cmd.arg("-C").arg(repo_root).args(["ls-files", "-z", "--"]).args(patterns);
    apply_git_env(&mut list_cmd, git_env);
    if let Some(idx) = git_index_file {
        list_cmd.env("GIT_INDEX_FILE", idx);
    }
    let list_out = list_cmd
        .output()
        .map_err(|error| format!("failed to enumerate indexed workflow/context files: {error}"))?;
    if !list_out.status.success() {
        return Err(format!("git ls-files failed: {}", String::from_utf8_lossy(&list_out.stderr).trim()));
    }
    if list_out.stdout.is_empty() {
        return Ok(tmp);
    }
    let mut prefix = tmp.path().as_os_str().to_os_string();
    prefix.push("/");
    let mut checkout_cmd = Command::new("git");
    checkout_cmd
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
        .stderr(Stdio::piped());
    apply_git_env(&mut checkout_cmd, git_env);
    if let Some(idx) = git_index_file {
        checkout_cmd.env("GIT_INDEX_FILE", idx);
    }
    let mut child = checkout_cmd
        .spawn()
        .map_err(|error| format!("failed to spawn git checkout-index --stdin -z: {error}"))?;
    let stderr_handle = child.stderr.take().map(|mut stderr_pipe| {
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut buf = Vec::new();
            let _ = stderr_pipe.read_to_end(&mut buf);
            buf
        })
    });
    let write_res = if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&list_out.stdout)
            .map_err(|error| format!("failed to stream staged index paths to git checkout-index: {error}"))
    } else {
        Ok(())
    };
    let status = child.wait().map_err(|error| format!("failed to wait for git checkout-index: {error}"))?;
    let stderr_bytes = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    write_res?;
    if !status.success() {
        return Err(format!("git checkout-index failed: {}", String::from_utf8_lossy(&stderr_bytes).trim()));
    }
    Ok(tmp)
}

fn materialize_index_with_env(repo_root: &Path, git_index_file: Option<&Path>) -> Result<StagedSnapshotDir, String> {
    materialize_patterns_with_git_env(repo_root, git_index_file, &BTreeMap::new(), INDEX_MATERIALIZE_PATTERNS)
}

fn materialize_staged_nickel_index_with_env(
    repo_root: &Path,
    git_env: &BTreeMap<String, String>,
) -> Result<StagedSnapshotDir, String> {
    materialize_patterns_with_git_env(repo_root, None, git_env, INDEX_MATERIALIZE_PATTERNS)
}

fn materialize_tree_nickel_files(repo_root: &Path, tree_oid: &str) -> Result<StagedSnapshotDir, String> {
    let idx_dir = StagedSnapshotDir::new()?;
    let idx_file = idx_dir.path().join("index");
    let read_out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .env("GIT_INDEX_FILE", &idx_file)
        .args(["read-tree", tree_oid])
        .output()
        .map_err(|error| format!("failed to run git read-tree {tree_oid}: {error}"))?;
    if !read_out.status.success() {
        return Err(format!("git read-tree {tree_oid} failed: {}", String::from_utf8_lossy(&read_out.stderr).trim()));
    }
    materialize_index_with_env(repo_root, Some(&idx_file))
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
        let exec_if_pos = first.find("if [ -x \"$REPO_ROOT/target/debug/xtask\" ]").expect("xtask exec preserved");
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
        assert!(path_matches_classify_spec("crates/sec/src/a.rs", "crates/core/src/sec:.rs,crates/sec/:.rs"));
        assert!(path_matches_classify_spec("crates/core/src/sec.rs", "crates/core/src/sec:.rs,crates/sec/:.rs"));
        assert!(path_matches_classify_spec("src/pre_commit.rs", "src/pre_commit.rs"));
        assert!(!path_matches_classify_spec("src/pre_commit.rs.bak", "src/pre_commit.rs"));
    }

    #[test]
    fn split_scope_paths_normalizes_and_deduplicates() {
        assert_eq!(split_scope_paths(" ./crates/b/ , crates/a , crates/b "), vec![
            "crates/a".to_owned(),
            "crates/b".to_owned()
        ]);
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
    fn parse_hunk_header_handles_single_and_multi_line_hunks() {
        assert_eq!(parse_hunk_header("@@ -10,0 +42,3 @@ fn foo()"), Some((0, 42, 3)));
        assert_eq!(parse_hunk_header("@@ -0,0 +1 @@"), Some((0, 1, 1)));
        assert_eq!(parse_hunk_header("@@ -5 +5,0 @@"), Some((1, 5, 0)));
        assert_eq!(parse_hunk_header("@@ -1,2 +10,4 @@"), Some((2, 10, 4)));
        assert_eq!(parse_hunk_header("invalid"), None);
    }

    #[test]
    fn classify_clause_enforces_prefix_boundary_and_strips_dot_slash() {
        assert!(path_matches_classify_clause("crates/core/a.rs", "crates/core:.rs"));
        assert!(!path_matches_classify_clause("crates/core_v2/a.rs", "crates/core:.rs"));
        assert!(!path_matches_classify_clause("crates/core_v2.rs", "crates/core:.rs"));
        assert!(path_matches_classify_clause("./crates/core/a.rs", "./crates/core:.rs"));
        assert!(path_matches_classify_clause("workflows/pre-commit.ncl", "./workflows/:.ncl"));
        assert!(path_matches_classify_clause("crates/core/src/sec.rs", "crates/core/src/sec:.rs"));
        assert!(!path_matches_classify_clause("crates/core/src/sec_v2/a.rs", "crates/core/src/sec:.rs"));
    }

    #[test]
    fn classify_clause_supports_embedded_single_star_globs() {
        assert!(path_matches_classify_clause("docs/vault/01-overview.adoc", "docs/vault/*.adoc"));
        assert!(path_matches_classify_clause("./docs/vault/foo.adoc", "./docs/vault/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault/sub/foo.adoc", "docs/vault/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault/foo.md", "docs/vault/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault_extra/foo.adoc", "docs/vault/*.adoc"));

        assert!(path_matches_classify_clause("workflows/pre-commit.ncl", "workflows/*.ncl"));
        assert!(!path_matches_classify_clause("workflows/sub/pre-commit.ncl", "workflows/*.ncl"));
        assert!(!path_matches_classify_clause("workflows/README.md", "workflows/*.ncl"));

        assert!(path_matches_classify_clause("crates/noble-pcc/Cargo.toml", "crates/*/Cargo.toml"));
        assert!(!path_matches_classify_clause("crates/a/b/Cargo.toml", "crates/*/Cargo.toml"));
        assert!(!path_matches_classify_clause("crates/Cargo.toml", "crates/*/Cargo.toml"));

        assert!(path_matches_classify_clause("docs/vault/02-audit.adoc", "docs/vault/0*-*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault/02/audit.adoc", "docs/vault/0*-*.adoc"));

        assert!(path_matches_classify_clause("a/foo.rs", "*/foo.rs"));
        assert!(!path_matches_classify_clause("a/b/foo.rs", "*/foo.rs"));
        assert!(!path_matches_classify_clause("foo.rs", "*/foo.rs"));

        assert!(path_matches_classify_clause("crates/core/src/lib.rs", "crates/*/"));
        assert!(!path_matches_classify_clause("crates/Cargo.toml", "crates/*/"));
    }

    #[test]
    fn classify_clause_supports_double_star_recursive_globs() {
        assert!(path_matches_classify_clause("docs/vault/foo.adoc", "docs/vault/**/*.adoc"));
        assert!(path_matches_classify_clause("docs/vault/sub/foo.adoc", "docs/vault/**/*.adoc"));
        assert!(path_matches_classify_clause("docs/vault/a/b/foo.adoc", "docs/vault/**/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault/sub/foo.md", "docs/vault/**/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault_other/foo.adoc", "docs/vault/**/*.adoc"));
        assert!(!path_matches_classify_clause("docs/foo.adoc", "docs/vault/**/*.adoc"));

        assert!(path_matches_classify_clause("foo.adoc", "**/*.adoc"));
        assert!(path_matches_classify_clause("docs/foo.adoc", "**/*.adoc"));
        assert!(path_matches_classify_clause("docs/vault/sub/foo.adoc", "**/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault/foo.md", "**/*.adoc"));

        assert!(path_matches_classify_clause("docs/vault/foo.adoc", "docs/vault/**"));
        assert!(path_matches_classify_clause("docs/vault/sub/foo.adoc", "docs/vault/**"));
        assert!(!path_matches_classify_clause("docs/vault_other/foo.adoc", "docs/vault/**"));

        assert!(path_matches_classify_clause("docs/vault/foo.adoc", "docs/**/vault/*.adoc"));
        assert!(path_matches_classify_clause("docs/a/b/vault/foo.adoc", "docs/**/vault/*.adoc"));
        assert!(!path_matches_classify_clause("docs/xvault/foo.adoc", "docs/**/vault/*.adoc"));
        assert!(!path_matches_classify_clause("docs/a/vault/sub/foo.adoc", "docs/**/vault/*.adoc"));

        assert!(path_matches_classify_spec("docs/vault/02-audit.adoc", "workflows/*.ncl,docs/vault/*.adoc"));
        assert!(path_matches_classify_spec("workflows/pre-commit.ncl", "workflows/*.ncl,docs/vault/*.adoc"));
        assert!(!path_matches_classify_spec("docs/vault/nested/02-audit.adoc", "workflows/*.ncl,docs/vault/*.adoc"));
        assert!(path_matches_classify_spec(
            "docs/vault/nested/02-audit.adoc",
            "workflows/*.ncl,docs/vault/**/*.adoc"
        ));
        assert!(!path_matches_classify_clause("", "docs/vault/*.adoc"));
        assert!(!path_matches_classify_clause("docs/vault/foo.adoc", ""));
    }

    #[test]
    fn source_needs_filesystem_context_detects_whitespace_imports() {
        assert!(source_needs_filesystem_context("let s = import \"./shared.ncl\" in s"));
        assert!(source_needs_filesystem_context("let s = import\"./shared.ncl\" in s"));
        assert!(source_needs_filesystem_context("let s = import\n  \"./shared.ncl\" in s"));
        assert!(source_needs_filesystem_context("let s = import\t\"./shared.ncl\" in s"));
        assert!(source_needs_filesystem_context("agent_prompt_file = \"prompt.md\""));
        assert!(source_needs_filesystem_context(
            "kind = \"operation_pack\", operation_pack = { pack_path = \"packs/demo\" }"
        ));
        assert!(!source_needs_filesystem_context("let reimport = \"x\" in reimport"));
        assert!(!source_needs_filesystem_context("{ meta = { name = \"simple\" } }"));
    }

    #[test]
    fn extract_nickel_relative_imports_handles_comments_strings_and_interpolations() {
        let src = r#"
            let direct = import "./lib/a.ncl" in
            let compact = import"lib/b.ncl" in
            let spaced = import
              # comment between import and path
              "../shared.ncl" as 'Nickel in
            let wrapped = (import "local.ncl").value in
            # let commented = import "./lib/ignored_comment.ncl" in
            let in_str = "echo 'import \"./lib/ignored_str.ncl\"'" in
            let in_multiline = m%"
              let x = import "./lib/ignored_multiline.ncl" in x
            "% in
            let in_interp = "prefix %{ (import "./lib/from_interp.ncl").cmd } suffix" in
            let reimport = "not an import" in
            let field_access = rec.import "./lib/ignored_member.ncl" in
            let enum_tag = 'import "./lib/ignored_tag.ncl" in
            { import = "./lib/ignored_field.ncl" }
        "#;
        assert_eq!(extract_nickel_relative_imports(src), vec![
            "./lib/a.ncl".to_owned(),
            "lib/b.ncl".to_owned(),
            "../shared.ncl".to_owned(),
            "local.ncl".to_owned(),
            "./lib/from_interp.ncl".to_owned(),
        ]);
    }

    #[test]
    fn resolve_relative_nickel_import_normalizes_paths_and_rejects_escapes() {
        assert_eq!(
            resolve_relative_nickel_import("workflows/run.ncl", "./lib/a.ncl").as_deref(),
            Some("workflows/lib/a.ncl")
        );
        assert_eq!(
            resolve_relative_nickel_import("workflows/run.ncl", "shared.ncl").as_deref(),
            Some("workflows/shared.ncl")
        );
        assert_eq!(
            resolve_relative_nickel_import("workflows/sub/deep.ncl", "../lib/./b.ncl").as_deref(),
            Some("workflows/lib/b.ncl")
        );
        assert_eq!(
            resolve_relative_nickel_import("root.ncl", "./lib/b.ncl").as_deref(),
            Some("lib/b.ncl")
        );
        assert_eq!(resolve_relative_nickel_import("workflows/run.ncl", "/etc/passwd"), None);
        assert_eq!(resolve_relative_nickel_import("workflows/run.ncl", "../../outside.ncl"), None);
        assert_eq!(resolve_relative_nickel_import("workflows/run.ncl", ""), None);
    }

    #[test]
    fn resolve_transitive_helper_fanout_workflows_is_precise_and_cycle_safe() {
        let indexed: Vec<(String, String)> = vec![
            ("workflows/lib/b.ncl".to_owned(), "{ cmd = \"echo ok\" }".to_owned()),
            (
                "workflows/lib/a.ncl".to_owned(),
                "let b = import \"./b.ncl\" in { cmd = b.cmd }".to_owned(),
            ),
            ("workflows/lib/legacy.ncl".to_owned(), "{ cmd = \"echo legacy\" }".to_owned()),
            (
                "workflows/lib/cycle_x.ncl".to_owned(),
                "let y = import \"./cycle_y.ncl\" in let b = import \"./b.ncl\" in b".to_owned(),
            ),
            (
                "workflows/lib/cycle_y.ncl".to_owned(),
                "let x = import \"./cycle_x.ncl\" in x".to_owned(),
            ),
            (
                "workflows/direct.ncl".to_owned(),
                "let b = import \"./lib/b.ncl\" in { cmd = b.cmd }".to_owned(),
            ),
            (
                "workflows/transitive.ncl".to_owned(),
                "let a = import \"./lib/a.ncl\" in { cmd = a.cmd }".to_owned(),
            ),
            (
                "workflows/sub/deep.ncl".to_owned(),
                "let a = import \"../lib/a.ncl\" in { cmd = a.cmd }".to_owned(),
            ),
            (
                "workflows/via_cycle.ncl".to_owned(),
                "let y = import \"./lib/cycle_y.ncl\" in y".to_owned(),
            ),
            (
                "workflows/unrelated_legacy.ncl".to_owned(),
                "let old = import \"./lib/legacy.ncl\" in { cmd = old.cmd }".to_owned(),
            ),
            (
                "workflows/unrelated_commented.ncl".to_owned(),
                "# import \"./lib/b.ncl\"\n{ cmd = \"import \\\"./lib/b.ncl\\\"\" }".to_owned(),
            ),
            (
                "workflows/invalid/broken.ncl".to_owned(),
                "let b = import \"../lib/b.ncl\" in b".to_owned(),
            ),
        ];

        let staged_b = BTreeSet::from(["workflows/lib/b.ncl".to_owned()]);
        let affected = resolve_transitive_helper_fanout_workflows(&indexed, &staged_b);
        assert_eq!(
            affected,
            BTreeSet::from([
                "workflows/direct.ncl".to_owned(),
                "workflows/sub/deep.ncl".to_owned(),
                "workflows/transitive.ncl".to_owned(),
                "workflows/via_cycle.ncl".to_owned(),
            ])
        );

        let staged_unused = BTreeSet::from(["workflows/lib/v2_unused.ncl".to_owned()]);
        assert!(resolve_transitive_helper_fanout_workflows(&indexed, &staged_unused).is_empty());
    }

    #[test]
    fn snapshot_workflow_resolves_operation_pack_paths_against_repo_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let workflows = repo.join("workflows");
        fs::create_dir_all(workflows.join("packs/demo")).expect("pack directory");
        fs::write(workflows.join("packs/demo.lock.json"), "{}").expect("lock file");
        fs::write(workflows.join("packs/instances.ncl"), "{}").expect("instances file");
        let mut workflow = Workflow::new("snapshot-pack", crate::engine::workflow::WorkflowTimestamp::epoch());
        workflow.add_operation_pack_node("pack", crate::operation_pack::OperationPackNodeConfig {
            pack_path: "packs/demo".to_owned(),
            lock_path: "packs/demo.lock.json".to_owned(),
            instances_path: "packs/instances.ncl".to_owned(),
            instance_id: "demo".to_owned(),
            method: "inspect_state".to_owned(),
            arguments: serde_json::json!({}),
            input_bindings: BTreeMap::new(),
            allow_licenses: vec!["Apache-2.0".to_owned()],
            confirm_trust_local: true,
            confirm_read_only: true,
            mutation_approval_digest: None,
            mutation_approval_binding: None,
            side_effect: crate::operation::model::SideEffectClass::ReadOnly,
            timeout_secs: Some(60),
            sequence: 1,
            ca_store_path: None,
        });
        let source = crate::workflow_format::try_workflow_to_nickel(&workflow).expect("workflow Nickel");
        let logical_path = workflows.join("pack.ncl");
        fs::write(&logical_path, &source).expect("write workflow");
        let snapshot_path = temp.path().join("snapshot/workflows/pack.ncl");
        fs::create_dir_all(snapshot_path.parent().expect("snapshot parent")).expect("snapshot dir");
        fs::create_dir_all(temp.path().join("snapshot/workflows/packs/demo")).expect("snapshot pack dir");
        fs::write(&snapshot_path, &source).expect("write snapshot workflow");

        assert!(
            load_snapshot_workflow(&repo, &snapshot_path, "workflows/pack.ncl").is_err(),
            "staged pre-commit snapshots must fail closed on operation_pack nodes"
        );
        let resolved = crate::shift_left::load_workflow_from_nickel_file_with_operation_pack_root(
            &logical_path,
            logical_path.parent().expect("logical workflow parent"),
        )
        .expect("explicit logical root resolution");
        let node = resolved.graph.nodes().next().expect("node");
        let Some(NodeConfig::OperationPack(config)) = resolved.node_config(node.id) else {
            panic!("expected operation pack node");
        };
        let expected_pack = std::fs::canonicalize(&workflows).expect("canonical workflows").join("packs/demo");
        assert_eq!(config.pack_path, expected_pack.to_string_lossy());
        assert!(!config.pack_path.contains("snapshot"));
    }

    #[test]
    fn parse_raw_diff_z_and_nul_paths_fail_closed_on_non_utf8() {
        let valid = b":000000 100644 0000000 1111111 A\0src/lib.rs\0:000000 160000 0000000 2222222 A\0submod\0";
        let entries = parse_raw_diff_z(valid).expect("valid raw diff");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "src/lib.rs");
        assert_eq!(entries[0].new_mode, "100644");
        assert_eq!(entries[1].path, "submod");
        assert_eq!(entries[1].new_mode, "160000");

        let invalid_raw = b":000000 100644 0000000 1111111 A\0src/\xffbad.rs\0";
        assert!(parse_raw_diff_z(invalid_raw).is_err(), "non-UTF-8 raw diff path must fail closed");

        let invalid_nul = b"ok.ncl\0bad/\xff.ncl\0";
        assert!(parse_nul_paths(invalid_nul).is_err(), "non-UTF-8 nul path must fail closed");
    }

    #[test]
    fn scrub_secret_markers_redacts_hyphenated_auth_and_secret_headers() {
        let raw = concat!(
            "X-Api-Key: header_api_key_secret_111\n",
            "X-Auth-Token: header_auth_token_secret_222\n",
            "X-Client-Secret: header_client_secret_333\n",
            "{\"X-Api-Key\": \"json_header_api_key_secret_444\"}\n",
            "X-Trace-Id: trace_id_keep_555\n"
        );
        let scrubbed = scrub_secret_markers(raw);
        for secret in [
            "header_api_key_secret_111",
            "header_auth_token_secret_222",
            "header_client_secret_333",
            "json_header_api_key_secret_444",
        ] {
            assert!(!scrubbed.contains(secret), "secret leaked: {scrubbed}");
        }
        assert!(scrubbed.contains("trace_id_keep_555"), "non-secret header was scrubbed: {scrubbed}");
        assert!(scrubbed.contains("X-Api-Key:"), "header key was lost: {scrubbed}");
    }

    #[test]
    fn scrub_secret_markers_redacts_pem_akia_and_gh_tokens() {
        let pem = concat!("-----BEGIN RSA ", "PRIVATE KEY-----\nSECRET\n-----END RSA ", "PRIVATE KEY-----");
        let akia = concat!("AK", "IA0123456789ABCDEF");
        let ghp = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz123456");
        let raw = format!("err: {pem} and {akia} and {ghp}");
        let scrubbed = scrub_secret_markers(&raw);
        assert!(!scrubbed.contains("PRIVATE KEY"), "{scrubbed}");
        assert!(!scrubbed.contains(concat!("AK", "IA")), "{scrubbed}");
        assert!(!scrubbed.contains("ghp_"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_PRIVATE_KEY]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_AWS_KEY]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_GH_TOKEN]"), "{scrubbed}");
    }

    #[test]
    fn scrub_secret_markers_redacts_truncated_pem_slack_bearer_sts_api_age_and_url_creds() {
        let trunc_pem = concat!(
            "-----BEGIN OPENSSH ",
            "PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\nSECOND_BASE64_LINE\n\nsafe-after-blank"
        );
        let trunc_eof = concat!("-----BEGIN PGP ", "PRIVATE KEY BLOCK-----\nlQOYBF1234567890");
        let asia = concat!("AS", "IA0123456789ABCDEF");
        let slack = concat!("xox", "b-1234567890-abcdef123456");
        let bearer = "bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.payload";
        let api_ant = concat!("sk", "-ant-api03-abcdefghijklmnopqrstuvwx");
        let api_proj = concat!("sk", "-proj-0123456789abcdefghijklmno");
        let age = concat!("AGE-SECRET-", "KEY-1QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ");
        let url = "https://alice:super_secret_pw@registry.example.com/pkg";

        let raw = format!("{trunc_pem}\n{asia}\n{slack}\n{bearer}\n{api_ant}\n{api_proj}\n{age}\n{url}\n{trunc_eof}");
        let scrubbed = scrub_secret_markers(&raw);
        assert!(!scrubbed.contains("b3BlbnNzaC1rZXktdjE"), "truncated PEM base64 leaked: {scrubbed}");
        assert!(!scrubbed.contains("SECOND_BASE64_LINE"), "truncated PEM body leaked: {scrubbed}");
        assert!(scrubbed.contains("safe-after-blank"), "text after blank line should survive: {scrubbed}");
        assert!(!scrubbed.contains("lQOYBF1234567890"), "truncated PGP body leaked: {scrubbed}");
        assert!(!scrubbed.contains(concat!("AS", "IA")), "AWS STS leaked: {scrubbed}");
        assert!(!scrubbed.contains(concat!("xox", "b-")), "Slack token leaked: {scrubbed}");
        assert!(!scrubbed.contains("eyJhbGci"), "Bearer token leaked: {scrubbed}");
        assert!(!scrubbed.contains("api03-abcd"), "Anthropic API key leaked: {scrubbed}");
        assert!(!scrubbed.contains("0123456789abcdef"), "Project API key leaked: {scrubbed}");
        assert!(!scrubbed.contains(concat!("AGE-SECRET-", "KEY-1")), "Age key leaked: {scrubbed}");
        assert!(!scrubbed.contains("super_secret_pw"), "URL credentials leaked: {scrubbed}");
        assert!(scrubbed.contains("://[REDACTED_CREDENTIALS]@registry.example.com"), "{scrubbed}");
        assert!(scrubbed.contains("Bearer [REDACTED_TOKEN]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_SLACK_TOKEN]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_AGE_KEY]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_API_KEY]"), "{scrubbed}");
    }

    #[test]
    fn vault_policy_helpers_validate_placeholders_secretspec_and_workflow_secret_env() {
        assert!(is_placeholder_secret_value("$ASPEN_VAULT_MASTER_KEY"));
        assert!(is_placeholder_secret_value("\"<REDACTED>\""));
        assert!(is_placeholder_secret_value("changeme"));
        assert!(is_placeholder_secret_value("\"\""));
        assert!(!is_placeholder_secret_value("aspen-live-master-9f8e7d6c5b4a"));

        assert!(is_plaintext_vault_keyfile_path("keys/aspen-vault.key"));
        assert!(!is_plaintext_vault_keyfile_path("keys/aspen-vault.sops.key"));
        assert!(!is_plaintext_vault_keyfile_path("keys/tls.pub"));

        let mut ok_spec = Vec::new();
        scan_secretspec_toml(
            "secretspec.toml",
            "[project]\nname = \"demo\"\n[secrets.API_KEY]\nprovider = \"sops\"\nkey = \"prod/api\"\n",
            &mut ok_spec,
        );
        assert!(ok_spec.is_empty(), "valid secretspec should pass: {ok_spec:?}");

        let mut bad_spec = Vec::new();
        scan_secretspec_toml("secretspec.toml", "[secrets.API_KEY]\nvalue = \"hardcoded-plaintext\"\n", &mut bad_spec);
        assert_eq!(bad_spec.len(), 1, "{bad_spec:?}");
        assert_eq!(bad_spec[0].rule, "vault-policy");

        let mut bad_toml = Vec::new();
        scan_secretspec_toml("secretspec.toml", "[broken\n", &mut bad_toml);
        assert_eq!(bad_toml.len(), 1, "{bad_toml:?}");
        assert_eq!(bad_toml[0].rule, "vault-policy");

        let mut ok_wf = Vec::new();
        scan_workflow_secret_env(
            "workflows/demo.ncl",
            r#"
            {
              env = [ { key = "FOO", value = "ok-non-secret" } ],
              # secret_env = [ { value = "commented" } ]
              secret_env = [
                { name = "TOKEN", provider = "sops", key = "prod", field = ["value"] },
              ],
            }
            "#,
            &mut ok_wf,
        );
        assert!(ok_wf.is_empty(), "valid workflow secret_env must pass: {ok_wf:?}");

        let mut bad_wf = Vec::new();
        scan_workflow_secret_env(
            "workflows/demo.ncl",
            r#"
            {
              secret_env = [
                { name = "TOKEN", provider = "sops", key = "prod", field = ["token"], value = "plaintext-leak" },
              ],
            }
            "#,
            &mut bad_wf,
        );
        assert_eq!(bad_wf.len(), 1, "{bad_wf:?}");
        assert_eq!(bad_wf[0].rule, "vault-policy");
    }

    #[test]
    fn hook_block_shell_quotes_workflow_dir_values() {
        assert_eq!(posix_shell_quote("workflows"), "workflows");
        assert_eq!(posix_shell_quote("my workflows;rm -rf /"), "'my workflows;rm -rf /'");
        assert_eq!(posix_shell_quote("dir's/wf"), "'dir'\\''s/wf'");
    }

    #[test]
    fn classify_workflow_target_distinguishes_repo_relative_and_external() {
        let root = Path::new("/repo");
        assert_eq!(
            classify_workflow_target(root, None),
            WorkflowTarget::RepoRelative("workflows/pre-commit.ncl".to_owned())
        );
        assert_eq!(
            classify_workflow_target(root, Some(Path::new("./workflows/pre-commit.ncl"))),
            WorkflowTarget::RepoRelative("workflows/pre-commit.ncl".to_owned())
        );
        assert_eq!(
            classify_workflow_target(root, Some(Path::new("/repo/workflows/custom.ncl"))),
            WorkflowTarget::RepoRelative("workflows/custom.ncl".to_owned())
        );
        assert_eq!(
            classify_workflow_target(root, Some(Path::new("../outside.ncl"))),
            WorkflowTarget::External(PathBuf::from("/outside.ncl"))
        );
        assert_eq!(
            classify_workflow_target(root, Some(Path::new("/tmp/noop.ncl"))),
            WorkflowTarget::External(PathBuf::from("/tmp/noop.ncl"))
        );
    }

    #[test]
    fn executor_cache_key_ignores_unpiped_inputs_only_with_scope_and_subtree_staged_key() {
        use crate::engine::executor::node_execution_cache_key;
        use crate::engine::value::Value;
        use crate::engine::workflow::PortId;

        let make_cfg = |env_pairs: &[(&str, &str)]| NodeConfig::Shell {
            command: "echo ok".to_owned(),
            cwd: None,
            env: env_pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            timeout_secs: 30,
            pipe_stdin: false,
        };
        let mut inputs_a = HashMap::new();
        inputs_a.insert(PortId(1), Value::from_string("trigger-a".to_owned()));
        let mut inputs_b = HashMap::new();
        inputs_b.insert(PortId(1), Value::from_string("trigger-b".to_owned()));

        // Without LATTICE_STAGED_KEY=subtree:..., LATTICE_CACHE_SCOPE alone MUST NOT ignore inputs.
        let non_precommit_cfg = make_cfg(&[("LATTICE_CACHE_SCOPE", "crates/core")]);
        assert_ne!(
            node_execution_cache_key(NodeId(3), &non_precommit_cfg, &inputs_a),
            node_execution_cache_key(NodeId(3), &non_precommit_cfg, &inputs_b),
            "non-pre-commit workflow with LATTICE_CACHE_SCOPE alone must still hash inputs"
        );

        // With BOTH LATTICE_CACHE_SCOPE and LATTICE_STAGED_KEY=subtree:..., unpiped trigger inputs are
        // ignored.
        let scoped_cfg = make_cfg(&[
            ("LATTICE_CACHE_SCOPE", "crates/core"),
            ("LATTICE_STAGED_KEY", "subtree:deadbeef"),
        ]);
        assert_eq!(
            node_execution_cache_key(NodeId(3), &scoped_cfg, &inputs_a),
            node_execution_cache_key(NodeId(3), &scoped_cfg, &inputs_b),
            "pre-commit subtree-scoped node should ignore unpiped trigger input drift"
        );

        // Dirty subtree marker produces a distinct cache key from the clean subtree key.
        let dirty_scoped_cfg = make_cfg(&[
            ("LATTICE_CACHE_SCOPE", "crates/core"),
            ("LATTICE_STAGED_KEY", "subtree:deadbeef:dirty:cafebabe"),
        ]);
        assert_ne!(
            node_execution_cache_key(NodeId(3), &scoped_cfg, &inputs_a),
            node_execution_cache_key(NodeId(3), &dirty_scoped_cfg, &inputs_a),
            "dirty subtree key must never collide with clean subtree cache key"
        );
    }

    #[test]
    fn absolutize_colon_paths_splits_git_alternate_object_directories() {
        let base = Path::new("/tmp/repo-root");
        assert_eq!(
            absolutize_colon_paths("rel/a:/abs/b:./rel/c", base),
            "/tmp/repo-root/rel/a:/abs/b:/tmp/repo-root/./rel/c"
        );
    }

    #[test]
    fn node_is_index_only_recognizes_builtins_env_and_marker() {
        let empty = HashMap::new();
        assert!(node_is_index_only("lattice pre-commit classify --json", &empty));
        assert!(node_is_index_only("lattice pre-commit hygiene --ban-secrets", &empty));
        assert!(node_is_index_only("lattice pre-commit schema-diff --json", &empty));
        assert!(node_is_index_only("lattice pre-commit claim-fence --json", &empty));
        assert!(node_is_index_only("# lattice:index-only\nset -eu\ngit diff --cached --name-only\n", &empty));
        assert!(!node_is_index_only("cargo test --locked", &empty));

        let mut env = HashMap::new();
        env.insert(PRE_COMMIT_INDEX_ONLY_ENV.to_owned(), "1".to_owned());
        assert!(node_is_index_only("cargo-octet guard --stdin", &env));
    }

    #[test]
    fn proof_attest_blake3_is_canonical_and_order_independent() {
        let h1 = compute_proof_attest_blake3(
            "0123456789abcdef0123456789abcdef01234567",
            "workflows/pre-commit.ncl",
            "rev-abc",
            &["gate-b".to_owned(), "gate-a".to_owned()],
        );
        let h2 = compute_proof_attest_blake3(
            "0123456789abcdef0123456789abcdef01234567",
            "./workflows/pre-commit.ncl",
            "rev-abc",
            &["gate-a".to_owned(), "gate-b".to_owned()],
        );
        assert_eq!(h1, h2);
        assert!(h1.starts_with("blake3:"));
        assert_eq!(h1.len(), "blake3:".len() + 64);
    }

    #[cfg(unix)]
    #[test]
    fn rustc_wrapper_auto_injection_respects_opt_out_and_explicit_override_and_preserves_cache_key() {
        use std::os::unix::fs::PermissionsExt as _;

        use crate::engine::executor::node_execution_cache_key;

        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        let wrapper = bin_dir.join("mantle-rustc-wrapper");
        fs::write(&wrapper, "#!/bin/sh\nexec \"$@\"\n").unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        let status = Command::new("git").arg("-C").arg(&repo).args(["init", "-q"]).status().expect("git init");
        assert!(status.success());

        let make_wf = |cmd: &str, extra_env: &[(&str, &str)]| {
            let mut wf = Workflow::new("rustc-wrapper-test", crate::engine::workflow::WorkflowTimestamp::epoch());
            let id = wf.add_shell_node("gate", cmd);
            wf.set_node_config(id, NodeConfig::Shell {
                command: cmd.to_owned(),
                cwd: None,
                env: extra_env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
                timeout_secs: 30,
                pipe_stdin: false,
            });
            (wf, id)
        };

        let mut base_caller_env = BTreeMap::new();
        base_caller_env.insert("PATH".to_owned(), bin_dir.display().to_string());
        let empty_git_env = BTreeMap::new();

        // 0. By default (WITHOUT LATTICE_RUST_CACHE=1 or MANTLE_RUSTC_MANIFEST*), cargo nodes do NOT get
        //    auto-injected RUSTC_WRAPPER.
        let (mut wf_default, id_default) = make_wf("./scripts/cargo-serial.sh clippy --locked", &[]);
        inject_pre_commit_shell_context(&mut wf_default, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &base_caller_env,
            git_env: &empty_git_env,
        })
        .expect("inject default");
        let NodeConfig::Shell { env: env_default, .. } = wf_default.node_config(id_default).unwrap() else {
            panic!("expected shell");
        };
        assert!(
            !env_default.contains_key("RUSTC_WRAPPER"),
            "cargo node must NOT auto-inject mantle-rustc-wrapper without explicit opt-in or manifest"
        );

        // 1. With LATTICE_RUST_CACHE=1 (or active MANTLE_RUSTC_MANIFEST), cargo node gets auto-injected
        //    RUSTC_WRAPPER.
        let mut opt_in_env = base_caller_env.clone();
        opt_in_env.insert("LATTICE_RUST_CACHE".to_owned(), "1".to_owned());
        let (mut wf_cargo, id_cargo) = make_wf("./scripts/cargo-serial.sh clippy --locked", &[]);
        inject_pre_commit_shell_context(&mut wf_cargo, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &opt_in_env,
            git_env: &empty_git_env,
        })
        .expect("inject cargo");
        let cfg_auto = wf_cargo.node_config(id_cargo).expect("cfg").clone();
        let NodeConfig::Shell { env: env_auto, .. } = &cfg_auto else {
            panic!("expected shell");
        };
        assert_eq!(
            env_auto.get("RUSTC_WRAPPER").map(String::as_str),
            Some(wrapper.to_str().unwrap()),
            "cargo node should auto-inject mantle-rustc-wrapper when LATTICE_RUST_CACHE=1"
        );

        // 1b. Active MANTLE_RUSTC_MANIFEST also enables auto-injection.
        let mut manifest_env = base_caller_env.clone();
        manifest_env.insert("MANTLE_RUSTC_MANIFEST".to_owned(), "/tmp/rustc-manifest.json".to_owned());
        let (mut wf_manifest, id_manifest) = make_wf("cargo test --locked", &[]);
        inject_pre_commit_shell_context(&mut wf_manifest, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &manifest_env,
            git_env: &empty_git_env,
        })
        .expect("inject manifest");
        let NodeConfig::Shell { env: env_manifest, .. } = wf_manifest.node_config(id_manifest).unwrap() else {
            panic!("expected shell");
        };
        assert_eq!(
            env_manifest.get("RUSTC_WRAPPER").map(String::as_str),
            Some(wrapper.to_str().unwrap()),
            "MANTLE_RUSTC_MANIFEST should enable mantle-rustc-wrapper auto-injection"
        );

        // 2. LATTICE_NO_RUST_CACHE=1 disables auto-injection AND produces the exact same cache key!
        let mut opt_out_env = opt_in_env.clone();
        opt_out_env.insert("LATTICE_NO_RUST_CACHE".to_owned(), "1".to_owned());
        let (mut wf_opt_out, id_opt_out) = make_wf("./scripts/cargo-serial.sh clippy --locked", &[]);
        inject_pre_commit_shell_context(&mut wf_opt_out, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &opt_out_env,
            git_env: &empty_git_env,
        })
        .expect("inject opt-out");
        let cfg_opt_out = wf_opt_out.node_config(id_opt_out).expect("cfg").clone();
        let NodeConfig::Shell { env: env_opt_out, .. } = &cfg_opt_out else {
            panic!("expected shell");
        };
        assert!(!env_opt_out.contains_key("RUSTC_WRAPPER"), "LATTICE_NO_RUST_CACHE=1 must suppress auto-injection");
        assert_eq!(
            node_execution_cache_key(id_cargo, &cfg_auto, &HashMap::new()),
            node_execution_cache_key(id_opt_out, &cfg_opt_out, &HashMap::new()),
            "RUSTC_WRAPPER must not churn pre-commit cache keys"
        );

        // 3. Explicit caller RUSTC_WRAPPER (including empty "") is NEVER overridden!
        let mut explicit_env = opt_in_env.clone();
        explicit_env.insert("RUSTC_WRAPPER".to_owned(), "/custom/sccache".to_owned());
        let (mut wf_explicit, id_explicit) = make_wf("cargo test --locked", &[]);
        inject_pre_commit_shell_context(&mut wf_explicit, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &explicit_env,
            git_env: &empty_git_env,
        })
        .expect("inject explicit");
        let NodeConfig::Shell { env: env_explicit, .. } = wf_explicit.node_config(id_explicit).unwrap() else {
            panic!("expected shell");
        };
        assert_eq!(
            env_explicit.get("RUSTC_WRAPPER").map(String::as_str),
            Some("/custom/sccache"),
            "explicit caller RUSTC_WRAPPER must never be overridden"
        );

        let mut empty_wrapper_env = opt_in_env.clone();
        empty_wrapper_env.insert("RUSTC_WRAPPER".to_owned(), String::new());
        let (mut wf_empty_wrapper, id_empty_wrapper) = make_wf("cargo test --locked", &[]);
        inject_pre_commit_shell_context(&mut wf_empty_wrapper, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &empty_wrapper_env,
            git_env: &empty_git_env,
        })
        .expect("inject empty wrapper");
        let NodeConfig::Shell {
            env: env_empty_wrapper, ..
        } = wf_empty_wrapper.node_config(id_empty_wrapper).unwrap()
        else {
            panic!("expected shell");
        };
        assert_eq!(
            env_empty_wrapper.get("RUSTC_WRAPPER").map(String::as_str),
            Some(""),
            "explicit empty RUSTC_WRAPPER=\"\" must be preserved and suppress auto-injection"
        );

        // 4. Non-cargo shadow node AND cargo-octet do NOT get auto-injected RUSTC_WRAPPER even with
        //    LATTICE_RUST_CACHE=1.
        let (mut wf_shadow, id_shadow) = make_wf("./scripts/verify.sh", &[("LATTICE_STAGED_WORKTREE", "1")]);
        inject_pre_commit_shell_context(&mut wf_shadow, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &opt_in_env,
            git_env: &empty_git_env,
        })
        .expect("inject shadow");
        let NodeConfig::Shell { env: env_shadow, .. } = wf_shadow.node_config(id_shadow).unwrap() else {
            panic!("expected shell");
        };
        assert!(
            !env_shadow.contains_key("RUSTC_WRAPPER"),
            "non-cargo shadow node must NOT auto-inject mantle-rustc-wrapper"
        );

        let (mut wf_octet, id_octet) = make_wf("cargo-octet guard --check src/lib.rs", &[]);
        inject_pre_commit_shell_context(&mut wf_octet, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &opt_in_env,
            git_env: &empty_git_env,
        })
        .expect("inject cargo-octet");
        let NodeConfig::Shell { env: env_octet, .. } = wf_octet.node_config(id_octet).unwrap() else {
            panic!("expected shell");
        };
        assert!(!env_octet.contains_key("RUSTC_WRAPPER"), "cargo-octet must NOT match command_targets_cargo");

        // 5. Built-in index-only command does NOT get RUSTC_WRAPPER.
        let (mut wf_builtin, id_builtin) = make_wf("lattice pre-commit hygiene --ban-secrets --json", &[]);
        inject_pre_commit_shell_context(&mut wf_builtin, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: false,
            staged_sandbox: false,
            caller_env: &opt_in_env,
            git_env: &empty_git_env,
        })
        .expect("inject builtin");
        let NodeConfig::Shell { env: env_builtin, .. } = wf_builtin.node_config(id_builtin).unwrap() else {
            panic!("expected shell");
        };
        assert!(!env_builtin.contains_key("RUSTC_WRAPPER"));
    }

    #[test]
    fn scrub_secret_markers_redacts_auth_basic_token_jwt_env_secrets_and_tab_pem() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let raw = format!(
            concat!(
                "Authorization: Basic dXNlcjpwYXNzd29yZA==\n",
                "Authorization: Token ghp_exampletoken123456\n",
                "jwt={jwt}\n",
                "API_SECRET=my_super_secret_value_123\n",
                "DB_PASSWORD=\"hunter2_password\"\n",
                "AWS_SECRET_",
                "ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n",
                "-----BEGIN\tRSA\tPRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END\tRSA\tPRIVATE KEY-----\n"
            ),
            jwt = jwt
        );
        let scrubbed = scrub_secret_markers(&raw);
        assert!(!scrubbed.contains("dXNlcjpwYXNzd29yZA=="), "{scrubbed}");
        assert!(!scrubbed.contains("ghp_exampletoken"), "{scrubbed}");
        assert!(!scrubbed.contains("SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"), "{scrubbed}");
        assert!(!scrubbed.contains("my_super_secret_value_123"), "{scrubbed}");
        assert!(!scrubbed.contains("hunter2_password"), "{scrubbed}");
        assert!(!scrubbed.contains("wJalrXUtnFEMI"), "{scrubbed}");
        assert!(!scrubbed.contains("MIIEpAIBAAKCAQEA"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_JWT]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_SECRET]"), "{scrubbed}");
        assert!(scrubbed.contains("[REDACTED_PRIVATE_KEY]"), "{scrubbed}");
    }

    #[test]
    fn fix_mode_suppresses_global_staged_sandbox_but_preserves_explicit_node_shadow() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir repo");

        let mut wf = Workflow::new("fix-shadow-mix", crate::engine::workflow::WorkflowTimestamp::epoch());
        let fixer_id = wf.add_shell_node("fixer", "./scripts/fix.sh");
        wf.set_node_config(fixer_id, NodeConfig::Shell {
            command: "./scripts/fix.sh".to_owned(),
            cwd: None,
            env: HashMap::new(),
            timeout_secs: 30,
            pipe_stdin: false,
        });
        let verify_id = wf.add_shell_node("verify", "./scripts/verify.sh");
        let mut verify_env = HashMap::new();
        verify_env.insert("LATTICE_STAGED_WORKTREE".to_owned(), "1".to_owned());
        wf.set_node_config(verify_id, NodeConfig::Shell {
            command: "./scripts/verify.sh".to_owned(),
            cwd: None,
            env: verify_env,
            timeout_secs: 30,
            pipe_stdin: false,
        });

        let mut fixer_only = Workflow::new("fixer-only", crate::engine::workflow::WorkflowTimestamp::epoch());
        let fixer_only_id = fixer_only.add_shell_node("fixer", "./scripts/fix.sh");
        fixer_only.set_node_config(fixer_only_id, NodeConfig::Shell {
            command: "./scripts/fix.sh".to_owned(),
            cwd: None,
            env: HashMap::new(),
            timeout_secs: 30,
            pipe_stdin: false,
        });

        // Global `--staged-sandbox` is suppressed during `fix_mode` for non-annotated fixer nodes.
        assert!(!workflow_needs_shadow_worktree(&fixer_only, true, true));
        assert!(workflow_needs_shadow_worktree(&fixer_only, true, false));
        assert!(!workflow_needs_shadow_worktree(&fixer_only, false, false));

        // Explicit per-node `LATTICE_STAGED_WORKTREE=1` is ALWAYS honored in `fix_mode`.
        assert!(workflow_needs_shadow_worktree(&wf, false, true));
        assert!(workflow_needs_shadow_worktree(&wf, true, true));
        assert!(workflow_needs_shadow_worktree(&wf, false, false));

        // Context injection marks ONLY the explicit shadow node with `LATTICE_REAL_REPO_ROOT`
        // during `fix_mode = true` even when global `staged_sandbox = true`.
        let empty_env = BTreeMap::new();
        inject_pre_commit_shell_context(&mut wf, &ShellContextInput {
            repo_root: &repo,
            staged_key: "head:tree",
            staged_files: &[],
            fix_mode: true,
            staged_sandbox: true,
            caller_env: &empty_env,
            git_env: &empty_env,
        })
        .expect("inject fix+sandbox context");

        let NodeConfig::Shell {
            env: injected_fixer_env,
            ..
        } = wf.node_config(fixer_id).unwrap()
        else {
            panic!("expected shell fixer");
        };
        let NodeConfig::Shell {
            env: injected_verify_env,
            ..
        } = wf.node_config(verify_id).unwrap()
        else {
            panic!("expected shell verifier");
        };
        assert!(
            !injected_fixer_env.contains_key(PRE_COMMIT_REAL_REPO_ROOT_ENV),
            "non-annotated fixer must stay in real working tree under --fix --staged-sandbox"
        );
        assert!(
            !node_uses_shadow_worktree(injected_fixer_env, true, true),
            "non-annotated fixer must NOT match shadow predicate under --fix --staged-sandbox"
        );
        assert!(
            injected_verify_env.contains_key(PRE_COMMIT_REAL_REPO_ROOT_ENV),
            "explicit LATTICE_STAGED_WORKTREE=1 node must keep shadow isolation under --fix"
        );
        assert!(
            node_uses_shadow_worktree(injected_verify_env, true, true),
            "explicit LATTICE_STAGED_WORKTREE=1 node must match shadow predicate under --fix"
        );
        assert!(
            node_uses_shadow_worktree(injected_verify_env, false, true),
            "explicit LATTICE_STAGED_WORKTREE=1 node must match shadow predicate under --fix without --staged-sandbox"
        );
    }
}
