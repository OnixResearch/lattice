//! Shared cross-worktree content-addressed proof cache (`--shared-cas` / `LATTICE_PRECOMMIT_CAS`).
//!
//! Stores:
//! - Clean subtree/node outputs under `<cas>/nodes/<blake3_key>.json` keyed by
//!   `(workflow_revision, node_input_hash, toolchain_fingerprint)` (written atomically ONLY when
//!   `!node_is_dirty && !fix_mode && exit_code == 0`).
//! - Verified `HEAD^{tree}` receipts under `<cas>/receipts/<tree_oid>.json` (written atomically
//!   ONLY when `succeeded && strict && run_sim && worktree_clean`).

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;

use crate::engine::value::ContentHash;
use crate::engine::value::Value;
use crate::engine::workflow::PortId;

/// Environment variable overriding the shared cross-worktree proof CAS directory.
pub const PRE_COMMIT_CAS_ENV: &str = "LATTICE_PRECOMMIT_CAS";

/// Wire schema identifier for shared CAS node output entries.
pub const PRE_COMMIT_CAS_NODE_SCHEMA: &str = "lattice.pre-commit-cas-node.v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CasNodeEntry {
    schema: String,
    workflow_revision: String,
    input_hash: String,
    toolchain_fingerprint: String,
    outputs: HashMap<PortId, Value>,
    timestamp_epoch_secs: u64,
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        let t = v.trim();
        t == "1" || t.eq_ignore_ascii_case("true")
    })
}

/// Resolve the shared CAS directory according to `--no-shared-cas`, explicit `--shared-cas`,
/// `LATTICE_PRECOMMIT_CAS`, `$XDG_CACHE_HOME/lattice/precommit-cas`, or
/// `$HOME/.cache/lattice/precommit-cas`.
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

/// Process-cached deterministic toolchain fingerprint (`lattice` version + binary metadata +
/// `rustc --version` + OS/arch) folded into shared CAS node keys.
#[must_use]
pub fn toolchain_fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT.get_or_init(compute_toolchain_fingerprint).as_str()
}

fn compute_toolchain_fingerprint() -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.pre-commit.toolchain.v1\0");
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

    match Command::new("rustc").arg("--version").output() {
        Ok(out) if out.status.success() => {
            hasher.update(out.stdout.as_slice());
        }
        _ => {
            hasher.update(b"no-rustc");
        }
    }

    hasher.finalize().to_hex().to_string()
}

/// Cross-worktree content-addressed proof store for pre-commit node outputs and receipts.
#[derive(Debug, Clone)]
pub struct SharedPreCommitCas {
    root: PathBuf,
    toolchain_fp: String,
}

