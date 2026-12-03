//! Cassette Record & Replay (#54).
//!
//! Records deterministic node execution outputs into a cryptographically sealed
//! `cassette.json` manifest (BLAKE3 over canonical fields, SHA-256 over
//! redacted stdout/stderr) and replays them with zero live side effects.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use thiserror::Error;

/// Canonical schema version for serialized cassette manifests.
pub const CASSETTE_SCHEMA_VERSION: &str = "lattice.cassette.v1";

/// Canonical filename written inside a cassette directory.
pub const CASSETTE_FILENAME: &str = "cassette.json";

/// Hard upper bound on a serialized `cassette.json` file loaded for replay (16 MiB).
pub const MAX_CASSETTE_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Hard upper bound on entries in a single cassette manifest.
pub const MAX_CASSETTE_ENTRIES: usize = 4096;

/// Hard upper bound on captured stdout bytes per node when explicit stdout capture is enabled.
pub const MAX_CAPTURED_STDOUT_BYTES: usize = 65_536;

const MANIFEST_DOMAIN_SEPARATOR: &[u8] = b"lattice.cassette.manifest.v1\0";
const REDACTED_MARKER: &str = "[REDACTED]";
const REDACTED_PRIVATE_KEY_MARKER: &str = "[REDACTED_PRIVATE_KEY]";

/// Errors returned during cassette recording, loading, verification, or replay.
#[derive(Debug, Error)]
pub enum CassetteError {
    #[error("cassette manifest BLAKE3 integrity mismatch: expected {expected}, actual {actual}")]
    IntegrityMismatch { expected: String, actual: String },

    #[error("cassette pinned digest mismatch: trusted receipt {expected}, manifest {actual}")]
    PinnedDigestMismatch { expected: String, actual: String },

    #[error("unsupported cassette schema_version `{actual}` (expected `{expected}`)")]
    UnsupportedSchemaVersion { expected: String, actual: String },

    #[error("cassette workflow name mismatch: expected `{expected}`, actual `{actual}`")]
    WorkflowNameMismatch { expected: String, actual: String },

    #[error("cassette workflow revision mismatch: expected {expected}, actual {actual}")]
    RevisionMismatch { expected: String, actual: String },

    #[error("cassette effective workflow inputs mismatch: expected {expected}, actual {actual}")]
    WorkflowInputsMismatch { expected: String, actual: String },

    #[error("cassette input hash mismatch for node {node_id}: expected {expected}, actual {actual}")]
    InputMismatch {
        node_id: u64,
        expected: String,
        actual: String,
    },

    #[error("cassette entry for node {node_id} has invalid or mismatched {field}")]
    InvalidEntryDigest { node_id: u64, field: &'static str },

    #[error("cassette missing recorded entry for node {node_id}")]
    MissingNode { node_id: u64 },

    #[error("cassette node {node_id} is configured for live suffix execution and cannot be replayed")]
    NodeMarkedLive { node_id: u64 },

    #[error("cassette already contains an entry for node {node_id}")]
    DuplicateNode { node_id: u64 },

    #[error("cassette file exceeds maximum allowed size of {max_bytes} bytes")]
    FileTooLarge { max_bytes: u64 },

    #[error("cassette entry count ({actual}) exceeds maximum ({max})")]
    TooManyEntries { actual: usize, max: usize },

    #[error("cassette path is not a safe regular file or directory: {0}")]
    UnsafePath(String),

    #[error("cassette destination already exists (refusing to overwrite): {0}")]
    DestinationExists(String),

    #[error("cassette I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("cassette JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Explicit per-node routing decision separating recorded replay, explicit live suffix, and fail-closed refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayDecision {
    Replay,
    Live,
    RefuseMissingNode { node_id: u64 },
}

/// Recorded execution output for a single workflow node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CassetteEntry {
    pub node_id: u64,
    pub node_label: String,
    pub input_hash: String,
    #[serde(default = "default_node_status")]
    pub node_status: String,
    pub stdout_sha256: String,
    pub stderr_sha256: String,
    pub exit_code: i32,
    pub recorded_stdout: String,
    #[serde(default)]
    pub ports: BTreeMap<String, String>,
    pub artifact_digests: BTreeMap<String, String>,
}

