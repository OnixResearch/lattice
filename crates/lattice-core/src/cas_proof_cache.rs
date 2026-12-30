//! Shared BLAKE3 Content-Addressed Proof Cache (`CasActionProofCache`).
//!
//! Pure hexagonal core for reading/writing `<cas_dir>/lattice-proof-<input_b3>.json`
//! (compatible with `/var/lib/kiln2/cas`) through an injected [`CasProofStore`] port,
//! binding `(sorted_inputs_b3, tool_binary_b3, exit_code, stdout_b3)` into a fail-closed
//! `proof_digest`. Any 1-byte tamper in the persisted proof file is rejected fail-closed
//! as [`CasProofLookup::Tampered`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Deserialize;
use serde::Serialize;

/// Canonical schema identifier for shared CAS action proof records.
pub const CAS_ACTION_PROOF_SCHEMA: &str = "lattice.cas-action-proof.v1";
/// Domain separator for computing the canonical `<input_b3>` key.
const INPUT_KEY_DOMAIN: &str = "lattice.cas-action-proof.input-key.v1";
/// Domain separator for computing the fail-closed `proof_digest`.
const PROOF_DIGEST_DOMAIN: &str = "lattice.cas-action-proof.digest.v1";
/// File name prefix for proof entries inside `<cas_dir>`.
const PROOF_FILE_PREFIX: &str = "lattice-proof-";
/// File name suffix for proof entries inside `<cas_dir>`.
const PROOF_FILE_SUFFIX: &str = ".json";
/// Expected hex digest length for 32-byte BLAKE3 hashes.
const BLAKE3_HEX_LEN: usize = 64;

/// Hexagonal storage port for persisting and loading `<cas_dir>/lattice-proof-<input_b3>.json`.
pub trait CasProofStore {
    /// Read raw proof bytes from `path`, returning `Ok(None)` if the entry does not exist.
    fn read_proof(&self, path: &Path) -> Result<Option<Vec<u8>>, String>;

    /// Persist raw proof bytes atomically to `path`.
    fn write_proof(&self, path: &Path, bytes: &[u8]) -> Result<(), String>;
}

/// Pure in-memory [`CasProofStore`] suitable for deterministic tests and pure evaluation.
#[derive(Debug, Default)]
pub struct InMemoryCasProofStore {
    entries: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
}

impl InMemoryCasProofStore {
    /// Create an empty in-memory proof store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Read raw stored bytes for a path (useful for tamper-injection tests).
    pub fn raw_bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        let guard = self.entries.lock().map_err(|_| "in-memory proof store lock poisoned".to_owned())?;
        Ok(guard.get(path).cloned())
    }

    /// Overwrite raw bytes at `path` directly (useful for tamper-injection tests).
    pub fn overwrite_raw(&self, path: &Path, bytes: Vec<u8>) -> Result<(), String> {
        let mut guard = self.entries.lock().map_err(|_| "in-memory proof store lock poisoned".to_owned())?;
        guard.insert(path.to_path_buf(), bytes);
        Ok(())
    }
}

impl CasProofStore for InMemoryCasProofStore {
    fn read_proof(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        self.raw_bytes(path)
    }

    fn write_proof(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        self.overwrite_raw(path, bytes.to_vec())
    }
}

/// Input identity tuple for a content-addressed action proof lookup or write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasActionProofInput {
    pub inputs_b3: Vec<String>,
    pub tool_binary_b3: String,
}

impl CasActionProofInput {
    /// Validate and canonicalize inputs into `(sorted_inputs_b3, input_b3)`.
    pub fn canonicalize(&self) -> Result<(Vec<String>, String), CasProofError> {
        if !is_lower_blake3_hex(&self.tool_binary_b3) {
            return Err(CasProofError::InvalidDigest {
                field: "tool_binary_b3",
            });
        }
        let mut sorted_inputs = Vec::with_capacity(self.inputs_b3.len());
        for digest in &self.inputs_b3 {
            if !is_lower_blake3_hex(digest) {
                return Err(CasProofError::InvalidDigest { field: "inputs_b3" });
            }
            sorted_inputs.push(digest.clone());
        }
        sorted_inputs.sort();
        let input_b3 = compute_input_b3(&sorted_inputs, &self.tool_binary_b3);
        Ok((sorted_inputs, input_b3))
    }

