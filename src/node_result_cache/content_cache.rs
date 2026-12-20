//! Opt-in content-addressed node output cache.
//!
//! Pure core functions derive deterministic BLAKE3 cache keys over
//! `(node_script, declared_input_hashes, tool_digests, env)` and verify sealed
//! cache entries fail-closed. The disk adapter (`DiskContentCache`) stores and
//! replays exit status, stdout/stderr, and declared artifacts atomically and
//! emits a `NodeCacheReceipt` recording `cache_hit: true | false`.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use base64::Engine as _;
use serde::Deserialize;
use serde::Serialize;

use super::iroh_cas_memo::compute_b3_digest;
use super::iroh_cas_memo::is_valid_b3_digest;
use crate::engine::value::Value;
use crate::engine::workflow::Node;
use crate::engine::workflow::PortId;

pub const CONTENT_CACHE_ENTRY_SCHEMA: &str = "lattice.content-node-cache-entry.v1";
pub const NODE_CACHE_RECEIPT_SCHEMA: &str = "lattice.node-cache-receipt.v1";

const KEY_DOMAIN: &[u8] = b"lattice.content-node-cache.key.v1";
const ENTRY_SEAL_DOMAIN: &[u8] = b"lattice.content-node-cache.entry-seal.v1";
const TREE_HASH_DOMAIN: &[u8] = b"lattice.content-node-cache.tree.v1";

const MAX_DECLARED_INPUTS: usize = 4_096;
const MAX_TOOL_DIGESTS: usize = 256;
const MAX_ARTIFACTS: usize = 256;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Validated `b3:<64 lowercase hex>` content-addressed node cache key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ContentCacheKey(String);