fn default_node_status() -> String {
    "completed".to_owned()
}

/// Cryptographically sealed manifest of recorded workflow node executions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CassetteManifest {
    pub schema_version: String,
    pub workflow_name: String,
    pub workflow_revision: String,
    #[serde(default)]
    pub workflow_inputs_blake3: String,
    #[serde(default = "default_node_status")]
    pub run_status: String,
    pub run_id: u64,
    pub entries: Vec<CassetteEntry>,
    pub manifest_blake3: String,
}

impl CassetteManifest {
    /// Computes the canonical BLAKE3 digest over all manifest fields except `manifest_blake3`.
    #[must_use]
    pub fn compute_blake3(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(MANIFEST_DOMAIN_SEPARATOR);
        hash_str(&mut hasher, &self.schema_version);
        hash_str(&mut hasher, &self.workflow_name);
        hash_str(&mut hasher, &self.workflow_revision);
        hash_str(&mut hasher, &self.workflow_inputs_blake3);
        hash_str(&mut hasher, &self.run_status);
        hasher.update(&self.run_id.to_le_bytes());
        hasher.update(&(self.entries.len() as u64).to_le_bytes());

        for entry in &self.entries {
            hasher.update(&entry.node_id.to_le_bytes());
            hash_str(&mut hasher, &entry.node_label);
            hash_str(&mut hasher, &entry.input_hash);
            hash_str(&mut hasher, &entry.node_status);
            hash_str(&mut hasher, &entry.stdout_sha256);
            hash_str(&mut hasher, &entry.stderr_sha256);
            hasher.update(&entry.exit_code.to_le_bytes());
            hash_str(&mut hasher, &entry.recorded_stdout);
            hasher.update(&(entry.ports.len() as u64).to_le_bytes());
            for (port_name, port_val) in &entry.ports {
                hash_str(&mut hasher, port_name);
                hash_str(&mut hasher, port_val);
            }
            hasher.update(&(entry.artifact_digests.len() as u64).to_le_bytes());
            for (artifact_name, digest) in &entry.artifact_digests {
                hash_str(&mut hasher, artifact_name);
                hash_str(&mut hasher, digest);
            }
        }

        hasher.finalize().to_hex().to_string()
    }

    /// Verifies that `manifest_blake3` matches the canonical BLAKE3 digest of this manifest.
    pub fn verify_integrity(&self) -> Result<(), CassetteError> {
        let actual = self.compute_blake3();
        if actual != self.manifest_blake3 {
            return Err(CassetteError::IntegrityMismatch {
                expected: self.manifest_blake3.clone(),
                actual,
            });
        }
        Ok(())
    }
}