    /// Compute the canonical 64-hex `<input_b3>` key for this action input.
    pub fn compute_input_b3(&self) -> Result<String, CasProofError> {
        let (_, input_b3) = self.canonicalize()?;
        Ok(input_b3)
    }
}

/// Persisted JSON proof record stored at `<cas_dir>/lattice-proof-<input_b3>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasActionProofRecord {
    pub schema: String,
    pub input_b3: String,
    pub sorted_inputs_b3: Vec<String>,
    pub tool_binary_b3: String,
    pub exit_code: i32,
    pub stdout_b3: String,
    pub proof_digest: String,
}

/// Result of looking up an action proof in [`CasActionProofCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CasProofLookup {
    Hit(CasActionProofRecord),
    Miss,
    Tampered { reason: String },
}

/// Operational or input-validation error for [`CasActionProofCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CasProofError {
    InvalidDigest { field: &'static str },
    InvalidCasDir { reason: String },
    Storage { context: &'static str, message: String },
    Serialization { message: String },
}

impl fmt::Display for CasProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDigest { field } => {
                write!(f, "field `{field}` must be a 64-character lowercase hex BLAKE3 digest")
            }
            Self::InvalidCasDir { reason } => write!(f, "invalid CAS directory: {reason}"),
            Self::Storage { context, message } => {
                write!(f, "CAS proof storage error ({context}): {message}")
            }
            Self::Serialization { message } => {
                write!(f, "CAS proof serialization error: {message}")
            }
        }
    }
}

impl std::error::Error for CasProofError {}

/// Shared BLAKE3 content-addressed action proof cache rooted at `<cas_dir>`.
#[derive(Debug)]
pub struct CasActionProofCache<S: CasProofStore> {
    cas_dir: PathBuf,
    store: S,
}

impl CasActionProofCache<InMemoryCasProofStore> {
    /// Construct an in-memory proof cache rooted at `cas_dir` (e.g. `/var/lib/kiln2/cas`).
    #[must_use]
    pub fn in_memory(cas_dir: impl Into<PathBuf>) -> Self {
        Self::new(cas_dir, InMemoryCasProofStore::new())
    }
}

impl<S: CasProofStore> CasActionProofCache<S> {
    /// Construct a proof cache targeting `cas_dir` (e.g. `/var/lib/kiln2/cas`) with `store`.
    #[must_use]
    pub fn new(cas_dir: impl Into<PathBuf>, store: S) -> Self {
        Self {
            cas_dir: cas_dir.into(),
            store,
        }
    }

    /// Return the configured CAS directory path.
    #[must_use]
    pub fn cas_dir(&self) -> &Path {
        &self.cas_dir
    }

    /// Borrow the underlying storage adapter.
    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Compute the deterministic file path `<cas_dir>/lattice-proof-<input_b3>.json`.
    pub fn proof_path(&self, input_b3: &str) -> Result<PathBuf, CasProofError> {
        if self.cas_dir.as_os_str().is_empty() {
            return Err(CasProofError::InvalidCasDir {
                reason: "CAS directory path is empty".to_owned(),
            });
        }
        if !is_lower_blake3_hex(input_b3) {
            return Err(CasProofError::InvalidDigest { field: "input_b3" });
        }
        Ok(self.cas_dir.join(format!("{PROOF_FILE_PREFIX}{input_b3}{PROOF_FILE_SUFFIX}")))
    }

    /// Persist a verified action proof record derived from raw `stdout_bytes`.
    pub fn put(
        &self,
        input: &CasActionProofInput,
        exit_code: i32,
        stdout_bytes: &[u8],
    ) -> Result<CasActionProofRecord, CasProofError> {
        let stdout_b3 = hash_bytes_hex(stdout_bytes);
        self.put_with_stdout_digest(input, exit_code, &stdout_b3)
    }

