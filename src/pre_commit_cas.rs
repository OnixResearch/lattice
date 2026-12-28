//! Shared cross-worktree content-addressed proof cache (`--shared-cas` / `LATTICE_PRECOMMIT_CAS`).
//!
//! Stores:
//! - Clean subtree/node outputs under `<cas>/nodes/<blake3_key>.json` keyed by
//!   `(repo_identity, workflow_revision, node_input_hash, toolchain_fingerprint)` (written
//!   atomically with mode `0600` inside `0700` dirs ONLY when
//!   `!node_is_dirty && !fix_mode && exit_code == 0`).
//! - Verified `HEAD^{tree}` receipts under `<cas>/receipts/<blake3_key>.json` keyed by
//!   `blake3(tree_oid || "\0" || workflow_path || "\0" || workflow_revision)` (written atomically
//!   with mode `0600` ONLY when `succeeded && strict && run_sim && worktree_clean`).
//! - Self-verifying BLAKE3-hashed bundle export/import (`cas-export` / `cas-import`) for
//!   cross-machine proof synchronization (`lattice.pre-commit-cas-bundle.v1`).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use clap::Args;
use parking_lot::Mutex;
use serde::Deserialize;
use serde::Serialize;

use crate::engine::value::ContentHash;
use crate::engine::value::Value;
use crate::engine::workflow::PortId;
use crate::pre_commit::PRE_COMMIT_RECEIPT_SCHEMA;
use crate::pre_commit::PreCommitReceipt;

/// Environment variable overriding the shared cross-worktree proof CAS directory.
pub const PRE_COMMIT_CAS_ENV: &str = "LATTICE_PRECOMMIT_CAS";

/// Wire schema identifier for shared CAS node output entries.
pub const PRE_COMMIT_CAS_NODE_SCHEMA: &str = "lattice.pre-commit-cas-node.v1";

/// Wire schema identifier for `lattice pre-commit cas-export` / `cas-import` bundles.
pub const PRE_COMMIT_CAS_BUNDLE_SCHEMA: &str = "lattice.pre-commit-cas-bundle.v1";

/// Wire schema identifier for `lattice pre-commit cas-export --json` reports.
pub const PRE_COMMIT_CAS_EXPORT_SCHEMA: &str = "lattice.pre-commit-cas-export.v1";

/// Wire schema identifier for `lattice pre-commit cas-import --json` reports.
pub const PRE_COMMIT_CAS_IMPORT_SCHEMA: &str = "lattice.pre-commit-cas-import.v1";

const GIT_ENV_KEYS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
];

/// CLI arguments for `lattice pre-commit cas-export`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitCasExportArgs {
    /// Destination path for the self-verifying BLAKE3 CAS bundle JSON.
    #[arg(long, value_name = "PATH")]
    pub out: PathBuf,

    /// Shared cross-worktree proof CAS directory to export from.
    #[arg(long, env = PRE_COMMIT_CAS_ENV, value_name = "DIR")]
    pub shared_cas: Option<PathBuf>,

    /// Emit machine-readable JSON (`lattice.pre-commit-cas-export.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit cas-import`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitCasImportArgs {
    /// Path to a self-verifying BLAKE3 CAS bundle JSON (`lattice.pre-commit-cas-bundle.v1`).
    #[arg(long, value_name = "PATH")]
    pub bundle: PathBuf,

    /// Shared cross-worktree proof CAS directory to import into.
    #[arg(long, env = PRE_COMMIT_CAS_ENV, value_name = "DIR")]
    pub shared_cas: Option<PathBuf>,

    /// Emit machine-readable JSON (`lattice.pre-commit-cas-import.v1`).
    #[arg(long)]
    pub json: bool,
}

/// Single content-addressed entry in an exported CAS bundle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CasBundleItem {
    pub key: String,
    pub content_blake3: String,
    pub payload: serde_json::Value,
}

/// Deterministic, self-verifying BLAKE3-hashed bundle for cross-machine CAS sync.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CasExportBundle {
    pub schema: String,
    pub bundle_blake3: String,
    pub nodes: Vec<CasBundleItem>,
    pub receipts: Vec<CasBundleItem>,
}

/// Report emitted by `lattice pre-commit cas-export --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CasExportReport {
    pub schema: String,
    pub cas_dir: String,
    pub out_path: String,
    pub bundle_blake3: String,
    pub exported_nodes: usize,
    pub exported_receipts: usize,
}

/// Report emitted by `lattice pre-commit cas-import --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CasImportReport {
    pub schema: String,
    pub cas_dir: String,
    pub bundle_path: String,
    pub bundle_blake3: String,
    pub imported_nodes: usize,
    pub skipped_nodes: usize,
    pub imported_receipts: usize,
    pub skipped_receipts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CasNodeEntry {
    schema: String,
    #[serde(default)]
    repo_identity: String,
    workflow_revision: String,
    input_hash: String,
    toolchain_fingerprint: String,
    outputs: HashMap<PortId, Value>,
    timestamp_epoch_secs: u64,
}

fn is_truthy_str(raw: &str) -> bool {
    let t = raw.trim();
    t == "1" || t.eq_ignore_ascii_case("true")
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| is_truthy_str(&v))
}

fn apply_git_env(cmd: &mut Command, git_env: &BTreeMap<String, String>) {
    for key in GIT_ENV_KEYS {
        cmd.env_remove(key);
    }
    for (k, v) in git_env {
        cmd.env(k, v);
    }
}

/// Resolve the shared CAS directory using ONLY explicit arguments and `caller_env`
/// (zero daemon-process `std::env::var` fallbacks for `LATTICE_NO_SHARED_CAS`,
/// `LATTICE_PRECOMMIT_CAS`, or `XDG_CACHE_HOME`).
#[must_use]
pub fn resolve_shared_cas_dir_with_env(
    explicit: Option<&Path>,
    no_shared_cas: bool,
    caller_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    if no_shared_cas {
        return None;
    }
    if let Some(dir) = explicit
        && !dir.as_os_str().is_empty()
    {
        return Some(dir.to_path_buf());
    }
    if caller_env
        .get("LATTICE_NO_SHARED_CAS")
        .is_some_and(|v| is_truthy_str(v))
    {
        return None;
    }
    if let Some(raw) = caller_env
        .get(PRE_COMMIT_CAS_ENV)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(raw));
    }
    if let Some(xdg) = caller_env
        .get("XDG_CACHE_HOME")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(xdg).join("lattice").join("precommit-cas"));
    }
    home::home_dir().map(|h| h.join(".cache").join("lattice").join("precommit-cas"))
}