fn hash_str(hasher: &mut blake3::Hasher, value: &str) {
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

/// Collects node execution entries during a live run, redacts secrets, seals
/// the manifest with BLAKE3, and writes `cassette.json` privately with no-replace publication.
#[derive(Debug, Clone)]
pub struct CassetteRecorder {
    workflow_name: String,
    workflow_revision: String,
    workflow_inputs_blake3: String,
    run_status: String,
    run_id: u64,
    capture_stdout: bool,
    entries: Vec<CassetteEntry>,
    seen_nodes: BTreeSet<u64>,
}

impl CassetteRecorder {
    /// Creates a new recorder for a live workflow run.
    ///
    /// Defaults to digest-only recording (`capture_stdout = false`); call
    /// [`Self::with_capture_stdout`] to opt in to bounded redacted stdout capture.
    #[must_use]
    pub fn new(
        workflow_name: impl Into<String>,
        workflow_revision: impl Into<String>,
        run_id: u64,
    ) -> Self {
        Self {
            workflow_name: workflow_name.into(),
            workflow_revision: workflow_revision.into(),
            workflow_inputs_blake3: String::new(),
            run_status: "completed".to_owned(),
            run_id,
            capture_stdout: false,
            entries: Vec::new(),
            seen_nodes: BTreeSet::new(),
        }
    }

    /// Opts in (or out) of storing bounded, redacted stdout text alongside SHA-256 digests.
    #[must_use]
    pub fn with_capture_stdout(mut self, capture_stdout: bool) -> Self {
        self.capture_stdout = capture_stdout;
        self
    }

    /// Binds the canonical BLAKE3 digest of effective workflow inputs (`--input` + `--env`).
    #[must_use]
    pub fn with_workflow_inputs_blake3(mut self, digest: impl Into<String>) -> Self {
        self.workflow_inputs_blake3 = digest.into();
        self
    }

    /// Binds the terminal run status (`completed`, `failed`, `suspended`, `cancelled`).
    #[must_use]
    pub fn with_run_status(mut self, status: impl Into<String>) -> Self {
        self.run_status = status.into();
        self
    }

    /// Records a node execution from raw stdout/stderr, redacting obvious secrets
    /// before hashing and storing.
    #[allow(clippy::too_many_arguments)]
    pub fn record_node(
        &mut self,
        node_id: u64,
        node_label: impl Into<String>,
        input_hash: impl Into<String>,
        stdout: &str,
        stderr: &str,
        exit_code: i32,
        artifact_digests: BTreeMap<String, String>,
    ) -> Result<&CassetteEntry, CassetteError> {
        let node_status = if exit_code == 0 { "completed" } else { "failed" };
        self.record_node_detailed(
            node_id,
            node_label,
            input_hash,
            node_status,
            stdout,
            stderr,
            exit_code,
            BTreeMap::new(),
            artifact_digests,
        )
    }

    /// Records a node execution with explicit terminal `node_status` and typed `ports`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_node_detailed(
        &mut self,
        node_id: u64,
        node_label: impl Into<String>,
        input_hash: impl Into<String>,
        node_status: impl Into<String>,
        stdout: &str,
        stderr: &str,
        exit_code: i32,
        ports: BTreeMap<String, String>,
        artifact_digests: BTreeMap<String, String>,
    ) -> Result<&CassetteEntry, CassetteError> {
        if !self.seen_nodes.insert(node_id) {
            return Err(CassetteError::DuplicateNode { node_id });
        }

        let redacted_stdout = redact_secrets(stdout);
        let redacted_stderr = redact_secrets(stderr);
        let stored_stdout = if self.capture_stdout {
            truncate_utf8(&redacted_stdout, MAX_CAPTURED_STDOUT_BYTES)
        } else {
            String::new()
        };
        let stdout_digest_source = if self.capture_stdout {
            stored_stdout.as_bytes()
        } else {
            redacted_stdout.as_bytes()
        };
        let redacted_ports = ports
            .into_iter()
            .map(|(k, v)| {
                let redacted = redact_secrets(&v);
                if self.capture_stdout {
                    (k, truncate_utf8(&redacted, MAX_CAPTURED_STDOUT_BYTES))
                } else {
                    (k, format!("sha256:{}", sha256_hex(redacted.as_bytes())))
                }
            })
            .collect();

        let entry = CassetteEntry {
            node_id,
            node_label: node_label.into(),
            input_hash: input_hash.into(),
            node_status: node_status.into(),
            stdout_sha256: sha256_hex(stdout_digest_source),
            stderr_sha256: sha256_hex(redacted_stderr.as_bytes()),
            exit_code,
            recorded_stdout: stored_stdout,
            ports: redacted_ports,
            artifact_digests,
        };
        self.entries.push(entry);
        Ok(self.entries.last().expect("entry just pushed"))
    }

    /// Records a pre-built `CassetteEntry`, applying secret redaction, respecting
    /// `capture_stdout` (digest-only by default), and always recomputing `stdout_sha256`.
    pub fn record_entry(
        &mut self,
        mut entry: CassetteEntry,
    ) -> Result<&CassetteEntry, CassetteError> {
        if !self.seen_nodes.insert(entry.node_id) {
            return Err(CassetteError::DuplicateNode {
                node_id: entry.node_id,
            });
        }
        let redacted_stdout = redact_secrets(&entry.recorded_stdout);
        if !redacted_stdout.is_empty() {
            let stored = if self.capture_stdout {
                truncate_utf8(&redacted_stdout, MAX_CAPTURED_STDOUT_BYTES)
            } else {
                String::new()
            };
            let digest_source = if self.capture_stdout {
                stored.as_bytes()
            } else {
                redacted_stdout.as_bytes()
            };
            entry.stdout_sha256 = sha256_hex(digest_source);
            entry.recorded_stdout = stored;
        } else {
            if !is_valid_sha256_hex(&entry.stdout_sha256) {
                entry.stdout_sha256 = sha256_hex(b"");
            }
            entry.recorded_stdout.clear();
        }
        if !is_valid_sha256_hex(&entry.stderr_sha256) {
            entry.stderr_sha256 = sha256_hex(b"");
        }
        entry.ports = entry
            .ports
            .into_iter()
            .map(|(k, v)| {
                let redacted = redact_secrets(&v);
                if self.capture_stdout {
                    (k, truncate_utf8(&redacted, MAX_CAPTURED_STDOUT_BYTES))
                } else {
                    (k, format!("sha256:{}", sha256_hex(redacted.as_bytes())))
                }
            })
            .collect();
        self.entries.push(entry);
        Ok(self.entries.last().expect("entry just pushed"))
    }

    /// Returns the currently recorded entries.
    #[must_use]
    pub fn entries(&self) -> &[CassetteEntry] {
        &self.entries
    }

    /// Finalizes and cryptographically seals the `CassetteManifest`.
    #[must_use]
    pub fn finish(self) -> CassetteManifest {
        let mut manifest = CassetteManifest {
            schema_version: CASSETTE_SCHEMA_VERSION.to_owned(),
            workflow_name: self.workflow_name,
            workflow_revision: self.workflow_revision,
            workflow_inputs_blake3: self.workflow_inputs_blake3,
            run_status: self.run_status,
            run_id: self.run_id,
            entries: self.entries,
            manifest_blake3: String::new(),
        };
        manifest.manifest_blake3 = manifest.compute_blake3();
        manifest
    }

    /// Finalizes the manifest and writes `cassette.json` into a private destination
    /// using exclusive no-follow `0600` creation, no-replace publication, cleanup on
    /// failure, and parent directory `fsync`.
    pub fn write_to_dir(self, dir: &Path) -> Result<(PathBuf, CassetteManifest), CassetteError> {
        ensure_private_directory(dir)?;
        let final_path = dir.join(CASSETTE_FILENAME);
        if fs::symlink_metadata(&final_path).is_ok() {
            return Err(CassetteError::DestinationExists(
                final_path.display().to_string(),
            ));
        }

        let manifest = self.finish();
        let encoded = serde_json::to_vec_pretty(&manifest)?;

        let nonce = random_hex_nonce();
        let temp_name = format!(
            ".{CASSETTE_FILENAME}.tmp.{}.{nonce}",
            std::process::id(),
        );
        let temp_path = dir.join(temp_name);

        let write_result = (|| -> Result<(), CassetteError> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = options.open(&temp_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&encoded)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(err);
        }

        // Atomic no-replace publication via hard_link + unlink of temp path.
        if let Err(err) = fs::hard_link(&temp_path, &final_path) {
            let _ = fs::remove_file(&temp_path);
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(CassetteError::DestinationExists(
                    final_path.display().to_string(),
                ));
            }
            return Err(CassetteError::Io(err));
        }
        let _ = fs::remove_file(&temp_path);

        #[cfg(unix)]
        {
            let dir_file = fs::File::open(dir)?;
            dir_file.sync_all()?;
        }

        Ok((final_path, manifest))
    }
}