    /// Persist a verified action proof record with a precomputed 64-hex `stdout_b3`.
    pub fn put_with_stdout_digest(
        &self,
        input: &CasActionProofInput,
        exit_code: i32,
        stdout_b3: &str,
    ) -> Result<CasActionProofRecord, CasProofError> {
        if !is_lower_blake3_hex(stdout_b3) {
            return Err(CasProofError::InvalidDigest { field: "stdout_b3" });
        }
        let (sorted_inputs_b3, input_b3) = input.canonicalize()?;
        let final_path = self.proof_path(&input_b3)?;

        let proof_digest = compute_proof_digest(
            CAS_ACTION_PROOF_SCHEMA,
            &input_b3,
            &sorted_inputs_b3,
            &input.tool_binary_b3,
            exit_code,
            stdout_b3,
        );

        let record = CasActionProofRecord {
            schema: CAS_ACTION_PROOF_SCHEMA.to_owned(),
            input_b3,
            sorted_inputs_b3,
            tool_binary_b3: input.tool_binary_b3.clone(),
            exit_code,
            stdout_b3: stdout_b3.to_owned(),
            proof_digest,
        };

        let serialized = serde_json::to_vec_pretty(&record).map_err(|error| CasProofError::Serialization {
            message: error.to_string(),
        })?;

        self.store.write_proof(&final_path, &serialized).map_err(|message| CasProofError::Storage {
            context: "write_proof",
            message,
        })?;

        Ok(record)
    }

    /// Look up an action proof in `<cas_dir>` and fail closed on any tamper or mismatch.
    pub fn lookup(&self, input: &CasActionProofInput) -> Result<CasProofLookup, CasProofError> {
        let (expected_sorted_inputs, expected_input_b3) = input.canonicalize()?;
        let path = self.proof_path(&expected_input_b3)?;

        let Some(bytes) = self.store.read_proof(&path).map_err(|message| CasProofError::Storage {
            context: "read_proof",
            message,
        })?
        else {
            return Ok(CasProofLookup::Miss);
        };

        Ok(decode_and_verify_proof(&bytes, &expected_input_b3, &expected_sorted_inputs, &input.tool_binary_b3))
    }
}

/// Pure decoder and fail-closed verifier for persisted `<cas_dir>/lattice-proof-<input_b3>.json`
/// bytes.
#[must_use]
pub fn decode_and_verify_proof(
    bytes: &[u8],
    expected_input_b3: &str,
    expected_sorted_inputs: &[String],
    expected_tool_binary_b3: &str,
) -> CasProofLookup {
    let record: CasActionProofRecord = match serde_json::from_slice(bytes) {
        Ok(record) => record,
        Err(error) => {
            return CasProofLookup::Tampered {
                reason: format!("corrupt proof JSON: {error}"),
            };
        }
    };

    if let Err(reason) = verify_proof_record(&record) {
        return CasProofLookup::Tampered { reason };
    }
    if record.input_b3 != expected_input_b3 {
        return CasProofLookup::Tampered {
            reason: "persisted input_b3 does not match requested input key".to_owned(),
        };
    }
    if record.sorted_inputs_b3 != expected_sorted_inputs {
        return CasProofLookup::Tampered {
            reason: "persisted sorted_inputs_b3 does not match requested inputs".to_owned(),
        };
    }
    if record.tool_binary_b3 != expected_tool_binary_b3 {
        return CasProofLookup::Tampered {
            reason: "persisted tool_binary_b3 does not match requested tool binary".to_owned(),
        };
    }

    CasProofLookup::Hit(record)
}