/// Resolve the shared CAS directory for standalone CLI invocations according to
/// `--no-shared-cas`, explicit `--shared-cas`, `LATTICE_PRECOMMIT_CAS`,
/// `$XDG_CACHE_HOME/lattice/precommit-cas`, or `$HOME/.cache/lattice/precommit-cas`.
#[must_use]
pub fn resolve_shared_cas_dir(
    explicit: Option<&Path>,
    no_shared_cas: bool,
    env_override: Option<&str>,
) -> Option<PathBuf> {
    if no_shared_cas {
        return None;
    }
    if let Some(dir) = explicit
        && !dir.as_os_str().is_empty()
    {
        return Some(dir.to_path_buf());
    }
    if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    if env_flag_enabled("LATTICE_NO_SHARED_CAS") {
        return None;
    }
    if let Some(raw) = std::env::var_os(PRE_COMMIT_CAS_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("lattice").join("precommit-cas"));
    }
    home::home_dir().map(|h| h.join(".cache").join("lattice").join("precommit-cas"))
}

/// Compute a canonical repository identity that is identical across all worktrees, clones, and
/// machines of the same git repository (`git rev-list --max-parents=0 HEAD` root commit OIDs),
/// falling back to the canonical `git rev-parse --git-common-dir` path for unborn `HEAD`.
#[must_use]
pub fn resolve_repo_identity(repo_root: &Path, git_env: &BTreeMap<String, String>) -> String {
    let mut roots_cmd = Command::new("git");
    roots_cmd
        .arg("-C")
        .arg(repo_root)
        .args(["rev-list", "--max-parents=0", "HEAD"]);
    apply_git_env(&mut roots_cmd, git_env);
    if let Ok(out) = roots_cmd.output()
        && out.status.success()
    {
        let mut root_oids: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        root_oids.sort();
        root_oids.dedup();
        if !root_oids.is_empty() {
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"lattice.repo-identity.roots.v1\0");
            for oid in &root_oids {
                hasher.update(oid.as_bytes());
                hasher.update(b"\n");
            }
            return hasher.finalize().to_hex().to_string();
        }
    }

    // Fallback for unborn HEAD: hash the canonical `--git-common-dir`.
    let mut common_cmd = Command::new("git");
    common_cmd
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--git-common-dir"]);
    apply_git_env(&mut common_cmd, git_env);
    let resolved_common = match common_cmd.output() {
        Ok(out) if out.status.success() => {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if raw.is_empty() {
                repo_root.to_path_buf()
            } else {
                let path = PathBuf::from(raw);
                let abs = if path.is_absolute() {
                    path
                } else {
                    repo_root.join(path)
                };
                fs::canonicalize(&abs).unwrap_or(abs)
            }
        }
        _ => fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf()),
    };

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.repo-identity.common-dir.v1\0");
    hasher.update(resolved_common.as_os_str().as_encoded_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Caller-env-keyed deterministic toolchain fingerprint (`lattice` version + binary metadata +
/// `rustc --version` + `cargo --version` + `cargo clippy --version` + OS/arch) resolved using the
/// caller's `PATH` and `RUSTUP_TOOLCHAIN` so a long-lived `lattice-guardd` daemon never serves
/// stale fingerprints across different repos/devshells.
#[must_use]
pub fn toolchain_fingerprint_for_env(caller_env: &BTreeMap<String, String>) -> String {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    let path_val = caller_env.get("PATH").map(String::as_str).unwrap_or("");
    let rustup_tc = caller_env
        .get("RUSTUP_TOOLCHAIN")
        .map(String::as_str)
        .unwrap_or("");
    let rustup_home = caller_env.get("RUSTUP_HOME").map(String::as_str).unwrap_or("");
    let cargo_home = caller_env.get("CARGO_HOME").map(String::as_str).unwrap_or("");
    let cache_key = format!("{path_val}\0{rustup_tc}\0{rustup_home}\0{cargo_home}");

    if let Some(cached) = cache.lock().get(&cache_key).cloned() {
        return cached;
    }

    let computed = compute_toolchain_fingerprint(caller_env);
    let mut guard = cache.lock();
    if guard.len() >= 128 && !guard.contains_key(&cache_key) {
        guard.clear();
    }
    guard.insert(cache_key, computed.clone());
    computed
}

/// Process-environment convenience wrapper around [`toolchain_fingerprint_for_env`].
#[must_use]
pub fn toolchain_fingerprint() -> String {
    let mut env = BTreeMap::new();
    for key in ["PATH", "RUSTUP_TOOLCHAIN", "RUSTUP_HOME", "CARGO_HOME"] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    toolchain_fingerprint_for_env(&env)
}

fn run_version_probe(program: &str, args: &[&str], caller_env: &BTreeMap<String, String>) -> Option<Vec<u8>> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(path) = caller_env.get("PATH").filter(|v| !v.is_empty()) {
        cmd.env("PATH", path);
    }
    for key in ["RUSTUP_TOOLCHAIN", "RUSTUP_HOME", "CARGO_HOME"] {
        if let Some(val) = caller_env.get(key).filter(|v| !v.is_empty()) {
            cmd.env(key, val);
        } else {
            cmd.env_remove(key);
        }
    }
    let out = cmd.output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn compute_toolchain_fingerprint(caller_env: &BTreeMap<String, String>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit.toolchain.v2\0");
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update(b"\0");
    hasher.update(std::env::consts::OS.as_bytes());
    hasher.update(b"\0");
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update(b"\0");

    if let Ok(exe) = std::env::current_exe()
        && let Ok(meta) = fs::metadata(&exe)
    {
        hasher.update(&meta.len().to_le_bytes());
        if let Ok(modified) = meta.modified()
            && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
        {
            hasher.update(&dur.as_secs().to_le_bytes());
            hasher.update(&dur.subsec_nanos().to_le_bytes());
        }
    }
    hasher.update(b"\0");

    if let Some(tc) = caller_env.get("RUSTUP_TOOLCHAIN").filter(|v| !v.is_empty()) {
        hasher.update(tc.as_bytes());
    }
    hasher.update(b"\0");

    match run_version_probe("rustc", &["--version"], caller_env) {
        Some(stdout) => {
            hasher.update(&stdout);
        }
        None => {
            hasher.update(b"no-rustc");
        }
    }
    hasher.update(b"\0");

    match run_version_probe("cargo", &["--version"], caller_env) {
        Some(stdout) => {
            hasher.update(&stdout);
        }
        None => {
            hasher.update(b"no-cargo");
        }
    }
    hasher.update(b"\0");

    match run_version_probe("cargo", &["clippy", "--version"], caller_env) {
        Some(stdout) => {
            hasher.update(&stdout);
        }
        None => {
            hasher.update(b"no-clippy");
        }
    }

    hasher.finalize().to_hex().to_string()
}

fn validate_hex_token(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(format!("invalid {label} for shared CAS: '{raw}'"));
    }
    Ok(trimmed.to_owned())
}

fn normalize_workflow_path(workflow_path: &str) -> &str {
    workflow_path.trim().trim_start_matches("./")
}

/// Deterministic BLAKE3 key for a shared CAS receipt:
/// `blake3(tree_oid || "\0" || workflow_path || "\0" || workflow_revision)`.
pub fn receipt_cache_key(
    tree_oid: &str,
    workflow_path: &str,
    workflow_revision: &str,
) -> Result<String, String> {
    let clean_oid = validate_hex_token(tree_oid, "tree OID")?;
    let clean_wf = normalize_workflow_path(workflow_path);
    let mut hasher = blake3::Hasher::new();
    hasher.update(clean_oid.as_bytes());
    hasher.update(b"\0");
    hasher.update(clean_wf.as_bytes());
    hasher.update(b"\0");
    hasher.update(workflow_revision.trim().as_bytes());
    Ok(hasher.finalize().to_hex().to_string())
}

fn compute_node_cache_key(
    repo_identity: &str,
    workflow_revision: &str,
    input_hash: &ContentHash,
    toolchain_fp: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit.cas.node.v2\0");
    hasher.update(repo_identity.as_bytes());
    hasher.update(b"\0");
    hasher.update(workflow_revision.as_bytes());
    hasher.update(b"\0");
    hasher.update(&input_hash.0);
    hasher.update(b"\0");
    hasher.update(toolchain_fp.as_bytes());
    hasher.finalize().to_hex().to_string()
}

const MANTLE_ENV_KEYS: [&str; 4] = [
    "PATH",
    "KILN_MANTLE_STORE",
    "KILN_MANTLE_STATE",
    "KILN_MANTLE_STORE_PREFIX",
];

fn extract_mantle_env(caller_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in MANTLE_ENV_KEYS {
        if let Some(val) = caller_env.get(key).filter(|v| !v.is_empty()) {
            out.insert(key.to_owned(), val.clone());
        }
    }
    out
}

fn apply_mantle_env(cmd: &mut Command, caller_env: &BTreeMap<String, String>) {
    for key in MANTLE_ENV_KEYS {
        if let Some(val) = caller_env.get(key).filter(|v| !v.is_empty()) {
            cmd.env(key, val);
        } else if key != "PATH" {
            cmd.env_remove(key);
        }
    }
}

/// Optionally mirror a local CAS file or bundle into the Mantle CA store via
/// `mantle store add-path --json <path>` using explicit `caller_env`, returning the
/// resulting Mantle store path if available (respecting `LATTICE_NO_MANTLE_CAS=1`).
#[must_use]
pub fn mirror_to_mantle_store_with_env(
    path: &Path,
    caller_env: &BTreeMap<String, String>,
) -> Option<String> {
    if caller_env
        .get("LATTICE_NO_MANTLE_CAS")
        .is_some_and(|v| is_truthy_str(v))
    {
        return None;
    }
    let mut cmd = Command::new("mantle");
    cmd.args(["store", "add-path", "--json"]).arg(path);
    apply_mantle_env(&mut cmd, caller_env);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    parsed
        .get("store_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Process-environment convenience wrapper around [`mirror_to_mantle_store_with_env`].
#[must_use]
pub fn mirror_to_mantle_store(path: &Path) -> Option<String> {
    if env_flag_enabled("LATTICE_NO_MANTLE_CAS") {
        return None;
    }
    let mut env = BTreeMap::new();
    for key in MANTLE_ENV_KEYS {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            env.insert(key.to_owned(), val);
        }
    }
    mirror_to_mantle_store_with_env(path, &env)
}

/// Cached optional probe of `mantle store sandbox-hash --json` for `caller_env`.
///
/// Returns `None` when `LATTICE_NO_MANTLE_CAS=1` or when `mantle` is unavailable.
#[must_use]
pub fn mantle_sandbox_hash(caller_env: &BTreeMap<String, String>) -> Option<String> {
    if caller_env
        .get("LATTICE_NO_MANTLE_CAS")
        .is_some_and(|v| is_truthy_str(v))
    {
        return None;
    }
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    let path_val = caller_env.get("PATH").map(String::as_str).unwrap_or("");
    let store_dir = caller_env
        .get("KILN_MANTLE_STORE")
        .map(String::as_str)
        .unwrap_or("");
    let store_prefix = caller_env
        .get("KILN_MANTLE_STORE_PREFIX")
        .map(String::as_str)
        .unwrap_or("");
    let state_dir = caller_env
        .get("KILN_MANTLE_STATE")
        .map(String::as_str)
        .unwrap_or("");
    let cache_key = format!("{path_val}\0{store_dir}\0{store_prefix}\0{state_dir}");

    if let Some(cached) = cache.lock().get(&cache_key).cloned() {
        return Some(cached);
    }

    let mut cmd = Command::new("mantle");
    cmd.args(["store", "sandbox-hash", "--json"]);
    apply_mantle_env(&mut cmd, caller_env);
    let computed = cmd
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<serde_json::Value>(&out.stdout).ok())
        .and_then(|json| {
            json.get("digest")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

    if let Some(ref digest) = computed {
        let mut guard = cache.lock();
        if guard.len() >= 128 && !guard.contains_key(&cache_key) {
            guard.clear();
        }
        guard.insert(cache_key, digest.clone());
    }
    computed
}

/// Cross-worktree content-addressed proof store for pre-commit node outputs and receipts.
#[derive(Debug, Clone)]
pub struct SharedPreCommitCas {
    root: PathBuf,
    repo_identity: String,
    toolchain_fp: String,
    mantle_mirror_enabled: bool,
    mantle_env: BTreeMap<String, String>,
}

impl SharedPreCommitCas {
    /// Open a shared CAS handle rooted at `root` using process env toolchain fingerprint.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            repo_identity: String::new(),
            toolchain_fp: toolchain_fingerprint(),
            mantle_mirror_enabled: false,
            mantle_env: BTreeMap::new(),
        }
    }

    /// Open a shared CAS handle scoped to a canonical `repo_identity` and caller environment.
    #[must_use]
    pub fn for_repo_and_env(
        root: PathBuf,
        repo_identity: String,
        caller_env: &BTreeMap<String, String>,
    ) -> Self {
        let mantle_mirror_enabled = caller_env
            .get("LATTICE_MANTLE_CAS")
            .is_some_and(|v| is_truthy_str(v))
            && !caller_env
                .get("LATTICE_NO_MANTLE_CAS")
                .is_some_and(|v| is_truthy_str(v));
        let mantle_env = if mantle_mirror_enabled {
            extract_mantle_env(caller_env)
        } else {
            BTreeMap::new()
        };
        Self {
            root,
            repo_identity,
            toolchain_fp: toolchain_fingerprint_for_env(caller_env),
            mantle_mirror_enabled,
            mantle_env,
        }
    }

    /// Construct a shared CAS handle with an explicit toolchain fingerprint (for tests).
    #[must_use]
    pub fn with_toolchain_fingerprint(root: PathBuf, toolchain_fp: String) -> Self {
        Self {
            root,
            repo_identity: String::new(),
            toolchain_fp,
            mantle_mirror_enabled: false,
            mantle_env: BTreeMap::new(),
        }
    }

    /// Attach a canonical repository identity to this CAS handle.
    #[must_use]
    pub fn with_repo_identity(mut self, repo_identity: String) -> Self {
        self.repo_identity = repo_identity;
        self
    }

    /// Root directory of the shared CAS.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Canonical repository identity folded into node keys.
    #[must_use]
    pub fn repo_identity(&self) -> &str {
        &self.repo_identity
    }

    /// Active toolchain fingerprint folded into node keys.
    #[must_use]
    pub fn toolchain_fingerprint(&self) -> &str {
        &self.toolchain_fp
    }

    /// Compute the deterministic BLAKE3 hex key for a cached node output.
    #[must_use]
    pub fn node_cache_key(&self, workflow_revision: &str, input_hash: &ContentHash) -> String {
        compute_node_cache_key(
            &self.repo_identity,
            workflow_revision,
            input_hash,
            &self.toolchain_fp,
        )
    }

    /// Path to a cached node output JSON entry.
    #[must_use]
    pub fn node_entry_path(&self, workflow_revision: &str, input_hash: &ContentHash) -> PathBuf {
        let key = self.node_cache_key(workflow_revision, input_hash);
        self.root.join("nodes").join(format!("{key}.json"))
    }

    /// Look up cached node outputs in the shared CAS. Corrupt/missing entries return `None`.
    #[must_use]
    pub fn get_node_outputs(
        &self,
        workflow_revision: &str,
        input_hash: &ContentHash,
    ) -> Option<HashMap<PortId, Value>> {
        let path = self.node_entry_path(workflow_revision, input_hash);
        let raw = fs::read_to_string(&path).ok()?;
        let entry: CasNodeEntry = serde_json::from_str(&raw).ok()?;
        if entry.schema != PRE_COMMIT_CAS_NODE_SCHEMA {
            return None;
        }
        if entry.repo_identity != self.repo_identity {
            return None;
        }
        if entry.workflow_revision != workflow_revision {
            return None;
        }
        if entry.toolchain_fingerprint != self.toolchain_fp {
            return None;
        }
        if entry.input_hash != hex::encode(input_hash.0) {
            return None;
        }
        Some(entry.outputs)
    }

    /// Atomically persist clean, successful node outputs into `<cas>/nodes/<blake3_key>.json`
    /// with mode `0600` inside `0700` directories.
    pub fn put_node_outputs(
        &self,
        workflow_revision: &str,
        input_hash: &ContentHash,
        outputs: &HashMap<PortId, Value>,
    ) -> Result<PathBuf, String> {
        let path = self.node_entry_path(workflow_revision, input_hash);
        let entry = CasNodeEntry {
            schema: PRE_COMMIT_CAS_NODE_SCHEMA.to_owned(),
            repo_identity: self.repo_identity.clone(),
            workflow_revision: workflow_revision.to_owned(),
            input_hash: hex::encode(input_hash.0),
            toolchain_fingerprint: self.toolchain_fp.clone(),
            outputs: outputs.clone(),
            timestamp_epoch_secs: current_epoch_secs(),
        };
        write_json_atomic_0600(&self.root, &path, &entry)?;
        if self.mantle_mirror_enabled {
            let _ = mirror_to_mantle_store_with_env(&path, &self.mantle_env);
        }
        Ok(path)
    }

    /// Validate `tree_oid` and return legacy `<cas>/receipts/<tree_oid>.json`.
    pub fn receipt_path(&self, tree_oid: &str) -> Result<PathBuf, String> {
        let trimmed = validate_hex_token(tree_oid, "tree OID")?;
        Ok(self.root.join("receipts").join(format!("{trimmed}.json")))
    }

    /// Return keyed `<cas>/receipts/<blake3(tree_oid\0workflow_path\0workflow_revision)>.json`.
    pub fn keyed_receipt_path(
        &self,
        tree_oid: &str,
        workflow_path: &str,
        workflow_revision: &str,
    ) -> Result<PathBuf, String> {
        let key = receipt_cache_key(tree_oid, workflow_path, workflow_revision)?;
        Ok(self.root.join("receipts").join(format!("{key}.json")))
    }

    /// Return legacy `<cas>/receipts/<tree_oid>.json` if present on disk.
    #[must_use]
    pub fn get_receipt_path_if_exists(&self, tree_oid: &str) -> Option<PathBuf> {
        let path = self.receipt_path(tree_oid).ok()?;
        path.is_file().then_some(path)
    }

    /// Return keyed receipt path if present, falling back to legacy `<tree_oid>.json` ONLY when
    /// the legacy receipt matches `workflow_path` and `workflow_revision`.
    #[must_use]
    pub fn get_keyed_receipt_path_if_exists(
        &self,
        tree_oid: &str,
        workflow_path: &str,
        workflow_revision: &str,
    ) -> Option<PathBuf> {
        if let Ok(keyed) = self.keyed_receipt_path(tree_oid, workflow_path, workflow_revision)
            && keyed.is_file()
        {
            return Some(keyed);
        }
        if let Some(legacy) = self.get_receipt_path_if_exists(tree_oid)
            && let Ok(raw) = fs::read_to_string(&legacy)
            && let Ok(receipt) = serde_json::from_str::<PreCommitReceipt>(&raw)
            && normalize_workflow_path(&receipt.workflow_path) == normalize_workflow_path(workflow_path)
            && receipt.workflow_revision == workflow_revision
        {
            return Some(legacy);
        }
        None
    }

    /// Atomically persist a verified passing receipt into
    /// `<cas>/receipts/<blake3(tree_oid\0workflow_path\0workflow_revision)>.json`.
    pub fn put_keyed_receipt<T: Serialize>(
        &self,
        tree_oid: &str,
        workflow_path: &str,
        workflow_revision: &str,
        receipt: &T,
    ) -> Result<PathBuf, String> {
        let path = self.keyed_receipt_path(tree_oid, workflow_path, workflow_revision)?;
        write_json_atomic_0600(&self.root, &path, receipt)?;
        if self.mantle_mirror_enabled {
            let _ = mirror_to_mantle_store_with_env(&path, &self.mantle_env);
        }
        Ok(path)
    }

    /// Atomically persist a verified passing receipt into legacy `<cas>/receipts/<tree_oid>.json`.
    pub fn put_receipt<T: Serialize>(&self, tree_oid: &str, receipt: &T) -> Result<PathBuf, String> {
        let path = self.receipt_path(tree_oid)?;
        write_json_atomic_0600(&self.root, &path, receipt)?;
        Ok(path)
    }

    /// Remove stale CAS receipt(s) matching `tree_oid` (and optional `workflow_path` /
    /// `workflow_revision`), including both keyed and legacy paths.
    pub fn remove_receipt(
        &self,
        tree_oid: &str,
        workflow_path: Option<&str>,
        workflow_revision: Option<&str>,
    ) {
        if let (Some(wf_path), Some(wf_rev)) = (workflow_path, workflow_revision)
            && !wf_rev.trim().is_empty()
            && let Ok(keyed) = self.keyed_receipt_path(tree_oid, wf_path, wf_rev)
        {
            let _ = fs::remove_file(keyed);
        }

        // Remove legacy `<tree_oid>.json` if it matches the target workflow (or when workflow is unknown).
        if let Ok(legacy) = self.receipt_path(tree_oid)
            && legacy.is_file()
        {
            let should_remove = match workflow_path {
                None => true,
                Some(target_wf) => fs::read_to_string(&legacy)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<PreCommitReceipt>(&raw).ok())
                    .is_none_or(|r| {
                        r.tree_oid == tree_oid
                            && normalize_workflow_path(&r.workflow_path) == normalize_workflow_path(target_wf)
                    }),
            };
            if should_remove {
                let _ = fs::remove_file(legacy);
            }
        }

        // If workflow_revision is absent (e.g. Step 1 failure or static load failure), scan
        // `<cas>/receipts/*.json` and delete any receipt belonging to `tree_oid` (filtered by
        // `workflow_path` when supplied).
        if workflow_revision.is_none_or(|r| r.trim().is_empty()) {
            let receipts_dir = self.root.join("receipts");
            if let Ok(entries) = fs::read_dir(&receipts_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    let Ok(raw) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let Ok(receipt) = serde_json::from_str::<PreCommitReceipt>(&raw) else {
                        continue;
                    };
                    if receipt.tree_oid != tree_oid {
                        continue;
                    }
                    if let Some(target_wf) = workflow_path
                        && normalize_workflow_path(&receipt.workflow_path)
                            != normalize_workflow_path(target_wf)
                    {
                        continue;
                    }
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}

fn compute_bundle_blake3(nodes: &[CasBundleItem], receipts: &[CasBundleItem]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit-cas-bundle.v1\0");
    hasher.update(b"nodes\0");
    for item in nodes {
        hasher.update(item.key.as_bytes());
        hasher.update(b":");
        hasher.update(item.content_blake3.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"receipts\0");
    for item in receipts {
        hasher.update(item.key.as_bytes());
        hasher.update(b":");
        hasher.update(item.content_blake3.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

fn canonical_payload_blake3(payload: &serde_json::Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(payload)
        .map_err(|error| format!("failed to canonicalize CAS payload JSON: {error}"))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn verify_node_bundle_item(item: &CasBundleItem) -> Result<(), String> {
    let key = validate_hex_token(&item.key, "node key")?;
    if key != item.key || key.len() != 64 {
        return Err(format!("invalid node CAS key '{}': expected 64-char hex", item.key));
    }
    let expected_content = canonical_payload_blake3(&item.payload)?;
    if item.content_blake3 != expected_content {
        return Err(format!(
            "node CAS entry '{}' failed content BLAKE3 verification (expected {}, got {})",
            item.key, expected_content, item.content_blake3
        ));
    }
    let entry: CasNodeEntry = serde_json::from_value(item.payload.clone())
        .map_err(|error| format!("invalid CAS node entry '{}': {error}", item.key))?;
    if entry.schema != PRE_COMMIT_CAS_NODE_SCHEMA {
        return Err(format!(
            "unexpected CAS node schema '{}' for key '{}'",
            entry.schema, item.key
        ));
    }
    let raw_hash = hex::decode(&entry.input_hash)
        .map_err(|error| format!("invalid input_hash hex in CAS node '{}': {error}", item.key))?;
    let hash_arr: [u8; 32] = raw_hash
        .try_into()
        .map_err(|_| format!("invalid input_hash length in CAS node '{}'", item.key))?;
    let recomputed_key = compute_node_cache_key(
        &entry.repo_identity,
        &entry.workflow_revision,
        &ContentHash(hash_arr),
        &entry.toolchain_fingerprint,
    );
    if recomputed_key != item.key {
        return Err(format!(
            "CAS node key '{}' does not match recomputed BLAKE3 key '{recomputed_key}'",
            item.key
        ));
    }
    Ok(())
}

fn verify_receipt_bundle_item(item: &CasBundleItem) -> Result<(), String> {
    let key = validate_hex_token(&item.key, "receipt key")?;
    if key != item.key {
        return Err(format!("invalid receipt CAS key '{}'", item.key));
    }
    let expected_content = canonical_payload_blake3(&item.payload)?;
    if item.content_blake3 != expected_content {
        return Err(format!(
            "receipt CAS entry '{}' failed content BLAKE3 verification (expected {}, got {})",
            item.key, expected_content, item.content_blake3
        ));
    }
    let receipt: PreCommitReceipt = serde_json::from_value(item.payload.clone())
        .map_err(|error| format!("invalid CAS receipt entry '{}': {error}", item.key))?;
    if receipt.schema != PRE_COMMIT_RECEIPT_SCHEMA {
        return Err(format!(
            "unexpected receipt schema '{}' for key '{}'",
            receipt.schema, item.key
        ));
    }
    if !(receipt.succeeded && receipt.strict && receipt.run_sim && receipt.worktree_clean) {
        return Err(format!(
            "refusing to import non-clean or failing receipt '{}'",
            item.key
        ));
    }
    let expected_keyed = receipt_cache_key(
        &receipt.tree_oid,
        &receipt.workflow_path,
        &receipt.workflow_revision,
    )?;
    if item.key != expected_keyed && item.key != receipt.tree_oid {
        return Err(format!(
            "CAS receipt key '{}' does not match keyed BLAKE3 '{expected_keyed}' or tree OID '{}'",
            item.key, receipt.tree_oid
        ));
    }
    Ok(())
}

/// Export all clean, verified node outputs and receipts from `cas_dir` into a deterministic,
/// self-verifying BLAKE3-hashed JSON bundle at `out_path` (atomic `0600` write).
pub fn export_shared_cas_bundle(cas_dir: &Path, out_path: &Path) -> Result<CasExportReport, String> {
    let mut nodes: Vec<CasBundleItem> = Vec::new();
    let nodes_dir = cas_dir.join("nodes");
    if nodes_dir.is_dir() {
        let entries = fs::read_dir(&nodes_dir)
            .map_err(|error| format!("failed to read CAS nodes dir {}: {error}", nodes_dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") || !path.is_file() {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Ok(content_blake3) = canonical_payload_blake3(&payload) else {
                continue;
            };
            let item = CasBundleItem {
                key: stem.to_owned(),
                content_blake3,
                payload,
            };
            if verify_node_bundle_item(&item).is_ok() {
                nodes.push(item);
            }
        }
    }
    nodes.sort_by(|a, b| a.key.cmp(&b.key));

    let mut receipts: Vec<CasBundleItem> = Vec::new();
    let receipts_dir = cas_dir.join("receipts");
    if receipts_dir.is_dir() {
        let entries = fs::read_dir(&receipts_dir).map_err(|error| {
            format!("failed to read CAS receipts dir {}: {error}", receipts_dir.display())
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") || !path.is_file() {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Ok(content_blake3) = canonical_payload_blake3(&payload) else {
                continue;
            };
            let item = CasBundleItem {
                key: stem.to_owned(),
                content_blake3,
                payload,
            };
            if verify_receipt_bundle_item(&item).is_ok() {
                receipts.push(item);
            }
        }
    }
    receipts.sort_by(|a, b| a.key.cmp(&b.key));

    let bundle_blake3 = compute_bundle_blake3(&nodes, &receipts);
    let exported_nodes = nodes.len();
    let exported_receipts = receipts.len();
    let bundle = CasExportBundle {
        schema: PRE_COMMIT_CAS_BUNDLE_SCHEMA.to_owned(),
        bundle_blake3: bundle_blake3.clone(),
        nodes,
        receipts,
    };

    write_file_json_atomic_0600(out_path, &bundle)?;

    Ok(CasExportReport {
        schema: PRE_COMMIT_CAS_EXPORT_SCHEMA.to_owned(),
        cas_dir: cas_dir.display().to_string(),
        out_path: out_path.display().to_string(),
        bundle_blake3,
        exported_nodes,
        exported_receipts,
    })
}

/// Validate every BLAKE3 digest in `bundle_path` and atomically import missing clean node entries
/// and receipts into `cas_dir` (mode `0600` files inside `0700` dirs, skipping existing keys).
pub fn import_shared_cas_bundle(cas_dir: &Path, bundle_path: &Path) -> Result<CasImportReport, String> {
    let raw = fs::read_to_string(bundle_path)
        .map_err(|error| format!("failed to read CAS bundle {}: {error}", bundle_path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|error| format!("invalid CAS bundle JSON {}: {error}", bundle_path.display()))?;
    import_shared_cas_bundle_value(cas_dir, bundle_path, value)
}

/// Validate every BLAKE3 digest in a parsed `CasExportBundle` JSON value and atomically import
/// missing clean node entries and receipts into `cas_dir` (`0600` files inside `0700` dirs).
pub fn import_shared_cas_bundle_value(
    cas_dir: &Path,
    bundle_path: &Path,
    value: serde_json::Value,
) -> Result<CasImportReport, String> {
    let bundle: CasExportBundle = serde_json::from_value(value)
        .map_err(|error| format!("invalid CAS bundle JSON {}: {error}", bundle_path.display()))?;

    if bundle.schema != PRE_COMMIT_CAS_BUNDLE_SCHEMA {
        return Err(format!(
            "unsupported CAS bundle schema '{}' (expected '{PRE_COMMIT_CAS_BUNDLE_SCHEMA}')",
            bundle.schema
        ));
    }

    // Verify every item's key & BLAKE3 digest BEFORE writing anything to disk (fail-closed).
    for item in &bundle.nodes {
        verify_node_bundle_item(item)?;
    }
    for item in &bundle.receipts {
        verify_receipt_bundle_item(item)?;
    }

    let mut sorted_nodes = bundle.nodes.clone();
    sorted_nodes.sort_by(|a, b| a.key.cmp(&b.key));
    let mut sorted_receipts = bundle.receipts.clone();
    sorted_receipts.sort_by(|a, b| a.key.cmp(&b.key));
    let expected_bundle_hash = compute_bundle_blake3(&sorted_nodes, &sorted_receipts);
    if bundle.bundle_blake3 != expected_bundle_hash {
        return Err(format!(
            "CAS bundle BLAKE3 integrity mismatch (expected {expected_bundle_hash}, got {})",
            bundle.bundle_blake3
        ));
    }

    let mut imported_nodes = 0usize;
    let mut skipped_nodes = 0usize;
    for item in &bundle.nodes {
        let dest = cas_dir.join("nodes").join(format!("{}.json", item.key));
        if dest.is_file() {
            skipped_nodes += 1;
            continue;
        }
        write_json_atomic_0600(cas_dir, &dest, &item.payload)?;
        imported_nodes += 1;
    }

    let mut imported_receipts = 0usize;
    let mut skipped_receipts = 0usize;
    for item in &bundle.receipts {
        let dest = cas_dir.join("receipts").join(format!("{}.json", item.key));
        if dest.is_file() {
            skipped_receipts += 1;
            continue;
        }
        write_json_atomic_0600(cas_dir, &dest, &item.payload)?;
        imported_receipts += 1;
    }

    Ok(CasImportReport {
        schema: PRE_COMMIT_CAS_IMPORT_SCHEMA.to_owned(),
        cas_dir: cas_dir.display().to_string(),
        bundle_path: bundle_path.display().to_string(),
        bundle_blake3: bundle.bundle_blake3,
        imported_nodes,
        skipped_nodes,
        imported_receipts,
        skipped_receipts,
    })
}

/// CLI handler for `lattice pre-commit cas-export`.
pub fn run_cas_export(
    args: &PreCommitCasExportArgs,
    fallback_shared_cas: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let cas_dir = resolve_shared_cas_dir(
        args.shared_cas.as_deref().or(fallback_shared_cas),
        false,
        None,
    )
    .ok_or_else(|| "unable to resolve shared CAS directory (pass --shared-cas)".to_owned())?;
    let report = export_shared_cas_bundle(&cas_dir, &args.out)?;
    if args.json || parent_json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize cas-export JSON: {error}"))?;
        println!("{text}");
    } else {
        println!(
            "lattice pre-commit cas-export: exported {} node(s) and {} receipt(s) to {} (blake3={})",
            report.exported_nodes,
            report.exported_receipts,
            report.out_path,
            &report.bundle_blake3[..12]
        );
    }
    Ok(true)
}

/// CLI handler for `lattice pre-commit cas-import`.
pub fn run_cas_import(
    args: &PreCommitCasImportArgs,
    fallback_shared_cas: Option<&Path>,
    parent_json: bool,
) -> Result<bool, String> {
    let cas_dir = resolve_shared_cas_dir(
        args.shared_cas.as_deref().or(fallback_shared_cas),
        false,
        None,
    )
    .ok_or_else(|| "unable to resolve shared CAS directory (pass --shared-cas)".to_owned())?;
    let report = import_shared_cas_bundle(&cas_dir, &args.bundle)?;
    if args.json || parent_json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize cas-import JSON: {error}"))?;
        println!("{text}");
    } else {
        println!(
            "lattice pre-commit cas-import: imported {} node(s) ({} skipped), {} receipt(s) ({} skipped) into {}",
            report.imported_nodes,
            report.skipped_nodes,
            report.imported_receipts,
            report.skipped_receipts,
            report.cas_dir
        );
    }
    Ok(true)
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn ensure_dir_0700(dir: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to use symlinked shared CAS dir {}", dir.display()));
        }
        if !meta.is_dir() {
            return Err(format!("shared CAS path {} is not a directory", dir.display()));
        }
    }
    fs::create_dir_all(dir)
        .map_err(|error| format!("failed to create shared CAS dir {}: {error}", dir.display()))?;
    let meta = fs::symlink_metadata(dir)
        .map_err(|error| format!("failed to stat shared CAS dir {}: {error}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("refusing non-directory or symlinked shared CAS dir {}", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("failed to chmod 0700 {}: {error}", dir.display()))?;
    }
    Ok(())
}

fn write_json_atomic_0600<T: Serialize>(cas_root: &Path, path: &Path, value: &T) -> Result<(), String> {
    ensure_dir_0700(cas_root)?;
    if let Some(parent) = path.parent() {
        ensure_dir_0700(parent)?;
    }
    write_file_json_atomic_0600(path, value)
}

fn write_file_json_atomic_0600<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create dir {}: {error}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("failed to serialize shared CAS JSON for {}: {error}", path.display()))?;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("cas"),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = open_opts
        .open(&tmp_path)
        .map_err(|error| format!("failed to create {}: {error}", tmp_path.display()))?;
    if let Err(error) = file.write_all(&bytes) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {error}", tmp_path.display()));
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(error) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to chmod 0600 {}: {error}", tmp_path.display()));
        }
    }
    if let Err(error) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to rename {} to {}: {error}", tmp_path.display(), path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        apply_git_env(&mut cmd, &BTreeMap::new());
        let out = cmd
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "CAS Test")
            .env("GIT_AUTHOR_EMAIL", "cas@example.invalid")
            .env("GIT_COMMITTER_NAME", "CAS Test")
            .env("GIT_COMMITTER_EMAIL", "cas@example.invalid")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn shared_cas_separates_by_repo_identity_toolchain_and_revision_with_0700_0600_modes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas_root = temp.path().join("cas");
        let cas_repo_a = SharedPreCommitCas::with_toolchain_fingerprint(
            cas_root.clone(),
            "toolchain-v1".to_owned(),
        )
        .with_repo_identity("repo-a".to_owned());
        let cas_repo_b = SharedPreCommitCas::with_toolchain_fingerprint(
            cas_root.clone(),
            "toolchain-v1".to_owned(),
        )
        .with_repo_identity("repo-b".to_owned());
        let cas_tc_v2 = SharedPreCommitCas::with_toolchain_fingerprint(
            cas_root.clone(),
            "toolchain-v2".to_owned(),
        )
        .with_repo_identity("repo-a".to_owned());

        let hash = ContentHash([7u8; 32]);
        let mut outputs = HashMap::new();
        outputs.insert(PortId(11), Value::from_string("ok\n".to_owned()));
        outputs.insert(PortId(13), Value::from_exit_code(0));

        assert!(cas_repo_a.get_node_outputs("rev-1", &hash).is_none());
        let written = cas_repo_a
            .put_node_outputs("rev-1", &hash, &outputs)
            .expect("put_node_outputs");
        assert!(written.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&cas_root).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(
                fs::metadata(cas_root.join("nodes")).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(fs::metadata(&written).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let loaded = cas_repo_a
            .get_node_outputs("rev-1", &hash)
            .expect("must hit same repo + revision + toolchain");
        assert!(matches!(
            loaded.get(&PortId(11)).map(|v| &v.data),
            Some(crate::engine::value::ValueData::String(s)) if s == "ok\n"
        ));
        assert!(matches!(
            loaded.get(&PortId(13)).map(|v| &v.data),
            Some(crate::engine::value::ValueData::ExitCode(0))
        ));

        // Different repo identity, workflow revision, or toolchain fingerprint must miss.
        assert!(cas_repo_b.get_node_outputs("rev-1", &hash).is_none());
        assert!(cas_repo_a.get_node_outputs("rev-2", &hash).is_none());
        assert!(cas_tc_v2.get_node_outputs("rev-1", &hash).is_none());
    }

    #[test]
    fn repo_identity_matches_across_worktrees_and_differs_across_unrelated_repos() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_a = temp.path().join("repo-a");
        let wt_a = temp.path().join("wt-a");
        let repo_b = temp.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        git(&repo_a, &["init", "-q"]);
        fs::write(repo_a.join("README.md"), "a\n").unwrap();
        git(&repo_a, &["add", "README.md"]);
        git(&repo_a, &["commit", "-q", "-m", "init a"]);
        git(&repo_a, &["worktree", "add", "-q", "--detach", wt_a.to_str().unwrap(), "HEAD"]);

        git(&repo_b, &["init", "-q"]);
        fs::write(repo_b.join("README.md"), "b\n").unwrap();
        git(&repo_b, &["add", "README.md"]);
        git(&repo_b, &["commit", "-q", "-m", "init b"]);

        let empty = BTreeMap::new();
        let id_a = resolve_repo_identity(&repo_a, &empty);
        let id_wt_a = resolve_repo_identity(&wt_a, &empty);
        let id_b = resolve_repo_identity(&repo_b, &empty);
        assert_eq!(id_a, id_wt_a, "worktrees of same repo must share repo identity");
        assert_ne!(id_a, id_b, "unrelated repos must have distinct repo identities");
    }

    #[test]
    fn toolchain_fingerprint_for_env_distinguishes_caller_rustup_toolchain() {
        let mut env_a = BTreeMap::new();
        env_a.insert("RUSTUP_TOOLCHAIN".to_owned(), "stable-x86_64".to_owned());
        let mut env_b = BTreeMap::new();
        env_b.insert("RUSTUP_TOOLCHAIN".to_owned(), "nightly-x86_64".to_owned());

        let fp_a = toolchain_fingerprint_for_env(&env_a);
        let fp_b = toolchain_fingerprint_for_env(&env_b);
        assert_ne!(fp_a, fp_b);
        assert_eq!(fp_a, toolchain_fingerprint_for_env(&env_a));
    }

    #[test]
    fn shared_cas_keys_receipts_by_tree_workflow_and_revision_and_deletes_stale() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas = SharedPreCommitCas::new(temp.path().to_path_buf());
        assert!(cas.receipt_path("../escape").is_err());
        assert!(cas.receipt_path("not-hex!").is_err());

        let oid = "0123456789abcdef0123456789abcdef01234567";
        let default_receipt = PreCommitReceipt {
            schema: PRE_COMMIT_RECEIPT_SCHEMA.to_owned(),
            tree_oid: oid.to_owned(),
            workflow_path: "workflows/pre-commit.ncl".to_owned(),
            workflow_revision: "rev-default".to_owned(),
            succeeded: true,
            strict: true,
            run_sim: true,
            worktree_clean: true,
            passed_nodes: vec!["gate-a".to_owned()],
            skipped_nodes: Vec::new(),
            timestamp_epoch_secs: 1_760_000_000,
            signature_alg: None,
            signer_pubkey_hex: None,
            ed25519_signature_hex: None,
            bao_root_blake3: None,
            signed_at_epoch_secs: None,
            aspen_signed_path: None,
        };
        let other_receipt = PreCommitReceipt {
            workflow_path: "workflows/other.ncl".to_owned(),
            workflow_revision: "rev-other".to_owned(),
            ..default_receipt.clone()
        };

        let p_default = cas
            .put_keyed_receipt(oid, "workflows/pre-commit.ncl", "rev-default", &default_receipt)
            .expect("put default receipt");
        let p_other = cas
            .put_keyed_receipt(oid, "workflows/other.ncl", "rev-other", &other_receipt)
            .expect("put other receipt");
        assert_ne!(p_default, p_other, "different workflows must not overwrite each other");
        assert_eq!(
            cas.get_keyed_receipt_path_if_exists(oid, "workflows/pre-commit.ncl", "rev-default"),
            Some(p_default.clone())
        );
        assert_eq!(
            cas.get_keyed_receipt_path_if_exists(oid, "workflows/other.ncl", "rev-other"),
            Some(p_other.clone())
        );

        // Removing other workflow's receipt must NOT delete default workflow's receipt.
        cas.remove_receipt(oid, Some("workflows/other.ncl"), Some("rev-other"));
        assert!(!p_other.exists());
        assert!(p_default.exists());

        // Removing default workflow's receipt deletes it.
        cas.remove_receipt(oid, Some("workflows/pre-commit.ncl"), Some("rev-default"));
        assert!(!p_default.exists());
    }

    #[test]
    fn cas_export_and_import_round_trip_skips_existing_and_rejects_tampering() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas_src = temp.path().join("cas-src");
        let cas_dst = temp.path().join("cas-dst");
        let bundle_path = temp.path().join("bundle.json");

        let cas = SharedPreCommitCas::with_toolchain_fingerprint(
            cas_src.clone(),
            "tc-export-test".to_owned(),
        )
        .with_repo_identity("repo-export".to_owned());

        let hash = ContentHash([9u8; 32]);
        let mut outputs = HashMap::new();
        outputs.insert(PortId(11), Value::from_string("passed\n".to_owned()));
        outputs.insert(PortId(13), Value::from_exit_code(0));
        cas.put_node_outputs("rev-99", &hash, &outputs).expect("put node");

        let oid = "abcdef0123456789abcdef0123456789abcdef01";
        let receipt = PreCommitReceipt {
            schema: PRE_COMMIT_RECEIPT_SCHEMA.to_owned(),
            tree_oid: oid.to_owned(),
            workflow_path: "workflows/pre-commit.ncl".to_owned(),
            workflow_revision: "rev-99".to_owned(),
            succeeded: true,
            strict: true,
            run_sim: true,
            worktree_clean: true,
            passed_nodes: vec!["unit".to_owned()],
            skipped_nodes: Vec::new(),
            timestamp_epoch_secs: 1_760_000_000,
            signature_alg: None,
            signer_pubkey_hex: None,
            ed25519_signature_hex: None,
            bao_root_blake3: None,
            signed_at_epoch_secs: None,
            aspen_signed_path: None,
        };
        cas.put_keyed_receipt(oid, "workflows/pre-commit.ncl", "rev-99", &receipt)
            .expect("put receipt");

        let exported = export_shared_cas_bundle(&cas_src, &bundle_path).expect("export");
        assert_eq!(exported.exported_nodes, 1);
        assert_eq!(exported.exported_receipts, 1);

        let first_import = import_shared_cas_bundle(&cas_dst, &bundle_path).expect("import 1");
        assert_eq!(first_import.imported_nodes, 1);
        assert_eq!(first_import.skipped_nodes, 0);
        assert_eq!(first_import.imported_receipts, 1);
        assert_eq!(first_import.skipped_receipts, 0);

        // Second import skips existing keys.
        let second_import = import_shared_cas_bundle(&cas_dst, &bundle_path).expect("import 2");
        assert_eq!(second_import.imported_nodes, 0);
        assert_eq!(second_import.skipped_nodes, 1);
        assert_eq!(second_import.imported_receipts, 0);
        assert_eq!(second_import.skipped_receipts, 1);

        // Tampering with bundle payload must fail BLAKE3 verification.
        let tampered_path = temp.path().join("tampered.json");
        let raw = fs::read_to_string(&bundle_path).unwrap();
        fs::write(&tampered_path, raw.replace("passed\\n", "forged\\n")).unwrap();
        assert!(import_shared_cas_bundle(&temp.path().join("cas-tampered"), &tampered_path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mantle_mirror_and_sandbox_hash_parse_json_and_respect_opt_out() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        fs::create_dir_all(&fake_bin).unwrap();
        let fake_mantle = fake_bin.join("mantle");
        fs::write(
            &fake_mantle,
            "#!/bin/sh\n\
             if [ \"$1\" = \"store\" ] && [ \"$2\" = \"add-path\" ]; then\n\
               echo '{\"store_path\":\"/mantle/store/abc123-cas.json\",\"blake3\":\"deadbeef\"}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"store\" ] && [ \"$2\" = \"sandbox-hash\" ]; then\n\
               echo '{\"domain\":\"mantle.sandbox-profile.v1\",\"digest\":\"blake3:0123456789abcdef\"}'\n\
               exit 0\n\
             fi\n\
             exit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fake_mantle, fs::Permissions::from_mode(0o755)).unwrap();

        let sample = temp.path().join("entry.json");
        fs::write(&sample, "{}").unwrap();

        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), fake_bin.display().to_string());

        assert_eq!(
            mirror_to_mantle_store_with_env(&sample, &env).as_deref(),
            Some("/mantle/store/abc123-cas.json")
        );
        assert_eq!(
            mantle_sandbox_hash(&env).as_deref(),
            Some("blake3:0123456789abcdef")
        );

        env.insert("LATTICE_NO_MANTLE_CAS".to_owned(), "1".to_owned());
        assert_eq!(mirror_to_mantle_store_with_env(&sample, &env), None);
        assert_eq!(mantle_sandbox_hash(&env), None);
    }
}