impl SharedPreCommitCas {
    /// Open a shared CAS handle rooted at `root`.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            toolchain_fp: toolchain_fingerprint().to_owned(),
        }
    }

    /// Construct a shared CAS handle with an explicit toolchain fingerprint (for tests).
    #[must_use]
    pub fn with_toolchain_fingerprint(root: PathBuf, toolchain_fp: String) -> Self {
        Self { root, toolchain_fp }
    }

    /// Root directory of the shared CAS.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Active toolchain fingerprint folded into node keys.
    #[must_use]
    pub fn toolchain_fingerprint(&self) -> &str {
        &self.toolchain_fp
    }

    /// Compute the deterministic BLAKE3 hex key for a cached node output.
    #[must_use]
    pub fn node_cache_key(&self, workflow_revision: &str, input_hash: &ContentHash) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"lattice.pre-commit.cas.node.v1\0");
        hasher.update(workflow_revision.as_bytes());
        hasher.update(b"\0");
        hasher.update(&input_hash.0);
        hasher.update(b"\0");
        hasher.update(self.toolchain_fp.as_bytes());
        hasher.finalize().to_hex().to_string()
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

    /// Atomically persist clean, successful node outputs into `<cas>/nodes/<blake3_key>.json`.
    pub fn put_node_outputs(
        &self,
        workflow_revision: &str,
        input_hash: &ContentHash,
        outputs: &HashMap<PortId, Value>,
    ) -> Result<PathBuf, String> {
        let path = self.node_entry_path(workflow_revision, input_hash);
        let entry = CasNodeEntry {
            schema: PRE_COMMIT_CAS_NODE_SCHEMA.to_owned(),
            workflow_revision: workflow_revision.to_owned(),
            input_hash: hex::encode(input_hash.0),
            toolchain_fingerprint: self.toolchain_fp.clone(),
            outputs: outputs.clone(),
            timestamp_epoch_secs: current_epoch_secs(),
        };
        write_json_atomic(&path, &entry)?;
        Ok(path)
    }

    /// Validate `tree_oid` and return `<cas>/receipts/<tree_oid>.json`.
    pub fn receipt_path(&self, tree_oid: &str) -> Result<PathBuf, String> {
        let trimmed = tree_oid.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
            || !trimmed.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Err(format!("invalid tree OID for shared CAS receipt: '{tree_oid}'"));
        }
        Ok(self.root.join("receipts").join(format!("{trimmed}.json")))
    }

    /// Return `<cas>/receipts/<tree_oid>.json` if present on disk.
    #[must_use]
    pub fn get_receipt_path_if_exists(&self, tree_oid: &str) -> Option<PathBuf> {
        let path = self.receipt_path(tree_oid).ok()?;
        path.is_file().then_some(path)
    }

    /// Atomically persist a verified passing receipt into `<cas>/receipts/<tree_oid>.json`.
    pub fn put_receipt<T: Serialize>(&self, tree_oid: &str, receipt: &T) -> Result<PathBuf, String> {
        let path = self.receipt_path(tree_oid)?;
        write_json_atomic(&path, receipt)?;
        Ok(path)
    }
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create shared CAS dir {}: {error}", parent.display()))?;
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
    fs::write(&tmp_path, &bytes)
        .map_err(|error| format!("failed to write {}: {error}", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .map_err(|error| format!("failed to rename {} to {}: {error}", tmp_path.display(), path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_cas_round_trips_nodes_and_separates_by_toolchain_and_revision() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas_a = SharedPreCommitCas::with_toolchain_fingerprint(
            temp.path().to_path_buf(),
            "toolchain-v1".to_owned(),
        );
        let cas_b = SharedPreCommitCas::with_toolchain_fingerprint(
            temp.path().to_path_buf(),
            "toolchain-v2".to_owned(),
        );

        let hash = ContentHash([7u8; 32]);
        let mut outputs = HashMap::new();
        outputs.insert(PortId(11), Value::from_string("ok\n".to_owned()));
        outputs.insert(PortId(13), Value::from_exit_code(0));

        assert!(cas_a.get_node_outputs("rev-1", &hash).is_none());
        let written = cas_a
            .put_node_outputs("rev-1", &hash, &outputs)
            .expect("put_node_outputs");
        assert!(written.is_file());

        let loaded = cas_a
            .get_node_outputs("rev-1", &hash)
            .expect("must hit same revision + toolchain");
        assert!(matches!(
            loaded.get(&PortId(11)).map(|v| &v.data),
            Some(crate::engine::value::ValueData::String(s)) if s == "ok\n"
        ));
        assert!(matches!(
            loaded.get(&PortId(13)).map(|v| &v.data),
            Some(crate::engine::value::ValueData::ExitCode(0))
        ));

        // Different workflow revision or toolchain fingerprint must miss.
        assert!(cas_a.get_node_outputs("rev-2", &hash).is_none());
        assert!(cas_b.get_node_outputs("rev-1", &hash).is_none());
    }

    #[test]
    fn shared_cas_validates_tree_oid_and_round_trips_receipt() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cas = SharedPreCommitCas::new(temp.path().to_path_buf());
        assert!(cas.receipt_path("../escape").is_err());
        assert!(cas.receipt_path("not-hex!").is_err());

        let oid = "0123456789abcdef0123456789abcdef01234567";
        assert!(cas.get_receipt_path_if_exists(oid).is_none());
        let path = cas
            .put_receipt(oid, &serde_json::json!({ "tree_oid": oid, "succeeded": true }))
            .expect("put_receipt");
        assert_eq!(cas.get_receipt_path_if_exists(oid), Some(path));
    }
}