/// Hash raw bytes into a 64-character lowercase hex BLAKE3 digest.
#[must_use]
pub fn hash_bytes_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Verify internal structural and cryptographic integrity of a [`CasActionProofRecord`].
pub fn verify_proof_record(record: &CasActionProofRecord) -> Result<(), String> {
    if record.schema != CAS_ACTION_PROOF_SCHEMA {
        return Err(format!("unexpected schema `{}`", record.schema));
    }
    if !is_lower_blake3_hex(&record.input_b3) {
        return Err("invalid input_b3 digest format".to_owned());
    }
    if !is_lower_blake3_hex(&record.tool_binary_b3) {
        return Err("invalid tool_binary_b3 digest format".to_owned());
    }
    if !is_lower_blake3_hex(&record.stdout_b3) {
        return Err("invalid stdout_b3 digest format".to_owned());
    }
    if !is_lower_blake3_hex(&record.proof_digest) {
        return Err("invalid proof_digest format".to_owned());
    }
    let mut previous: Option<&str> = None;
    for digest in &record.sorted_inputs_b3 {
        if !is_lower_blake3_hex(digest) {
            return Err("invalid digest entry in sorted_inputs_b3".to_owned());
        }
        if let Some(prev) = previous
            && prev > digest.as_str()
        {
            return Err("sorted_inputs_b3 is not sorted in ascending order".to_owned());
        }
        previous = Some(digest.as_str());
    }

    let recomputed_input_b3 = compute_input_b3(&record.sorted_inputs_b3, &record.tool_binary_b3);
    if record.input_b3 != recomputed_input_b3 {
        return Err("input_b3 does not match recomputed (sorted_inputs_b3, tool_binary_b3)".to_owned());
    }

    let recomputed_proof = compute_proof_digest(
        &record.schema,
        &record.input_b3,
        &record.sorted_inputs_b3,
        &record.tool_binary_b3,
        record.exit_code,
        &record.stdout_b3,
    );
    let expected_hash =
        blake3::Hash::from_hex(&recomputed_proof).map_err(|_| "failed to parse recomputed proof digest".to_owned())?;
    let observed_hash =
        blake3::Hash::from_hex(&record.proof_digest).map_err(|_| "failed to parse observed proof digest".to_owned())?;
    if expected_hash != observed_hash {
        return Err("proof_digest mismatch (tampered proof record)".to_owned());
    }

    Ok(())
}

fn compute_input_b3(sorted_inputs_b3: &[String], tool_binary_b3: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", INPUT_KEY_DOMAIN.as_bytes());
    let count = u64::try_from(sorted_inputs_b3.len()).unwrap_or(u64::MAX);
    update_framed(&mut hasher, b"inputs_count", &count.to_le_bytes());
    for digest in sorted_inputs_b3 {
        update_framed(&mut hasher, b"input_b3", digest.as_bytes());
    }
    update_framed(&mut hasher, b"tool_binary_b3", tool_binary_b3.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn compute_proof_digest(
    schema: &str,
    input_b3: &str,
    sorted_inputs_b3: &[String],
    tool_binary_b3: &str,
    exit_code: i32,
    stdout_b3: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", PROOF_DIGEST_DOMAIN.as_bytes());
    update_framed(&mut hasher, b"schema", schema.as_bytes());
    update_framed(&mut hasher, b"input_b3", input_b3.as_bytes());
    let count = u64::try_from(sorted_inputs_b3.len()).unwrap_or(u64::MAX);
    update_framed(&mut hasher, b"sorted_inputs_count", &count.to_le_bytes());
    for digest in sorted_inputs_b3 {
        update_framed(&mut hasher, b"sorted_input_b3", digest.as_bytes());
    }
    update_framed(&mut hasher, b"tool_binary_b3", tool_binary_b3.as_bytes());
    update_framed(&mut hasher, b"exit_code", &exit_code.to_le_bytes());
    update_framed(&mut hasher, b"stdout_b3", stdout_b3.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn update_framed(hasher: &mut blake3::Hasher, label: &[u8], value: &[u8]) {
    let label_len = u64::try_from(label.len()).unwrap_or(u64::MAX);
    hasher.update(&label_len.to_le_bytes());
    hasher.update(label);
    let value_len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&value_len.to_le_bytes());
    hasher.update(value);
}

fn is_lower_blake3_hex(value: &str) -> bool {
    value.len() == BLAKE3_HEX_LEN && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