/// Loads, cryptographically verifies, and replays recorded node outputs with
/// zero live side effects. Supports full replay as well as partial suffix replay.
#[derive(Debug, Clone)]
pub struct CassetteReplayAdapter {
    manifest: CassetteManifest,
    entries_by_node: BTreeMap<u64, CassetteEntry>,
    live_suffix_nodes: BTreeSet<u64>,
    replay_allowlist: Option<BTreeSet<u64>>,
}

impl CassetteReplayAdapter {
    /// Loads `cassette.json` from `dir` and verifies schema, BLAKE3 integrity,
    /// payload digests, and `workflow_revision`.
    pub fn load_from_dir(
        dir: &Path,
        expected_workflow_revision: &str,
    ) -> Result<Self, CassetteError> {
        Self::load_from_file(&dir.join(CASSETTE_FILENAME), expected_workflow_revision)
    }

    /// Loads `cassette.json` from `dir` with full binding verification against
    /// workflow name, revision, effective inputs hash, and optional pinned manifest digest.
    pub fn load_from_dir_verified(
        dir: &Path,
        expected_workflow_name: &str,
        expected_workflow_revision: &str,
        expected_workflow_inputs_blake3: Option<&str>,
        pinned_manifest_blake3: Option<&str>,
    ) -> Result<Self, CassetteError> {
        let adapter = Self::load_from_file(&dir.join(CASSETTE_FILENAME), expected_workflow_revision)?;
        adapter.verify_binding(
            expected_workflow_name,
            expected_workflow_inputs_blake3,
            pinned_manifest_blake3,
        )?;
        Ok(adapter)
    }