impl ContentCacheKey {
    pub fn parse(value: String) -> Result<Self, ContentCacheError> {
        if !is_valid_b3_digest(&value) {
            return Err(ContentCacheError::InvalidDigest {
                field: "cache_key",
                value,
            });
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn hex_digest(&self) -> &str {
        self.0.strip_prefix("b3:").unwrap_or(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentCacheError {
    EmptyField(&'static str),
    InvalidDigest {
        field: &'static str,
        value: String,
    },
    BoundExceeded {
        field: &'static str,
        count: usize,
        maximum: usize,
    },
    UnsafeArtifactPath(String),
    UnsupportedSchema(String),
    CacheKeyMismatch {
        expected: String,
        observed: String,
    },
    TamperedEntry {
        field: &'static str,
        expected: String,
        observed: String,
    },
    InvalidBase64 {
        path: String,
        message: String,
    },
    MissingShellOutputPort(&'static str),
    Io {
        path: String,
        message: String,
    },
    Serialization(String),
    ExecutionFailed(String),
}

impl std::fmt::Display for ContentCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyField(field) => write!(f, "required content cache field `{field}` must not be empty"),
            Self::InvalidDigest { field, value } => {
                write!(f, "invalid BLAKE3 digest for `{field}` (expected b3:<64 lowercase hex>): {value}")
            }
            Self::BoundExceeded {
                field,
                count,
                maximum,
            } => write!(f, "content cache `{field}` count {count} exceeds maximum {maximum}"),
            Self::UnsafeArtifactPath(path) => {
                write!(f, "artifact path `{path}` must be a clean relative path without parent traversal")
            }
            Self::UnsupportedSchema(schema) => write!(f, "unsupported content cache entry schema: {schema}"),
            Self::CacheKeyMismatch { expected, observed } => {
                write!(f, "content cache key mismatch: expected {expected}, observed {observed}")
            }
            Self::TamperedEntry {
                field,
                expected,
                observed,
            } => write!(f, "tampered content cache entry `{field}`: expected {expected}, observed {observed}"),
            Self::InvalidBase64 { path, message } => {
                write!(f, "invalid base64 payload for cached artifact `{path}`: {message}")
            }
            Self::MissingShellOutputPort(label) => {
                write!(f, "shell node is missing expected output port `{label}`")
            }
            Self::Io { path, message } => write!(f, "content cache I/O error at `{path}`: {message}"),
            Self::Serialization(message) => write!(f, "content cache serialization error: {message}"),
            Self::ExecutionFailed(message) => write!(f, "node execution failed: {message}"),
        }
    }
}

impl std::error::Error for ContentCacheError {}

/// Inputs hashed into a deterministic content-addressed node cache key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentCacheKeyInput<'a> {
    pub node_script: &'a str,
    pub declared_input_hashes: &'a BTreeMap<String, String>,
    pub tool_digests: &'a BTreeMap<String, String>,
    pub env: &'a BTreeMap<String, String>,
}

/// Computes `BLAKE3(node_script, declared_input_hashes, tool_digests, env)`.
///
/// Fails closed if `node_script` is empty, if any input/tool key is empty, or
/// if any declared input hash or tool digest is not a valid `b3:<64 hex>` digest.
pub fn compute_content_cache_key(input: &ContentCacheKeyInput<'_>) -> Result<ContentCacheKey, ContentCacheError> {
    if input.node_script.is_empty() {
        return Err(ContentCacheError::EmptyField("node_script"));
    }
    if input.declared_input_hashes.len() > MAX_DECLARED_INPUTS {
        return Err(ContentCacheError::BoundExceeded {
            field: "declared_input_hashes",
            count: input.declared_input_hashes.len(),
            maximum: MAX_DECLARED_INPUTS,
        });
    }
    if input.tool_digests.len() > MAX_TOOL_DIGESTS {
        return Err(ContentCacheError::BoundExceeded {
            field: "tool_digests",
            count: input.tool_digests.len(),
            maximum: MAX_TOOL_DIGESTS,
        });
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(KEY_DOMAIN);
    update_framed_str(&mut hasher, "node_script", input.node_script);

    update_framed_count(&mut hasher, "declared_input_hashes", input.declared_input_hashes.len());
    for (name, digest) in input.declared_input_hashes {
        if name.trim().is_empty() {
            return Err(ContentCacheError::EmptyField("declared_input_hashes.key"));
        }
        if !is_valid_b3_digest(digest) {
            return Err(ContentCacheError::InvalidDigest {
                field: "declared_input_hashes",
                value: digest.clone(),
            });
        }
        update_framed_str(&mut hasher, "input_key", name);
        update_framed_str(&mut hasher, "input_digest", digest);
    }

    update_framed_count(&mut hasher, "tool_digests", input.tool_digests.len());
    for (tool, digest) in input.tool_digests {
        if tool.trim().is_empty() {
            return Err(ContentCacheError::EmptyField("tool_digests.key"));
        }
        if !is_valid_b3_digest(digest) {
            return Err(ContentCacheError::InvalidDigest {
                field: "tool_digests",
                value: digest.clone(),
            });
        }
        update_framed_str(&mut hasher, "tool_name", tool);
        update_framed_str(&mut hasher, "tool_digest", digest);
    }

    update_framed_count(&mut hasher, "env", input.env.len());
    for (key, value) in input.env {
        update_framed_str(&mut hasher, "env_key", key);
        update_framed_str(&mut hasher, "env_value", value);
    }

    Ok(ContentCacheKey(format!("b3:{}", hasher.finalize().to_hex())))
}

/// One cached output artifact captured and verified by BLAKE3 digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachedArtifact {
    pub path: String,
    pub content_digest: String,
    pub bytes_base64: String,
}

impl CachedArtifact {
    pub fn from_bytes(path: String, bytes: &[u8]) -> Result<Self, ContentCacheError> {
        validate_relative_artifact_path(&path)?;
        Ok(Self {
            path,
            content_digest: compute_b3_digest(bytes),
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    pub fn decode_verified_bytes(&self) -> Result<Vec<u8>, ContentCacheError> {
        validate_relative_artifact_path(&self.path)?;
        if !is_valid_b3_digest(&self.content_digest) {
            return Err(ContentCacheError::InvalidDigest {
                field: "artifact.content_digest",
                value: self.content_digest.clone(),
            });
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&self.bytes_base64)
            .map_err(|error| ContentCacheError::InvalidBase64 {
                path: self.path.clone(),
                message: error.to_string(),
            })?;
        let observed = compute_b3_digest(&bytes);
        if observed != self.content_digest {
            return Err(ContentCacheError::TamperedEntry {
                field: "artifact.content_digest",
                expected: self.content_digest.clone(),
                observed,
            });
        }
        Ok(bytes)
    }
}

/// Sealed content-addressed node output entry stored atomically on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CachedNodeOutput {
    pub schema: String,
    pub cache_key: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub artifacts: Vec<CachedArtifact>,
    pub entry_digest: String,
}

impl CachedNodeOutput {
    pub fn seal(
        cache_key: &ContentCacheKey,
        exit_code: i32,
        stdout: String,
        stderr: String,
        mut artifacts: Vec<CachedArtifact>,
    ) -> Result<Self, ContentCacheError> {
        if artifacts.len() > MAX_ARTIFACTS {
            return Err(ContentCacheError::BoundExceeded {
                field: "artifacts",
                count: artifacts.len(),
                maximum: MAX_ARTIFACTS,
            });
        }
        artifacts.sort_by(|left, right| left.path.cmp(&right.path));
        for artifact in &artifacts {
            let _ = artifact.decode_verified_bytes()?;
        }
        let mut entry = Self {
            schema: CONTENT_CACHE_ENTRY_SCHEMA.to_string(),
            cache_key: cache_key.as_str().to_string(),
            exit_code,
            stdout,
            stderr,
            artifacts,
            entry_digest: String::new(),
        };
        entry.entry_digest = entry.compute_seal_digest();
        Ok(entry)
    }

    /// Fail-closed verification of schema, key binding, seal digest, and artifact payloads.
    pub fn verify(&self, expected_key: &ContentCacheKey) -> Result<(), ContentCacheError> {
        if self.schema != CONTENT_CACHE_ENTRY_SCHEMA {
            return Err(ContentCacheError::UnsupportedSchema(self.schema.clone()));
        }
        if self.cache_key != expected_key.as_str() {
            return Err(ContentCacheError::CacheKeyMismatch {
                expected: expected_key.as_str().to_string(),
                observed: self.cache_key.clone(),
            });
        }
        if !is_valid_b3_digest(&self.entry_digest) {
            return Err(ContentCacheError::InvalidDigest {
                field: "entry_digest",
                value: self.entry_digest.clone(),
            });
        }
        let observed_seal = self.compute_seal_digest();
        if observed_seal != self.entry_digest {
            return Err(ContentCacheError::TamperedEntry {
                field: "entry_digest",
                expected: self.entry_digest.clone(),
                observed: observed_seal,
            });
        }
        if self.artifacts.len() > MAX_ARTIFACTS {
            return Err(ContentCacheError::BoundExceeded {
                field: "artifacts",
                count: self.artifacts.len(),
                maximum: MAX_ARTIFACTS,
            });
        }
        for artifact in &self.artifacts {
            let _ = artifact.decode_verified_bytes()?;
        }
        Ok(())
    }

    #[must_use]
    pub fn receipt(&self, node_id: u64, cache_hit: bool) -> NodeCacheReceipt {
        let artifact_digests = self
            .artifacts
            .iter()
            .map(|artifact| (artifact.path.clone(), artifact.content_digest.clone()))
            .collect();
        NodeCacheReceipt {
            schema: NODE_CACHE_RECEIPT_SCHEMA.to_string(),
            node_id,
            cache_key: self.cache_key.clone(),
            cache_hit,
            exit_code: self.exit_code,
            stdout_digest: compute_b3_digest(self.stdout.as_bytes()),
            stderr_digest: compute_b3_digest(self.stderr.as_bytes()),
            artifact_digests,
        }
    }

    fn compute_seal_digest(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(ENTRY_SEAL_DOMAIN);
        update_framed_str(&mut hasher, "schema", &self.schema);
        update_framed_str(&mut hasher, "cache_key", &self.cache_key);
        hasher.update(&self.exit_code.to_le_bytes());
        update_framed_str(&mut hasher, "stdout", &self.stdout);
        update_framed_str(&mut hasher, "stderr", &self.stderr);
        update_framed_count(&mut hasher, "artifacts", self.artifacts.len());
        for artifact in &self.artifacts {
            update_framed_str(&mut hasher, "artifact_path", &artifact.path);
            update_framed_str(&mut hasher, "artifact_digest", &artifact.content_digest);
            update_framed_str(&mut hasher, "artifact_base64", &artifact.bytes_base64);
        }
        format!("b3:{}", hasher.finalize().to_hex())
    }
}

/// Auditable run receipt telemetry recording whether a node replayed from cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeCacheReceipt {
    pub schema: String,
    pub node_id: u64,
    pub cache_key: String,
    pub cache_hit: bool,
    pub exit_code: i32,
    pub stdout_digest: String,
    pub stderr_digest: String,
    pub artifact_digests: BTreeMap<String, String>,
}

/// Raw execution output returned by a node executor on a cache miss.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeExecutionOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Request describing one opt-in content-addressed node execution or replay.
#[derive(Debug, Clone)]
pub struct ContentCacheExecutionRequest<'a> {
    pub node_id: u64,
    pub enabled: bool,
    pub cache_nonzero_exit: bool,
    pub key_input: ContentCacheKeyInput<'a>,
    pub artifact_root: Option<&'a Path>,
    pub declared_output_artifacts: &'a [String],
}

/// Converts a verified `CachedNodeOutput` into typed Lattice executor port outputs
/// (`stdout`, `stderr`, `exit`) suitable for `Executor` replay (`cached: true`).
pub fn shell_outputs_from_cached(
    node: &Node,
    output: &CachedNodeOutput,
) -> Result<HashMap<PortId, Value>, ContentCacheError> {
    let stdout_port = node
        .output_ports
        .iter()
        .find(|port| port.label == "stdout")
        .ok_or(ContentCacheError::MissingShellOutputPort("stdout"))?
        .id;
    let stderr_port = node
        .output_ports
        .iter()
        .find(|port| port.label == "stderr")
        .ok_or(ContentCacheError::MissingShellOutputPort("stderr"))?
        .id;
    let exit_port = node
        .output_ports
        .iter()
        .find(|port| port.label == "exit")
        .ok_or(ContentCacheError::MissingShellOutputPort("exit"))?
        .id;

    let mut outputs = HashMap::with_capacity(3);
    outputs.insert(stdout_port, Value::from_string(output.stdout.clone()));
    outputs.insert(stderr_port, Value::from_string(output.stderr.clone()));
    outputs.insert(exit_port, Value::from_exit_code(output.exit_code));
    Ok(outputs)
}

/// Imperative disk-backed content-addressed node cache with atomic writes.
#[derive(Debug, Clone)]
pub struct DiskContentCache {
    root: PathBuf,
}

impl DiskContentCache {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Computes a `b3:<64 hex>` digest over a single file (e.g. a tool binary or input file).
    pub fn hash_file_blake3(path: &Path) -> Result<String, ContentCacheError> {
        let bytes = std::fs::read(path).map_err(|error| ContentCacheError::Io {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
        Ok(compute_b3_digest(&bytes))
    }

    /// Computes a deterministic `b3:<64 hex>` digest over a directory tree
    /// (sorted relative paths + file bytes, skipping `.git` and `target`).
    pub fn hash_tree_blake3(root: &Path) -> Result<String, ContentCacheError> {
        let mut files = Vec::new();
        collect_tree_files(root, root, &mut files)?;
        files.sort();
        let mut hasher = blake3::Hasher::new();
        hasher.update(TREE_HASH_DOMAIN);
        update_framed_count(&mut hasher, "file_count", files.len());
        for relative in files {
            let full_path = root.join(&relative);
            let bytes = std::fs::read(&full_path).map_err(|error| ContentCacheError::Io {
                path: full_path.display().to_string(),
                message: error.to_string(),
            })?;
            let rel_str = relative.to_string_lossy();
            update_framed_str(&mut hasher, "file_path", &rel_str);
            let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            hasher.update(&len.to_le_bytes());
            hasher.update(&bytes);
        }
        Ok(format!("b3:{}", hasher.finalize().to_hex()))
    }

    /// Looks up and verifies an entry fail-closed. Returns `Ok(None)` on cache miss.
    pub fn lookup(&self, key: &ContentCacheKey) -> Result<Option<CachedNodeOutput>, ContentCacheError> {
        let path = self.entry_path(key);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(ContentCacheError::Io {
                    path: path.display().to_string(),
                    message: error.to_string(),
                });
            }
        };
        let entry: CachedNodeOutput =
            serde_json::from_slice(&bytes).map_err(|error| ContentCacheError::Serialization(error.to_string()))?;
        entry.verify(key)?;
        Ok(Some(entry))
    }

    /// Persists a verified entry atomically via temp file + rename.
    pub fn store_atomic(&self, entry: &CachedNodeOutput) -> Result<(), ContentCacheError> {
        let key = ContentCacheKey::parse(entry.cache_key.clone())?;
        entry.verify(&key)?;
        std::fs::create_dir_all(&self.root).map_err(|error| ContentCacheError::Io {
            path: self.root.display().to_string(),
            message: error.to_string(),
        })?;
        let payload =
            serde_json::to_vec_pretty(entry).map_err(|error| ContentCacheError::Serialization(error.to_string()))?;
        let target = self.entry_path(&key);
        write_atomic(&target, &payload)
    }

    /// Replays all verified artifacts in `entry` atomically under `artifact_root`.
    pub fn replay_artifacts(
        &self,
        entry: &CachedNodeOutput,
        artifact_root: &Path,
    ) -> Result<(), ContentCacheError> {
        let key = ContentCacheKey::parse(entry.cache_key.clone())?;
        entry.verify(&key)?;
        for artifact in &entry.artifacts {
            let bytes = artifact.decode_verified_bytes()?;
            let destination = artifact_root.join(&artifact.path);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|error| ContentCacheError::Io {
                    path: parent.display().to_string(),
                    message: error.to_string(),
                })?;
            }
            write_atomic(&destination, &bytes)?;
        }
        Ok(())
    }

    /// Executes `execute` on cache miss or replays cached output + artifacts on cache hit.
    ///
    /// Always returns an auditable `NodeCacheReceipt` recording `cache_hit: true`
    /// on replay and `cache_hit: false` on fresh execution.
    pub fn execute_or_replay<F>(
        &self,
        request: &ContentCacheExecutionRequest<'_>,
        execute: F,
    ) -> Result<(CachedNodeOutput, NodeCacheReceipt), ContentCacheError>
    where
        F: FnOnce() -> Result<NodeExecutionOutput, String>,
    {
        let key = compute_content_cache_key(&request.key_input)?;
        if request.enabled
            && let Some(cached) = self.lookup(&key)?
        {
            if let Some(artifact_root) = request.artifact_root {
                self.replay_artifacts(&cached, artifact_root)?;
            }
            let receipt = cached.receipt(request.node_id, true);
            return Ok((cached, receipt));
        }

        let execution = execute().map_err(ContentCacheError::ExecutionFailed)?;
        let artifacts = capture_declared_artifacts(request.artifact_root, request.declared_output_artifacts)?;
        let entry = CachedNodeOutput::seal(&key, execution.exit_code, execution.stdout, execution.stderr, artifacts)?;

        if request.enabled && (entry.exit_code == 0 || request.cache_nonzero_exit) {
            self.store_atomic(&entry)?;
        }
        let receipt = entry.receipt(request.node_id, false);
        Ok((entry, receipt))
    }

    fn entry_path(&self, key: &ContentCacheKey) -> PathBuf {
        self.root.join(format!("{}.json", key.hex_digest()))
    }
}

fn capture_declared_artifacts(
    artifact_root: Option<&Path>,
    declared: &[String],
) -> Result<Vec<CachedArtifact>, ContentCacheError> {
    if declared.is_empty() {
        return Ok(Vec::new());
    }
    let Some(root) = artifact_root else {
        return Err(ContentCacheError::EmptyField("artifact_root"));
    };
    let mut artifacts = Vec::with_capacity(declared.len());
    for relative in declared {
        validate_relative_artifact_path(relative)?;
        let full_path = root.join(relative);
        let bytes = std::fs::read(&full_path).map_err(|error| ContentCacheError::Io {
            path: full_path.display().to_string(),
            message: error.to_string(),
        })?;
        artifacts.push(CachedArtifact::from_bytes(relative.clone(), &bytes)?);
    }
    Ok(artifacts)
}

fn validate_relative_artifact_path(raw: &str) -> Result<(), ContentCacheError> {
    if raw.trim().is_empty() {
        return Err(ContentCacheError::UnsafeArtifactPath(raw.to_string()));
    }
    let path = Path::new(raw);
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ContentCacheError::UnsafeArtifactPath(raw.to_string()));
            }
        }
    }
    if !has_normal {
        return Err(ContentCacheError::UnsafeArtifactPath(raw.to_string()));
    }
    Ok(())
}

