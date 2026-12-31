use std::path::PathBuf;

use clap::Args;
use clap::Subcommand;
use serde::Deserialize;
use serde::Serialize;

use super::DEFAULT_RECEIPT_MAX_AGE_SECS;
use crate::pre_commit_cas::CasImportReport;
use crate::pre_commit_cas::PRE_COMMIT_CAS_ENV;
use crate::pre_commit_cas::PreCommitCasExportArgs;
use crate::pre_commit_cas::PreCommitCasImportArgs;
use crate::pre_commit_daemon::PreCommitDaemonArgs;
use crate::pre_commit_fleet::PreCommitFleetSyncArgs;
use crate::pre_commit_fleet::PreCommitMnemeIngestArgs;
use crate::pre_commit_fleet::PreCommitPreludeArgs;
use crate::pre_commit_mesh::CasPullVerification;
use crate::pre_commit_mesh::FailureBaoEvidence;
use crate::pre_commit_mesh::PreCommitCasPullArgs;
use crate::pre_commit_mesh::PreCommitCasShareArgs;
use crate::pre_commit_mesh::SignedProofEnvelope;
use crate::pre_commit_remediation::RemediationViolation;
use crate::pre_commit_semantic::PreCommitClaimFenceArgs;
use crate::pre_commit_semantic::PreCommitCommitMsgArgs;
use crate::pre_commit_semantic::PreCommitImpactTestsArgs;
use crate::pre_commit_semantic::PreCommitSchemaDiffArgs;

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
pub(super) struct PreCommitIncidentReport {
    pub(super) schema: &'static str,
    pub(super) tree_oid: String,
    pub(super) staged_key: String,
    pub(super) workflow_path: String,
    pub(super) workflow_name: String,
    pub(super) workflow_revision: String,
    pub(super) run_id: u64,
    pub(super) timestamp_epoch_secs: u64,
    pub(super) failed_nodes: Vec<PreCommitFailedNodeJson>,
    pub(super) violations: Vec<RemediationViolation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) mneme_bundle_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bao_evidence: Option<FailureBaoEvidence>,
    pub(super) replay_hint: String,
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
pub(super) struct PreCommitInstallReport {
    pub(super) schema: &'static str,
    pub(super) mode: &'static str,
    pub(super) hook_path: String,
    pub(super) installed: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct HygieneViolationJson {
    pub(super) rule: String,
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) message: String,
}

#[derive(Debug, Serialize)]
pub(super) struct PreCommitHygieneReport {
    pub(super) schema: &'static str,
    pub(super) status: &'static str,
    pub(super) staged_count: usize,
    pub(super) violations: Vec<HygieneViolationJson>,
}

#[derive(Debug, Serialize)]
pub(super) struct PreCommitVerifyReceiptReport {
    pub(super) schema: &'static str,
    pub(super) verified: bool,
    pub(super) tree_oid: String,
    pub(super) receipt_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) age_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
    pub(super) passed_nodes: Vec<String>,
    pub(super) skipped_nodes: Vec<String>,
    pub(super) signed: bool,
    pub(super) signature_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) signer_pubkey_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bao_root_blake3: Option<String>,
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
pub(super) struct PreCommitCasPullReport {
    pub(super) schema: &'static str,
    pub(super) cas_dir: String,
    pub(super) verification: CasPullVerification,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) import: Option<CasImportReport>,
}

#[derive(Debug, Serialize)]
pub(super) struct NickelCheckItemJson {
    pub(super) mode: &'static str,
    pub(super) path: String,
    pub(super) passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
    pub(super) elapsed_ms: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct PreCommitNickelCheckReport {
    pub(super) schema: &'static str,
    pub(super) status: &'static str,
    pub(super) checked: usize,
    pub(super) failed: usize,
    pub(super) elapsed_ms: u64,
    pub(super) results: Vec<NickelCheckItemJson>,
}