    /// Loads a cassette manifest from `path` using no-follow, nonblocking, regular-file,
    /// and bounded-size verification.
    pub fn load_from_file(
        path: &Path,
        expected_workflow_revision: &str,
    ) -> Result<Self, CassetteError> {
        let bytes = read_bounded_regular_file(path, MAX_CASSETTE_FILE_BYTES)?;
        let manifest: CassetteManifest = serde_json::from_slice(&bytes)?;
        Self::from_manifest(manifest, expected_workflow_revision)
    }

    /// Constructs a replay adapter from an in-memory manifest, verifying schema,
    /// BLAKE3 integrity, exact `workflow_revision`, digest formats, and captured payload hashes.
    pub fn from_manifest(
        manifest: CassetteManifest,
        expected_workflow_revision: &str,
    ) -> Result<Self, CassetteError> {
        if manifest.schema_version != CASSETTE_SCHEMA_VERSION {
            return Err(CassetteError::UnsupportedSchemaVersion {
                expected: CASSETTE_SCHEMA_VERSION.to_owned(),
                actual: manifest.schema_version,
            });
        }
        if manifest.entries.len() > MAX_CASSETTE_ENTRIES {
            return Err(CassetteError::TooManyEntries {
                actual: manifest.entries.len(),
                max: MAX_CASSETTE_ENTRIES,
            });
        }
        manifest.verify_integrity()?;
        if manifest.workflow_revision != expected_workflow_revision {
            return Err(CassetteError::RevisionMismatch {
                expected: expected_workflow_revision.to_owned(),
                actual: manifest.workflow_revision,
            });
        }

        let mut entries_by_node = BTreeMap::new();
        for entry in &manifest.entries {
            if entry.input_hash.trim().is_empty() {
                return Err(CassetteError::InvalidEntryDigest {
                    node_id: entry.node_id,
                    field: "input_hash",
                });
            }
            if !is_valid_sha256_hex(&entry.stdout_sha256) {
                return Err(CassetteError::InvalidEntryDigest {
                    node_id: entry.node_id,
                    field: "stdout_sha256",
                });
            }
            if !is_valid_sha256_hex(&entry.stderr_sha256) {
                return Err(CassetteError::InvalidEntryDigest {
                    node_id: entry.node_id,
                    field: "stderr_sha256",
                });
            }
            if !entry.recorded_stdout.is_empty()
                && sha256_hex(entry.recorded_stdout.as_bytes()) != entry.stdout_sha256
            {
                return Err(CassetteError::InvalidEntryDigest {
                    node_id: entry.node_id,
                    field: "stdout_sha256",
                });
            }
            if entries_by_node.insert(entry.node_id, entry.clone()).is_some() {
                return Err(CassetteError::DuplicateNode {
                    node_id: entry.node_id,
                });
            }
        }

        Ok(Self {
            manifest,
            entries_by_node,
            live_suffix_nodes: BTreeSet::new(),
            replay_allowlist: None,
        })
    }