fn collect_tree_files(root: &Path, current: &Path, out: &mut Vec<PathBuf>) -> Result<(), ContentCacheError> {
    let entries = std::fs::read_dir(current).map_err(|error| ContentCacheError::Io {
        path: current.display().to_string(),
        message: error.to_string(),
    })?;
    let mut child_paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| ContentCacheError::Io {
            path: current.display().to_string(),
            message: error.to_string(),
        })?;
        child_paths.push(entry.path());
    }
    child_paths.sort();

    for path in child_paths {
        let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("");
        if name == ".git" || name == "target" {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| ContentCacheError::Io {
            path: path.display().to_string(),
            message: error.to_string(),
        })?;
        if metadata.is_dir() {
            collect_tree_files(root, &path, out)?;
        } else if metadata.is_file() {
            let relative = path.strip_prefix(root).map_err(|error| ContentCacheError::Io {
                path: path.display().to_string(),
                message: error.to_string(),
            })?;
            out.push(relative.to_path_buf());
        }
    }
    Ok(())
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), ContentCacheError> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("cache-entry");
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp_path, bytes).map_err(|error| ContentCacheError::Io {
        path: tmp_path.display().to_string(),
        message: error.to_string(),
    })?;
    std::fs::rename(&tmp_path, target).map_err(|error| {
        let _ = std::fs::remove_file(&tmp_path);
        ContentCacheError::Io {
            path: target.display().to_string(),
            message: error.to_string(),
        }
    })
}

fn update_framed_str(hasher: &mut blake3::Hasher, label: &str, value: &str) {
    let label_len = u64::try_from(label.len()).unwrap_or(u64::MAX);
    let value_len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&label_len.to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update(&value_len.to_le_bytes());
    hasher.update(value.as_bytes());
}

fn update_framed_count(hasher: &mut blake3::Hasher, label: &str, count: usize) {
    let label_len = u64::try_from(label.len()).unwrap_or(u64::MAX);
    let count_u64 = u64::try_from(count).unwrap_or(u64::MAX);
    hasher.update(&label_len.to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update(&count_u64.to_le_bytes());
}