    /// Verifies workflow name, effective workflow inputs digest, and optional trusted
    /// pinned manifest digest.
    pub fn verify_binding(
        &self,
        expected_workflow_name: &str,
        expected_workflow_inputs_blake3: Option<&str>,
        pinned_manifest_blake3: Option<&str>,
    ) -> Result<(), CassetteError> {
        if self.manifest.workflow_name != expected_workflow_name {
            return Err(CassetteError::WorkflowNameMismatch {
                expected: expected_workflow_name.to_owned(),
                actual: self.manifest.workflow_name.clone(),
            });
        }
        if let Some(expected_inputs) = expected_workflow_inputs_blake3
            && self.manifest.workflow_inputs_blake3 != expected_inputs
        {
            return Err(CassetteError::WorkflowInputsMismatch {
                expected: expected_inputs.to_owned(),
                actual: self.manifest.workflow_inputs_blake3.clone(),
            });
        }
        if let Some(pinned) = pinned_manifest_blake3
            && self.manifest.manifest_blake3 != pinned
        {
            return Err(CassetteError::PinnedDigestMismatch {
                expected: pinned.to_owned(),
                actual: self.manifest.manifest_blake3.clone(),
            });
        }
        Ok(())
    }

    /// Marks specific nodes to execute live rather than replay (partial suffix replay).
    #[must_use]
    pub fn with_live_suffix_nodes(mut self, live_nodes: impl IntoIterator<Item = u64>) -> Self {
        self.live_suffix_nodes.extend(live_nodes);
        self
    }

    /// Restricts replay strictly to the given prefix node IDs; all other nodes
    /// are routed to [`ReplayDecision::Live`] so the suffix runs live.
    #[must_use]
    pub fn with_replay_prefix_nodes(mut self, prefix_nodes: impl IntoIterator<Item = u64>) -> Self {
        self.replay_allowlist = Some(prefix_nodes.into_iter().collect());
        self
    }

    /// Returns a distinct [`ReplayDecision`] for `node_id`: never conflates a missing
    /// recording with an explicitly live suffix node.
    #[must_use]
    pub fn decide_node(&self, node_id: u64) -> ReplayDecision {
        if self.live_suffix_nodes.contains(&node_id) {
            return ReplayDecision::Live;
        }
        if let Some(allowlist) = &self.replay_allowlist
            && !allowlist.contains(&node_id)
        {
            return ReplayDecision::Live;
        }
        if self.entries_by_node.contains_key(&node_id) {
            ReplayDecision::Replay
        } else {
            ReplayDecision::RefuseMissingNode { node_id }
        }
    }

    /// Returns `true` if `node_id` resolves to [`ReplayDecision::Replay`].
    #[must_use]
    pub fn should_replay(&self, node_id: u64) -> bool {
        matches!(self.decide_node(node_id), ReplayDecision::Replay)
    }

    /// Replays a recorded node output after verifying suffix policy and exact `input_hash` match.
    ///
    /// Performs zero live side effects and fails closed on live-marked nodes,
    /// missing nodes, or input hash mismatches.
    pub fn replay_node(
        &self,
        node_id: u64,
        input_hash: &str,
    ) -> Result<&CassetteEntry, CassetteError> {
        match self.decide_node(node_id) {
            ReplayDecision::Live => return Err(CassetteError::NodeMarkedLive { node_id }),
            ReplayDecision::RefuseMissingNode { node_id } => {
                return Err(CassetteError::MissingNode { node_id });
            }
            ReplayDecision::Replay => {}
        }

        let entry = self
            .entries_by_node
            .get(&node_id)
            .ok_or(CassetteError::MissingNode { node_id })?;

        if entry.input_hash != input_hash {
            return Err(CassetteError::InputMismatch {
                node_id,
                expected: entry.input_hash.clone(),
                actual: input_hash.to_owned(),
            });
        }

        Ok(entry)
    }

    /// Returns the verified cassette manifest.
    #[must_use]
    pub fn manifest(&self) -> &CassetteManifest {
        &self.manifest
    }
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

fn ensure_private_directory(dir: &Path) -> Result<(), CassetteError> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(CassetteError::UnsafePath(dir.display().to_string()));
        }
    } else {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, CassetteError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(CassetteError::UnsafePath(path.display().to_string()));
    }
    if meta.len() > max_bytes {
        return Err(CassetteError::FileTooLarge { max_bytes });
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).min(65_536));
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        return Err(CassetteError::FileTooLarge { max_bytes });
    }
    Ok(buf)
}

fn random_hex_nonce() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut urandom) = fs::File::open("/dev/urandom")
        && urandom.read_exact(&mut bytes).is_ok()
    {
        return hex::encode(bytes);
    }
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = blake3::Hasher::new();
    hasher.update(&now_nanos.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    hasher.finalize().to_hex()[..32].to_owned()
}

/// Redacts obvious secret patterns (bearer tokens, API keys, private key blocks,
/// and secret-like key/value assignments) from text.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let without_pem = redact_pem_blocks(input);
    let mut out_lines = Vec::new();
    for line in without_pem.split('\n') {
        out_lines.push(redact_line(line));
    }
    out_lines.join("\n")
}

fn redact_pem_blocks(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        let after_begin = &rest[start..];
        if let Some(header_end) = after_begin.find("PRIVATE KEY-----") {
            let search_from = start + header_end + "PRIVATE KEY-----".len();
            result.push_str(&rest[..start]);
            result.push_str(REDACTED_PRIVATE_KEY_MARKER);
            if let Some(end_rel) = rest[search_from..].find("-----END ") {
                let after_end = &rest[search_from + end_rel..];
                if let Some(tail_end) = after_end.find("-----") {
                    let tail_after_first = &after_end[tail_end + 5..];
                    if let Some(close_dashes) = tail_after_first.find("-----") {
                        rest = &tail_after_first[close_dashes + 5..];
                        continue;
                    }
                }
            }
            return result;
        }
        result.push_str(&rest[..start + 11]);
        rest = &rest[start + 11..];
    }
    result.push_str(rest);
    result
}

fn redact_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let slice = &line[i..];

        // 1. "Bearer <token>" (case-insensitive)
        if let Some(prefix_len) = starts_with_ignore_ascii_case(slice, "bearer ") {
            out.push_str(&slice[..prefix_len]);
            let after = &slice[prefix_len..];
            let token_len = scan_token_len(after);
            if token_len > 0 {
                out.push_str(REDACTED_MARKER);
                i += prefix_len + token_len;
                continue;
            }
        }

        // 2. Known high-entropy token prefixes (only at word/delimiter boundary)
        let at_boundary = i == 0 || !is_ident_char(bytes[i - 1]);
        if at_boundary && let Some(tok_len) = match_known_secret_prefix(slice) {
            out.push_str(REDACTED_MARKER);
            i += tok_len;
            continue;
        }

        // 3. Key=Value or Key: Value assignments for secret-bearing keys
        if at_boundary && let Some((prefix_end, total_end)) = match_secret_kv(slice) {
            out.push_str(&slice[..prefix_end]);
            out.push_str(REDACTED_MARKER);
            i += total_end;
            continue;
        }

        let ch = slice.chars().next().expect("i < bytes.len()");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    if haystack.len() < needle.len() {
        return None;
    }
    if haystack.is_char_boundary(needle.len())
        && haystack[..needle.len()].eq_ignore_ascii_case(needle)
    {
        Some(needle.len())
    } else {
        None
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn scan_token_len(s: &str) -> usize {
    s.bytes()
        .take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b',' | b';' | b')' | b'}' | b']'))
        .count()
}

fn match_known_secret_prefix(slice: &str) -> Option<usize> {
    const PREFIXES: &[&str] = &[
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
        "AKIA",
    ];
    for prefix in PREFIXES {
        if slice.starts_with(prefix) {
            let tok_len = scan_token_len(slice);
            if tok_len >= prefix.len() + 8 {
                return Some(tok_len);
            }
        }
    }
    None
}

fn match_secret_kv(slice: &str) -> Option<(usize, usize)> {
    const SECRET_KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "auth_token",
        "secret_key",
        "client_secret",
        "private_key",
        "password",
        "passwd",
        "token",
        "secret",
        "authorization",
    ];

    // Scan identifier key (optionally surrounded by matching JSON/YAML quotes)
    let bytes = slice.as_bytes();
    let (key_start, key_quote) = if !bytes.is_empty() && matches!(bytes[0], b'"' | b'\'') {
        (1, Some(bytes[0]))
    } else {
        (0, None)
    };
    let key_slice = &slice[key_start..];
    let key_len = key_slice
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        .count();
    if key_len == 0 {
        return None;
    }
    let key_lower = key_slice[..key_len].to_ascii_lowercase();
    let is_secret_key = SECRET_KEYS.iter().any(|k| key_lower == *k || key_lower.ends_with(&format!("_{k}")));
    if !is_secret_key {
        return None;
    }

    let mut pos = key_start + key_len;
    if let Some(q) = key_quote {
        if pos >= bytes.len() || bytes[pos] != q {
            return None;
        }
        pos += 1;
    }
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    if pos >= bytes.len() || !matches!(bytes[pos], b'=' | b':') {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }

    // Handle quoted or unquoted value
    let quote = if matches!(bytes[pos], b'"' | b'\'') {
        let q = bytes[pos];
        pos += 1;
        Some(q)
    } else {
        None
    };

    let value_start = pos;
    if let Some(q) = quote {
        while pos < bytes.len() && bytes[pos] != q {
            pos += 1;
        }
        if pos > value_start {
            // Preserve quotes around [REDACTED]
            return Some((value_start, pos));
        }
        None
    } else {
        let val_slice = &slice[value_start..];
        let mut val_len = scan_token_len(val_slice);
        // Handle multi-token Authorization values such as `Bearer <token>` or `Basic <credentials>`.
        if let Some(scheme_len) = starts_with_ignore_ascii_case(val_slice, "bearer ")
            .or_else(|| starts_with_ignore_ascii_case(val_slice, "basic "))
            .or_else(|| starts_with_ignore_ascii_case(val_slice, "token "))
        {
            let rest_len = scan_token_len(&val_slice[scheme_len..]);
            if rest_len > 0 {
                return Some((value_start + scheme_len, value_start + scheme_len + rest_len));
            }
            val_len = scheme_len;
        }
        if val_len > 0 && &slice[value_start..value_start + val_len] != REDACTED_MARKER {
            Some((value_start, value_start + val_len))
        } else {
            None
        }
    }
}

/// Computes lowercase hex-encoded SHA-256 (FIPS 180-4) without external dependencies or `unsafe`.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
        0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
        0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
        0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
        0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
        0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
        0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
        0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        let (words, _) = chunk.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut digest = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    hex::encode(digest)
}
