//! Native `ca://` `BaoBlobRef` content-addressed data plane (`ca-bao.16k.v1`)
//! and cryptographically verified cross-machine `CaStepCache` for Operation Packs.
//!
//! Bit-exact with the cross-repo `ca-bao.16k.v1` 16 KiB Merkle tree specification:
//! - Leaf: `BLAKE3(b"ca-bao.16k.leaf.v1\0" || chunk_index_u64_le || chunk_len_u64_le ||
//!   chunk_bytes)`
//! - Parent (promote-unpaired): `BLAKE3(b"ca-bao.16k.parent.v1\0" || tree_level_u32_le ||
//!   pair_index_u64_le || left_32 || right_32)`
//! - Root: `BLAKE3(b"ca-bao.16k.root.v1\0" || total_bytes_u64_le || chunk_count_u64_le || [top_32
//!   if chunk_count > 0])`

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Read as _;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use base64::Engine as _;
use serde::Deserialize;
use serde::Serialize;

use crate::pre_commit_mesh::HostSigningKey;

/// Fixed chunk size (16 KiB) for `ca-bao.16k.v1` Merkle trees.
pub const BAO_CHUNK_BYTES: usize = 16_384;
/// Fixed chunk size (`u32`) matching `BaoBlobRef::chunk_bytes`.
pub const BAO_CHUNK_BYTES_U32: u32 = 16_384;
/// Canonical `ca-bao.16k.v1` Merkle root for a 0-byte blob.
pub const EMPTY_BAO_ROOT_BLAKE3: &str = "ccc8dd32f79bc0ea599f7c9dc4f656946dc152b6fdd1dbbf6e0e0ccbe05e9dfa";
/// Canonical BLAKE3 content digest for a 0-byte blob.
pub const EMPTY_CONTENT_BLAKE3: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
/// URI prefix for content-addressed `BaoBlobRef` root pointers.
pub const CA_URI_PREFIX: &str = "ca://";
/// Schema identifier for persisted `LatticeCaBaoStore` manifests.
pub const CA_MANIFEST_SCHEMA: &str = "lattice.ca-bao-manifest.v1";
/// Schema identifier for portable verified cross-machine cache bundles.
pub const CA_STEP_CACHE_BUNDLE_SCHEMA: &str = "lattice.ca-step-cache-bundle.v1";
/// Maximum JSON recursion depth when scanning for `BaoBlobRef` / `ca://` references.
pub const MAX_CA_JSON_DEPTH: usize = 32;
/// Maximum Merkle sibling steps permitted in a [`BaoInclusionProof`] (`u64` chunk index depth).
pub const MAX_INCLUSION_PROOF_SIBLINGS: usize = 64;
/// Maximum permitted byte length for `BaoBlobRef::iroh_blob_ticket`.
pub const MAX_IROH_TICKET_BYTES: usize = 2_048;
/// Maximum serialized manifest size accepted when reading from disk (`4 MiB`).
pub const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
/// Maximum chunk entries permitted inside a single [`CaBlobManifest`] (`4 MiB / 128`).
pub const MAX_MANIFEST_CHUNKS: usize = MAX_MANIFEST_BYTES / 128;
/// Maximum serialized step-cache entry size accepted when reading from disk (`256 KiB`).
pub const MAX_STEP_ENTRY_BYTES: usize = 256 * 1024;
/// Maximum chunks permitted inside a single imported `VerifiedCacheBundle`.
pub const MAX_BUNDLE_CHUNKS: usize = 65_536;
/// Maximum total decoded chunk bytes permitted inside a single imported `VerifiedCacheBundle`.
pub const MAX_BUNDLE_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// Maximum manifests permitted inside a single imported `VerifiedCacheBundle`.
pub const MAX_BUNDLE_MANIFESTS: usize = 4_096;
/// Maximum step entries permitted inside a single imported `VerifiedCacheBundle`.
pub const MAX_BUNDLE_ENTRIES: usize = 4_096;
/// Maximum serialized JSON payload bytes accepted when hashing a [`VerifiedCacheBundle`]
/// (`128 MiB`).
pub const MAX_BUNDLE_SERIALIZED_BYTES: usize = 128 * 1024 * 1024;

const MAX_MANIFEST_SCHEMA_BYTES: usize = 64;

const BAO_LEAF_DOMAIN: &[u8] = b"ca-bao.16k.leaf.v1\0";
const BAO_PARENT_DOMAIN: &[u8] = b"ca-bao.16k.parent.v1\0";
const BAO_ROOT_DOMAIN: &[u8] = b"ca-bao.16k.root.v1\0";
const STEP_KEY_DOMAIN: &[u8] = b"lattice.ca-step-cache-key.v1\0";
const CACHE_BUNDLE_SIGNATURE_DOMAIN: &[u8] = b"lattice.ca-cache-bundle-signature.v1\0";
/// Schema identifier for Ed25519 signatures carried by `VerifiedCacheBundle`.
pub const CA_CACHE_BUNDLE_SIGNATURE_SCHEMA: &str = "lattice.ca-cache-bundle-signature.v1";
/// Signature algorithm identifier for signed CA step-cache bundles.
pub const CA_CACHE_BUNDLE_SIGNATURE_ALG: &str = "ed25519-blake3-v1";

const CHUNKS_DIR_NAME: &str = "chunks";
const MANIFESTS_DIR_NAME: &str = "manifests";
const STEP_CACHE_DIR_NAME: &str = "step_cache";
const STEP_CACHE_LOCK_FILENAME: &str = ".step_cache.lock";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Typed fail-closed error for the `ca://` Bao data plane and `CaStepCache`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaPlaneError {
    InvalidDigest(&'static str),
    InvalidBlobRef(String),
    InvalidCaUri(String),
    InvalidProof(String),
    InvalidManifest(String),
    InvalidBundle(String),
    VerificationFailed(String),
    LimitExceeded(String),
    UnsafePath(String),
    NotFound(String),
    Io(String),
    Encoding(String),
}

impl fmt::Display for CaPlaneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDigest(msg) => write!(formatter, "invalid CA digest: {msg}"),
            Self::InvalidBlobRef(msg) => write!(formatter, "invalid BaoBlobRef: {msg}"),
            Self::InvalidCaUri(msg) => write!(formatter, "invalid ca:// URI: {msg}"),
            Self::InvalidProof(msg) => write!(formatter, "invalid Bao inclusion proof: {msg}"),
            Self::InvalidManifest(msg) => write!(formatter, "invalid CA manifest: {msg}"),
            Self::InvalidBundle(msg) => write!(formatter, "invalid CA cache bundle: {msg}"),
            Self::VerificationFailed(msg) => write!(formatter, "CA Bao verification failed: {msg}"),
            Self::LimitExceeded(msg) => write!(formatter, "CA data plane limit exceeded: {msg}"),
            Self::UnsafePath(msg) => write!(formatter, "unsafe CA store path: {msg}"),
            Self::NotFound(msg) => write!(formatter, "CA object not found: {msg}"),
            Self::Io(msg) => write!(formatter, "CA store I/O failed: {msg}"),
            Self::Encoding(msg) => write!(formatter, "CA encoding failed: {msg}"),
        }
    }
}

impl std::error::Error for CaPlaneError {}

/// Content-addressed 16 KiB `ca-bao.16k.v1` blob reference with optional Iroh ticket and
/// redaction proof.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BaoBlobRef {
    pub bao_root_blake3: String,
    pub content_blake3: String,
    pub total_bytes: u64,
    pub chunk_bytes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_blob_ticket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redaction_proof_blake3: Option<String>,
}

/// Optional transport/redaction metadata attached when constructing a [`BaoBlobRef`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BaoBlobRefMetadata {
    pub iroh_blob_ticket: Option<String>,
    pub redaction_proof_blake3: Option<String>,
}

/// Single `O(log N)` Merkle sibling step in a [`BaoInclusionProof`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BaoProofSibling {
    pub tree_level: u32,
    pub pair_index: u64,
    pub is_left_sibling: bool,
    pub sibling_hash_blake3: String,
}

/// `O(log N)` `ca-bao.16k.v1` Merkle inclusion proof for a single 16 KiB chunk.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BaoInclusionProof {
    pub bao_root_blake3: String,
    pub total_bytes: u64,
    pub chunk_count: u64,
    pub chunk_index: u64,
    pub siblings: Vec<BaoProofSibling>,
}

/// Persisted manifest binding a `bao_root_blake3` to its ordered 16 KiB leaf hashes and
/// content-deduplicated chunk keys.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaBlobManifest {
    pub schema: String,
    pub bao_root_blake3: String,
    pub content_blake3: String,
    pub total_bytes: u64,
    pub chunk_bytes: u32,
    pub chunk_hashes: Vec<String>,
    pub chunk_content_hashes: Vec<String>,
}

/// Reference extracted from a JSON document during `ca://` / `BaoBlobRef` scanning.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaJsonRef {
    BlobRef(BaoBlobRef),
    UriRoot(String),
}

/// Input tuple hashed to produce a deterministic [`CaStepCacheEntry::step_key`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaStepKeyInput {
    pub pack_identity: String,
    pub catalog_identity: String,
    pub type_id: String,
    pub type_revision: String,
    pub method: String,
    pub arguments_identity: String,
    pub input_bao_roots: Vec<String>,
}

/// Persisted step-cache record mapping a `step_key` to content-addressed output roots.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaStepCacheEntry {
    pub step_key: String,
    pub output_json_bao_root: String,
    #[serde(default)]
    pub output_artifact_roots: Vec<String>,
    pub recorded_at_unix_secs: u64,
}

/// Ed25519 signature binding a [`VerifiedCacheBundle`] payload to a trusted producer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaCacheBundleSignature {
    pub schema: String,
    pub bundle_blake3: String,
    pub signature_alg: String,
    pub signer_pubkey_hex: String,
    pub ed25519_signature_hex: String,
}

/// Portable delta bundle carrying verified step-cache entries, manifests, only the missing
/// 16 KiB chunks (base64-encoded, keyed by `blake3(chunk_bytes)`), and a producer signature.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedCacheBundle {
    pub schema: String,
    pub entries: Vec<CaStepCacheEntry>,
    pub manifests: BTreeMap<String, CaBlobManifest>,
    pub chunks: BTreeMap<String, String>,
    pub signature: CaCacheBundleSignature,
}

#[derive(Serialize)]
struct CacheBundleSigningPayload<'a> {
    schema: &'a str,
    entries: &'a [CaStepCacheEntry],
    manifests: &'a BTreeMap<String, CaBlobManifest>,
    chunks: &'a BTreeMap<String, String>,
}

struct Blake3Writer {
    hasher: blake3::Hasher,
    remaining: usize,
    budget_exceeded: bool,
}

impl Blake3Writer {
    fn new(budget: usize) -> Self {
        Self {
            hasher: blake3::Hasher::new(),
            remaining: budget,
            budget_exceeded: false,
        }
    }
}

impl std::io::Write for Blake3Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > self.remaining {
            self.budget_exceeded = true;
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bundle serialized size exceeded"));
        }
        self.remaining = self.remaining.saturating_sub(buf.len());
        self.hasher.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Summary returned after fail-closed admission of a [`VerifiedCacheBundle`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheImportReport {
    pub entries_imported: usize,
    pub manifests_imported: usize,
    pub chunks_imported: usize,
    pub chunks_reused: usize,
}

/// Content-addressed 16 KiB deduplicated chunk pool and manifest store (`0700` dirs, `0600` files,
/// `O_NOFOLLOW | O_NONBLOCK`, ancestor symlink checks).
#[derive(Clone, Debug)]
pub struct LatticeCaBaoStore {
    root: PathBuf,
}

/// Cryptographically verified cross-machine step cache backed by [`LatticeCaBaoStore`].
#[derive(Clone, Debug)]
pub struct CaStepCache {
    store: LatticeCaBaoStore,
}

#[derive(Clone, Copy, Debug)]
struct ParentPosition {
    tree_level: u32,
    pair_index: u64,
}

#[derive(Clone, Copy, Debug)]
struct ChunkTarget {
    total_bytes: u64,
    chunk_index: u64,
}

/// Return `true` iff `value` is exactly 64 lowercase hexadecimal ASCII characters.
#[must_use]
pub const fn is_canonical_blake3_hex(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 64 {
        return false;
    }
    let mut index = 0;
    while index < 64 {
        if !matches!(bytes[index], b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
        index += 1;
    }
    true
}

/// Lossless, compile-time-verified widening of `usize` to `u64` without fallback sentinels.
const fn usize_to_u64_exact(value: usize) -> u64 {
    const { assert!(size_of::<usize>() <= size_of::<u64>()) };
    let mut le_bytes = [0_u8; size_of::<u64>()];
    let src = value.to_le_bytes();
    let mut index = 0;
    while index < src.len() {
        le_bytes[index] = src[index];
        index += 1;
    }
    u64::from_le_bytes(le_bytes)
}

fn remove_temp_file_logged(dir: &cap_std::fs::Dir, filename: &str) {
    if let Err(err) = dir.remove_file(filename)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%filename, %err, "failed to remove temporary CA plane file");
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn remove_temp_dir_logged(parent_dir: &cap_std::fs::Dir, dirname: &str) {
    if let Err(err) = parent_dir.remove_dir(dirname)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%dirname, %err, "failed to remove temporary CA plane directory");
    }
}

/// Compute the canonical `ca-bao.16k.v1` leaf digest for a single 16 KiB chunk.
#[must_use]
pub fn compute_bao_leaf_hash(chunk_index: u64, chunk: &[u8]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(BAO_LEAF_DOMAIN);
    let chunk_len = usize_to_u64_exact(chunk.len());
    hasher.update(&chunk_index.to_le_bytes());
    hasher.update(&chunk_len.to_le_bytes());
    hasher.update(chunk);
    hasher.finalize()
}

fn compute_bao_parent_hash(pos: ParentPosition, children: [blake3::Hash; 2]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(BAO_PARENT_DOMAIN);
    hasher.update(&pos.tree_level.to_le_bytes());
    hasher.update(&pos.pair_index.to_le_bytes());
    hasher.update(children[0].as_bytes());
    hasher.update(children[1].as_bytes());
    hasher.finalize()
}

fn compute_bao_root_hash(total_bytes: u64, chunk_count: u64, top: Option<&blake3::Hash>) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(BAO_ROOT_DOMAIN);
    hasher.update(&total_bytes.to_le_bytes());
    hasher.update(&chunk_count.to_le_bytes());
    if let Some(top_hash) = top {
        hasher.update(top_hash.as_bytes());
    }
    hasher.finalize()
}

fn expected_chunk_count(total_bytes: u64) -> u64 {
    total_bytes.div_ceil(BAO_CHUNK_BYTES as u64)
}

fn expected_chunk_len(target: ChunkTarget, chunk_count: u64) -> Result<usize, CaPlaneError> {
    if chunk_count == 0 || target.chunk_index >= chunk_count {
        return Err(CaPlaneError::InvalidProof(format!(
            "chunk_index {} out of bounds for chunk_count {chunk_count}",
            target.chunk_index
        )));
    }
    if target.chunk_index + 1 < chunk_count {
        return Ok(BAO_CHUNK_BYTES);
    }
    let remainder = target.total_bytes % (BAO_CHUNK_BYTES as u64);
    let len = if remainder == 0 {
        BAO_CHUNK_BYTES as u64
    } else {
        remainder
    };
    usize::try_from(len).map_err(|_| CaPlaneError::LimitExceeded("chunk length exceeds usize".to_string()))
}

fn parse_hash_hex(hex: &str, field: &'static str) -> Result<blake3::Hash, CaPlaneError> {
    if !is_canonical_blake3_hex(hex) {
        return Err(CaPlaneError::InvalidDigest(field));
    }
    blake3::Hash::from_hex(hex).map_err(|_| CaPlaneError::InvalidDigest(field))
}

/// Compute ordered 16 KiB `ca-bao.16k.v1` leaf hashes for `bytes`.
#[must_use]
pub fn compute_bao_chunk_hashes(bytes: &[u8]) -> Vec<String> {
    let mut hashes = Vec::with_capacity(bytes.len().div_ceil(BAO_CHUNK_BYTES));
    for (idx, chunk) in bytes.chunks(BAO_CHUNK_BYTES).enumerate() {
        let chunk_index = usize_to_u64_exact(idx);
        hashes.push(compute_bao_leaf_hash(chunk_index, chunk).to_hex().to_string());
    }
    hashes
}

fn fold_level_once(level: &[blake3::Hash], tree_level: u32) -> Vec<blake3::Hash> {
    let mut next_level = Vec::with_capacity(level.len().div_ceil(2));
    let (pairs, remainder) = level.as_chunks::<2>();
    for (pair_idx, &[left, right]) in pairs.iter().enumerate() {
        let pos = ParentPosition {
            tree_level,
            pair_index: usize_to_u64_exact(pair_idx),
        };
        next_level.push(compute_bao_parent_hash(pos, [left, right]));
    }
    if let Some(unpaired) = remainder.first() {
        next_level.push(*unpaired);
    }
    next_level
}

/// Fold ordered 16 KiB `ca-bao.16k.v1` leaf hashes into the canonical root digest.
pub fn fold_bao_root_from_chunk_hashes(chunk_hashes: &[String], total_bytes: u64) -> Result<String, CaPlaneError> {
    let expected = expected_chunk_count(total_bytes);
    let actual = usize_to_u64_exact(chunk_hashes.len());
    if actual != expected {
        return Err(CaPlaneError::VerificationFailed(format!(
            "chunk count {actual} does not match expected {expected} for total_bytes={total_bytes}"
        )));
    }
    let mut level = Vec::with_capacity(chunk_hashes.len());
    for digest in chunk_hashes {
        level.push(parse_hash_hex(digest, "chunk leaf hash must be 64 lowercase hex chars")?);
    }
    let mut tree_level: u32 = 0;
    while level.len() > 1 {
        level = fold_level_once(&level, tree_level);
        tree_level = tree_level.saturating_add(1);
    }
    let root = compute_bao_root_hash(total_bytes, actual, level.first());
    Ok(root.to_hex().to_string())
}

/// Compute the canonical 16 KiB `ca-bao.16k.v1` Merkle root digest as 64 lowercase hex chars.
#[must_use]
pub fn compute_canonical_bao_root_hex(bytes: &[u8]) -> String {
    let total_bytes = usize_to_u64_exact(bytes.len());
    let mut level: Vec<blake3::Hash> = bytes
        .chunks(BAO_CHUNK_BYTES)
        .enumerate()
        .map(|(idx, chunk)| compute_bao_leaf_hash(usize_to_u64_exact(idx), chunk))
        .collect();
    let chunk_count = usize_to_u64_exact(level.len());
    let mut tree_level: u32 = 0;
    while level.len() > 1 {
        level = fold_level_once(&level, tree_level);
        tree_level = tree_level.saturating_add(1);
    }
    compute_bao_root_hash(total_bytes, chunk_count, level.first()).to_hex().to_string()
}

/// Validate wire invariants for a [`BaoBlobRef`].
pub fn validate_bao_blob_ref(blob_ref: &BaoBlobRef) -> Result<(), CaPlaneError> {
    if !is_canonical_blake3_hex(&blob_ref.bao_root_blake3) {
        return Err(CaPlaneError::InvalidBlobRef("bao_root_blake3 must be 64 lowercase hex characters".to_string()));
    }
    if !is_canonical_blake3_hex(&blob_ref.content_blake3) {
        return Err(CaPlaneError::InvalidBlobRef("content_blake3 must be 64 lowercase hex characters".to_string()));
    }
    if blob_ref.chunk_bytes != BAO_CHUNK_BYTES_U32 {
        return Err(CaPlaneError::InvalidBlobRef(format!("chunk_bytes must equal {BAO_CHUNK_BYTES_U32}")));
    }
    if blob_ref.total_bytes == 0 {
        if blob_ref.content_blake3 != EMPTY_CONTENT_BLAKE3 {
            return Err(CaPlaneError::InvalidBlobRef("empty blob content_blake3 must equal BLAKE3(\"\")".to_string()));
        }
        if blob_ref.bao_root_blake3 != EMPTY_BAO_ROOT_BLAKE3 {
            return Err(CaPlaneError::InvalidBlobRef(
                "empty blob bao_root_blake3 must equal canonical empty ca-bao.16k.v1 root".to_string(),
            ));
        }
    }
    if let Some(ticket) = blob_ref.iroh_blob_ticket.as_deref()
        && (ticket.is_empty()
            || ticket.len() > MAX_IROH_TICKET_BYTES
            || ticket.starts_with('-')
            || !ticket.bytes().all(|byte| byte.is_ascii_graphic()))
    {
        return Err(CaPlaneError::InvalidBlobRef(
            "iroh_blob_ticket must be 1..=2048 ASCII-graphic bytes without leading '-'".to_string(),
        ));
    }
    if let Some(proof) = blob_ref.redaction_proof_blake3.as_deref()
        && !is_canonical_blake3_hex(proof)
    {
        return Err(CaPlaneError::InvalidBlobRef(
            "redaction_proof_blake3 must be 64 lowercase hex characters".to_string(),
        ));
    }
    Ok(())
}

/// Construct a validated canonical 16 KiB [`BaoBlobRef`] for `bytes`.
pub fn build_bao_blob_ref(bytes: &[u8], metadata: BaoBlobRefMetadata) -> Result<BaoBlobRef, CaPlaneError> {
    let total_bytes = u64::try_from(bytes.len())
        .map_err(|_| CaPlaneError::LimitExceeded("payload length exceeds u64".to_string()))?;
    let blob_ref = BaoBlobRef {
        bao_root_blake3: compute_canonical_bao_root_hex(bytes),
        content_blake3: blake3::hash(bytes).to_hex().to_string(),
        total_bytes,
        chunk_bytes: BAO_CHUNK_BYTES_U32,
        iroh_blob_ticket: metadata.iroh_blob_ticket,
        redaction_proof_blake3: metadata.redaction_proof_blake3,
    };
    validate_bao_blob_ref(&blob_ref)?;
    Ok(blob_ref)
}

/// Cryptographically verify in-memory `bytes` against a [`BaoBlobRef`].
pub fn verify_bao_blob_ref_bytes(blob_ref: &BaoBlobRef, bytes: &[u8]) -> Result<(), CaPlaneError> {
    validate_bao_blob_ref(blob_ref)?;
    let actual_len = u64::try_from(bytes.len())
        .map_err(|_| CaPlaneError::LimitExceeded("payload length exceeds u64".to_string()))?;
    if actual_len != blob_ref.total_bytes {
        return Err(CaPlaneError::VerificationFailed(format!(
            "byte length mismatch: expected {}, got {actual_len}",
            blob_ref.total_bytes
        )));
    }
    let actual_content = blake3::hash(bytes).to_hex().to_string();
    if actual_content != blob_ref.content_blake3 {
        return Err(CaPlaneError::VerificationFailed("content_blake3 mismatch".to_string()));
    }
    let actual_root = compute_canonical_bao_root_hex(bytes);
    if actual_root != blob_ref.bao_root_blake3 {
        return Err(CaPlaneError::VerificationFailed("bao_root_blake3 mismatch".to_string()));
    }
    Ok(())
}

/// Build an `O(log N)` [`BaoInclusionProof`] for `chunk_index` from ordered leaf hashes.
pub fn build_inclusion_proof(
    chunk_hashes: &[String],
    total_bytes: u64,
    chunk_index: usize,
) -> Result<BaoInclusionProof, CaPlaneError> {
    let chunk_count = expected_chunk_count(total_bytes);
    if total_bytes == 0 || chunk_count == 0 {
        return Err(CaPlaneError::InvalidProof("empty blob has no chunks to prove".to_string()));
    }
    if usize_to_u64_exact(chunk_hashes.len()) != chunk_count {
        return Err(CaPlaneError::InvalidProof("chunk_hashes length does not match total_bytes".to_string()));
    }
    if chunk_index >= chunk_hashes.len() {
        return Err(CaPlaneError::InvalidProof(format!(
            "chunk_index {chunk_index} out of bounds for {chunk_count} chunks"
        )));
    }
    let mut level = Vec::with_capacity(chunk_hashes.len());
    for digest in chunk_hashes {
        level.push(parse_hash_hex(digest, "chunk leaf hash must be 64 lowercase hex chars")?);
    }
    let mut siblings = Vec::with_capacity(MAX_INCLUSION_PROOF_SIBLINGS);
    let mut idx = chunk_index;
    let mut tree_level: u32 = 0;
    while level.len() > 1 {
        if idx % 2 == 1 {
            siblings.push(BaoProofSibling {
                tree_level,
                pair_index: usize_to_u64_exact(idx / 2),
                is_left_sibling: true,
                sibling_hash_blake3: level[idx - 1].to_hex().to_string(),
            });
        } else if idx + 1 < level.len() {
            siblings.push(BaoProofSibling {
                tree_level,
                pair_index: usize_to_u64_exact(idx / 2),
                is_left_sibling: false,
                sibling_hash_blake3: level[idx + 1].to_hex().to_string(),
            });
        }
        level = fold_level_once(&level, tree_level);
        idx /= 2;
        tree_level = tree_level.saturating_add(1);
    }
    let bao_root_blake3 = compute_bao_root_hash(total_bytes, chunk_count, level.first()).to_hex().to_string();
    Ok(BaoInclusionProof {
        bao_root_blake3,
        total_bytes,
        chunk_count,
        chunk_index: usize_to_u64_exact(chunk_index),
        siblings,
    })
}

/// Build an `O(log N)` [`BaoInclusionProof`] directly from raw payload `bytes`.
pub fn build_inclusion_proof_from_bytes(bytes: &[u8], chunk_index: usize) -> Result<BaoInclusionProof, CaPlaneError> {
    let total_bytes = u64::try_from(bytes.len())
        .map_err(|_| CaPlaneError::LimitExceeded("payload length exceeds u64".to_string()))?;
    let chunk_hashes = compute_bao_chunk_hashes(bytes);
    build_inclusion_proof(&chunk_hashes, total_bytes, chunk_index)
}

fn validate_inclusion_proof_geometry(proof: &BaoInclusionProof) -> Result<usize, CaPlaneError> {
    if proof.siblings.len() > MAX_INCLUSION_PROOF_SIBLINGS {
        return Err(CaPlaneError::InvalidProof(format!(
            "inclusion proof sibling count {} exceeds maximum depth of {MAX_INCLUSION_PROOF_SIBLINGS}",
            proof.siblings.len()
        )));
    }
    if !is_canonical_blake3_hex(&proof.bao_root_blake3) {
        return Err(CaPlaneError::InvalidProof("proof bao_root_blake3 must be 64 lowercase hex chars".to_string()));
    }
    if proof.total_bytes == 0 || proof.chunk_count == 0 {
        return Err(CaPlaneError::InvalidProof("inclusion proof requires non-empty blob".to_string()));
    }
    if expected_chunk_count(proof.total_bytes) != proof.chunk_count {
        return Err(CaPlaneError::InvalidProof("proof chunk_count does not match total_bytes".to_string()));
    }
    let target = ChunkTarget {
        total_bytes: proof.total_bytes,
        chunk_index: proof.chunk_index,
    };
    let expected_len = expected_chunk_len(target, proof.chunk_count)?;
    let mut width = proof.chunk_count;
    let mut idx = proof.chunk_index;
    let mut tree_level: u32 = 0;
    let mut sibling_iter = proof.siblings.iter();
    while width > 1 {
        let is_unpaired_promotion = idx.is_multiple_of(2) && idx + 1 == width;
        if !is_unpaired_promotion {
            let step = sibling_iter
                .next()
                .ok_or_else(|| CaPlaneError::InvalidProof("inclusion proof missing sibling step".to_string()))?;
            let expected_left = idx % 2 == 1;
            let expected_pair = idx / 2;
            if step.tree_level != tree_level
                || step.pair_index != expected_pair
                || step.is_left_sibling != expected_left
            {
                return Err(CaPlaneError::InvalidProof(format!(
                    "inclusion proof step mismatch at tree_level={tree_level}"
                )));
            }
            if !is_canonical_blake3_hex(&step.sibling_hash_blake3) {
                return Err(CaPlaneError::InvalidDigest("sibling_hash_blake3 must be 64 hex chars"));
            }
        }
        idx /= 2;
        width = width.div_ceil(2);
        tree_level = tree_level.saturating_add(1);
    }
    if sibling_iter.next().is_some() {
        return Err(CaPlaneError::InvalidProof(
            "inclusion proof contains unexpected trailing sibling steps".to_string(),
        ));
    }
    Ok(expected_len)
}

/// Verify an `O(log N)` [`BaoInclusionProof`] against `chunk_bytes` fail-closed.
pub fn verify_inclusion_proof(proof: &BaoInclusionProof, chunk_bytes: &[u8]) -> Result<(), CaPlaneError> {
    let expected_len = validate_inclusion_proof_geometry(proof)?;
    if chunk_bytes.len() != expected_len {
        return Err(CaPlaneError::VerificationFailed(format!(
            "chunk length mismatch for chunk {}: expected {expected_len}, got {}",
            proof.chunk_index,
            chunk_bytes.len()
        )));
    }
    let mut current = compute_bao_leaf_hash(proof.chunk_index, chunk_bytes);
    for step in &proof.siblings {
        let sibling_hash = parse_hash_hex(&step.sibling_hash_blake3, "sibling_hash_blake3 must be 64 hex chars")?;
        let children = if step.is_left_sibling {
            [sibling_hash, current]
        } else {
            [current, sibling_hash]
        };
        let pos = ParentPosition {
            tree_level: step.tree_level,
            pair_index: step.pair_index,
        };
        current = compute_bao_parent_hash(pos, children);
    }
    let computed_root = compute_bao_root_hash(proof.total_bytes, proof.chunk_count, Some(&current));
    if computed_root.to_hex().as_str() != proof.bao_root_blake3 {
        return Err(CaPlaneError::VerificationFailed(
            "computed inclusion proof root does not match bao_root_blake3".to_string(),
        ));
    }
    Ok(())
}

/// Compute the canonical BLAKE3 `step_key` for [`CaStepCache`].
pub fn compute_step_key(input: &CaStepKeyInput) -> Result<String, CaPlaneError> {
    for root in &input.input_bao_roots {
        if !is_canonical_blake3_hex(root) {
            return Err(CaPlaneError::InvalidDigest("input_bao_roots entries must be 64 lowercase hex chars"));
        }
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(STEP_KEY_DOMAIN);
    for field in [
        input.pack_identity.as_str(),
        input.catalog_identity.as_str(),
        input.type_id.as_str(),
        input.type_revision.as_str(),
        input.method.as_str(),
        input.arguments_identity.as_str(),
    ] {
        let len = usize_to_u64_exact(field.len());
        hasher.update(&len.to_le_bytes());
        hasher.update(field.as_bytes());
    }
    let root_count = usize_to_u64_exact(input.input_bao_roots.len());
    hasher.update(&root_count.to_le_bytes());
    for root in &input.input_bao_roots {
        let len = usize_to_u64_exact(root.len());
        hasher.update(&len.to_le_bytes());
        hasher.update(root.as_bytes());
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceBaoManifestWire {
    total_bytes: u64,
    chunk_bytes: u64,
    content_blake3: String,
    bao_root_blake3: String,
    chunk_hashes: Vec<String>,
}

fn is_valid_evidence_bao_manifest(value: &serde_json::Value) -> bool {
    let Ok(manifest) = serde_json::from_value::<EvidenceBaoManifestWire>(value.clone()) else {
        return false;
    };
    if manifest.chunk_bytes != u64::from(BAO_CHUNK_BYTES_U32)
        || !is_canonical_blake3_hex(&manifest.content_blake3)
        || !is_canonical_blake3_hex(&manifest.bao_root_blake3)
        || manifest.chunk_hashes.len() > MAX_MANIFEST_CHUNKS
    {
        return false;
    }
    if manifest.total_bytes == 0 && manifest.content_blake3 != EMPTY_CONTENT_BLAKE3 {
        return false;
    }
    fold_bao_root_from_chunk_hashes(&manifest.chunk_hashes, manifest.total_bytes)
        .is_ok_and(|folded| folded == manifest.bao_root_blake3)
}

fn is_valid_non_blob_ref_bao_object(
    value: &serde_json::Value,
    entries: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    if entries.get("schema").and_then(serde_json::Value::as_str) == Some(CA_MANIFEST_SCHEMA)
        && let Ok(manifest) = serde_json::from_value::<CaBlobManifest>(value.clone())
        && validate_manifest_structure(&manifest, &manifest.bao_root_blake3).is_ok()
    {
        return true;
    }
    if entries.contains_key("chunk_hashes") && !entries.contains_key("schema") && is_valid_evidence_bao_manifest(value)
    {
        return true;
    }
    if entries.contains_key("siblings")
        && let Ok(proof) = serde_json::from_value::<BaoInclusionProof>(value.clone())
        && validate_inclusion_proof_geometry(&proof).is_ok()
    {
        return true;
    }
    false
}

fn is_leading_ca_uri_obfuscation(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

fn scan_json_for_ca_refs(
    value: &serde_json::Value,
    depth: usize,
    out: &mut Vec<CaJsonRef>,
) -> Result<(), CaPlaneError> {
    if depth > MAX_CA_JSON_DEPTH {
        return Err(CaPlaneError::LimitExceeded(format!("JSON nesting depth exceeds maximum of {MAX_CA_JSON_DEPTH}")));
    }
    match value {
        serde_json::Value::String(text) => {
            let trimmed = text.trim_start_matches(is_leading_ca_uri_obfuscation);
            if trimmed
                .as_bytes()
                .get(..CA_URI_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CA_URI_PREFIX.as_bytes()))
            {
                let Some(root) = text.strip_prefix(CA_URI_PREFIX) else {
                    return Err(CaPlaneError::InvalidCaUri(format!(
                        "ca:// URI must begin with exact lowercase 'ca://' without leading whitespace/control/format characters, got '{text}'"
                    )));
                };
                if !is_canonical_blake3_hex(root) {
                    return Err(CaPlaneError::InvalidCaUri(format!(
                        "ca:// URI must reference a 64-char lowercase hex bao_root_blake3, got '{text}'"
                    )));
                }
                out.push(CaJsonRef::UriRoot(root.to_string()));
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                scan_json_for_ca_refs(item, depth.saturating_add(1), out)?;
            }
        }
        serde_json::Value::Object(entries) => {
            if entries.contains_key("bao_root_blake3") {
                if !is_valid_non_blob_ref_bao_object(value, entries) {
                    let blob_ref: BaoBlobRef = serde_json::from_value(value.clone()).map_err(|error| {
                        CaPlaneError::InvalidBlobRef(format!("malformed embedded BaoBlobRef object: {error}"))
                    })?;
                    validate_bao_blob_ref(&blob_ref)?;
                    out.push(CaJsonRef::BlobRef(blob_ref));
                }
            } else {
                for item in entries.values() {
                    scan_json_for_ca_refs(item, depth.saturating_add(1), out)?;
                }
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
    Ok(())
}

/// Recursively extract all embedded [`BaoBlobRef`] objects and `ca://<64-hex>` URIs from `value`
/// (bounded depth `<= 32`).
pub fn extract_ca_refs(value: &serde_json::Value) -> Result<Vec<CaJsonRef>, CaPlaneError> {
    let mut out = Vec::new();
    scan_json_for_ca_refs(value, 0, &mut out)?;
    Ok(out)
}

/// Recursively extract all embedded [`BaoBlobRef`] objects and `ca://<64-hex>` URIs from `value`
/// as validated [`BaoBlobRef`] descriptors (bounded depth `<= 32`).
///
/// Root-only `ca://<64-hex>` URIs are resolved against `store` and verified fail-closed so the
/// returned descriptors never contain fabricated placeholder metadata. Every returned descriptor
/// passes [`validate_bao_blob_ref`].
pub fn extract_bao_blob_refs(
    store: &LatticeCaBaoStore,
    value: &serde_json::Value,
) -> Result<Vec<BaoBlobRef>, CaPlaneError> {
    let refs = extract_ca_refs(value)?;
    let mut resolved_uris: BTreeMap<String, BaoBlobRef> = BTreeMap::new();
    let mut out = Vec::with_capacity(refs.len());
    for item in refs {
        match item {
            CaJsonRef::BlobRef(blob_ref) => {
                validate_bao_blob_ref(&blob_ref)?;
                out.push(blob_ref);
            }
            CaJsonRef::UriRoot(root) => {
                if let Some(cached) = resolved_uris.get(&root) {
                    out.push(cached.clone());
                } else {
                    let verified = store.verify_root(&root)?;
                    resolved_uris.insert(root, verified.clone());
                    out.push(verified);
                }
            }
        }
    }
    Ok(out)
}

/// Verify that every [`BaoBlobRef`] object and `ca://<64-hex>` URI in `value` exists in `store`
/// and passes full `ca-bao.16k.v1` verification fail-closed.
///
/// Verification is deduplicated per root within one call: a JSON value containing many copies
/// of the same root still verifies that root's manifest and chunks only once. Returns the total
/// number of CA references found in `value`.
pub fn verify_json_ca_refs(store: &LatticeCaBaoStore, value: &serde_json::Value) -> Result<usize, CaPlaneError> {
    let refs = extract_ca_refs(value)?;
    let mut manifests: BTreeMap<String, CaBlobManifest> = BTreeMap::new();
    let mut verified_roots: BTreeSet<String> = BTreeSet::new();
    for item in &refs {
        let (root, blob_ref) = match item {
            CaJsonRef::BlobRef(blob_ref) => {
                validate_bao_blob_ref(blob_ref)?;
                (blob_ref.bao_root_blake3.as_str(), Some(blob_ref))
            }
            CaJsonRef::UriRoot(root) => (root.as_str(), None),
        };
        if !manifests.contains_key(root) {
            let manifest = store.read_manifest(root)?;
            manifests.insert(root.to_string(), manifest);
        }
        let manifest = manifests
            .get(root)
            .ok_or_else(|| CaPlaneError::VerificationFailed("verified manifest cache miss".to_string()))?;
        if let Some(blob_ref) = blob_ref
            && (manifest.content_blake3 != blob_ref.content_blake3
                || manifest.total_bytes != blob_ref.total_bytes
                || manifest.chunk_bytes != blob_ref.chunk_bytes)
        {
            return Err(CaPlaneError::VerificationFailed(
                "stored CA manifest metadata does not match BaoBlobRef".to_string(),
            ));
        }
        if verified_roots.insert(root.to_string()) {
            store.verify_manifest_chunks_on_disk(manifest, None)?;
        }
    }
    Ok(refs.len())
}

// ---------------------------------------------------------------------------
// Secure private filesystem helpers (0700 dirs, 0600 files, O_NOFOLLOW | O_NONBLOCK)
// ---------------------------------------------------------------------------

fn validate_clean_abs_path(path: &Path) -> Result<&str, CaPlaneError> {
    let raw = path
        .to_str()
        .ok_or_else(|| CaPlaneError::UnsafePath("CA store path must be valid UTF-8".to_string()))?;
    if !crate::operation::runtime::is_clean_absolute_path(raw) {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store path '{raw}' must be a clean absolute path without traversal"
        )));
    }
    Ok(raw)
}

fn check_ancestors_no_symlinks(path: &Path, require_all_exist: bool) -> Result<(), CaPlaneError> {
    let _ = validate_clean_abs_path(path)?;
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CaPlaneError::UnsafePath("CA store path must not traverse symlinks".to_string()));
                }
                if !meta.is_dir() {
                    return Err(CaPlaneError::UnsafePath("CA store ancestor component is not a directory".to_string()));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !require_all_exist => break,
            Err(_) => {
                return Err(CaPlaneError::NotFound("CA store directory is unavailable".to_string()));
            }
        }
    }
    if require_all_exist {
        let canonical = fs::canonicalize(path)
            .map_err(|_| CaPlaneError::NotFound("CA store directory is unavailable".to_string()))?;
        if canonical != path {
            return Err(CaPlaneError::UnsafePath("CA store directory path is not canonical".to_string()));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn check_dir_private_owner(meta: &fs::Metadata) -> Result<(), CaPlaneError> {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    let expected_uid = nix::unistd::Uid::effective().as_raw();
    if meta.uid() != expected_uid {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store directory must be owned by effective uid {expected_uid}, found uid {}",
            meta.uid()
        )));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode != 0o700 {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store directory must have owner-only 0700 permissions, found {mode:04o}"
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_dir_private_owner(_meta: &fs::Metadata) -> Result<(), CaPlaneError> {
    Ok(())
}

#[cfg(unix)]
fn check_cap_dir_private_owner(meta: &cap_std::fs::Metadata) -> Result<(), CaPlaneError> {
    use cap_std::fs::MetadataExt as _;
    let expected_uid = nix::unistd::Uid::effective().as_raw();
    if meta.uid() != expected_uid {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store directory must be owned by effective uid {expected_uid}, found uid {}",
            meta.uid()
        )));
    }
    let mode = meta.mode() & 0o7777;
    if mode != 0o700 {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store directory must have owner-only 0700 permissions, found {mode:04o}"
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_cap_dir_private_owner(_meta: &cap_std::fs::Metadata) -> Result<(), CaPlaneError> {
    Ok(())
}

#[cfg(unix)]
fn check_file_private_owner(meta: &fs::Metadata) -> Result<(), CaPlaneError> {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    let expected_uid = nix::unistd::Uid::effective().as_raw();
    if meta.uid() != expected_uid {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store file must be owned by effective uid {expected_uid}, found uid {}",
            meta.uid()
        )));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode != 0o600 {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store file must have owner-only 0600 permissions, found {mode:04o}"
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_file_private_owner(_meta: &fs::Metadata) -> Result<(), CaPlaneError> {
    Ok(())
}

#[cfg(unix)]
fn check_same_std_inode(lstat: &fs::Metadata, fstat: &fs::Metadata) -> Result<(), CaPlaneError> {
    use std::os::unix::fs::MetadataExt as _;
    if lstat.dev() != fstat.dev() || lstat.ino() != fstat.ino() {
        return Err(CaPlaneError::UnsafePath(
            "CA store directory changed concurrently during open (inode mismatch)".to_string(),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_same_std_inode(_lstat: &fs::Metadata, _fstat: &fs::Metadata) -> Result<(), CaPlaneError> {
    Ok(())
}

#[cfg(unix)]
fn check_same_cap_and_std_inode(lstat: &cap_std::fs::Metadata, fstat: &fs::Metadata) -> Result<(), CaPlaneError> {
    use cap_std::fs::MetadataExt as _;
    if lstat.dev() != std::os::unix::fs::MetadataExt::dev(fstat)
        || lstat.ino() != std::os::unix::fs::MetadataExt::ino(fstat)
    {
        return Err(CaPlaneError::UnsafePath(
            "CA store subdirectory changed concurrently during open (inode mismatch)".to_string(),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_same_cap_and_std_inode(_lstat: &cap_std::fs::Metadata, _fstat: &fs::Metadata) -> Result<(), CaPlaneError> {
    Ok(())
}

#[cfg(any(test, not(all(target_os = "linux", target_env = "gnu"))))]
fn sync_directory(path: &Path) -> Result<(), CaPlaneError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let directory = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|error| CaPlaneError::Io(format!("failed to open CA directory for sync: {error}")))?;
        directory
            .sync_all()
            .map_err(|error| CaPlaneError::Io(format!("failed to sync CA directory: {error}")))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn sync_cap_dir(dir: &cap_std::fs::Dir) -> Result<(), CaPlaneError> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd as _;
        loop {
            match nix::unistd::fsync(dir.as_fd()) {
                Ok(()) => break,
                Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => {
                    return Err(CaPlaneError::Io(format!("failed to sync CA directory: {error}")));
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn open_verified_parent_dir(parent: &Path) -> Result<cap_std::fs::Dir, CaPlaneError> {
    use std::os::unix::fs::OpenOptionsExt as _;

    check_ancestors_no_symlinks(parent, true)?;
    let lstat = fs::symlink_metadata(parent)
        .map_err(|_| CaPlaneError::NotFound("CA store parent directory missing".to_string()))?;
    if lstat.file_type().is_symlink() || !lstat.is_dir() {
        return Err(CaPlaneError::UnsafePath("CA store parent path must be a non-symlink directory".to_string()));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(parent).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CaPlaneError::NotFound("CA store parent directory missing".to_string())
        } else {
            CaPlaneError::UnsafePath(format!("failed to open CA store parent safely: {err}"))
        }
    })?;
    let fstat = file.metadata().map_err(|err| CaPlaneError::Io(format!("failed to stat CA store parent: {err}")))?;
    if !fstat.is_dir() {
        return Err(CaPlaneError::UnsafePath("CA store parent is not a directory".to_string()));
    }
    check_same_std_inode(&lstat, &fstat)?;
    Ok(cap_std::fs::Dir::from_std_file(file))
}

fn open_verified_root_dir(root: &Path) -> Result<cap_std::fs::Dir, CaPlaneError> {
    check_ancestors_no_symlinks(root, true)?;
    let lstat =
        fs::symlink_metadata(root).map_err(|_| CaPlaneError::NotFound("CA store directory missing".to_string()))?;
    if lstat.file_type().is_symlink() || !lstat.is_dir() {
        return Err(CaPlaneError::UnsafePath("CA store directory must be a non-symlink directory".to_string()));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(root).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CaPlaneError::NotFound("CA store directory missing".to_string())
        } else {
            CaPlaneError::UnsafePath(format!("failed to open CA store root safely: {err}"))
        }
    })?;
    let fstat = file.metadata().map_err(|err| CaPlaneError::Io(format!("failed to stat CA store root: {err}")))?;
    if !fstat.is_dir() {
        return Err(CaPlaneError::UnsafePath("CA store root is not a directory".to_string()));
    }
    check_dir_private_owner(&fstat)?;
    check_same_std_inode(&lstat, &fstat)?;
    Ok(cap_std::fs::Dir::from_std_file(file))
}

fn ensure_verified_root_dir(root: &Path) -> Result<cap_std::fs::Dir, CaPlaneError> {
    check_ancestors_no_symlinks(root, false)?;
    match fs::symlink_metadata(root) {
        Ok(_) => open_verified_root_dir(root),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            {
                use std::os::fd::AsFd as _;
                use std::os::unix::fs::PermissionsExt as _;

                use cap_std::fs::DirBuilderExt as _;
                use cap_std::fs::OpenOptionsExt as _;

                let parent = root.parent().ok_or_else(|| {
                    CaPlaneError::UnsafePath("CA store root must have a parent directory".to_string())
                })?;
                let root_name = root.file_name().and_then(std::ffi::OsStr::to_str).ok_or_else(|| {
                    CaPlaneError::UnsafePath("CA store root must have a valid UTF-8 directory name".to_string())
                })?;
                validate_plain_filename(root_name)?;
                let parent_dir = open_verified_parent_dir(parent)?;

                let mut dir_builder = cap_std::fs::DirBuilder::new();
                dir_builder.mode(0o700);
                let tmp_name = {
                    let mut created = None;
                    for _ in 0..16 {
                        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
                        let nonce: [u8; 16] = rand::random();
                        let candidate = format!(".tmp.ca-root.{}.{seq}", hex::encode(nonce));
                        match parent_dir.create_dir_with(&candidate, &dir_builder) {
                            Ok(()) => {
                                created = Some(candidate);
                                break;
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                            Err(err) => {
                                return Err(CaPlaneError::Io(format!(
                                    "failed to create staging CA root directory: {err}"
                                )));
                            }
                        }
                    }
                    created.ok_or_else(|| {
                        CaPlaneError::Io(
                            "failed to allocate unique staging CA root directory after retries".to_string(),
                        )
                    })?
                };

                let mut open_opts = cap_std::fs::OpenOptions::new();
                open_opts.read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
                let staged_fd = match parent_dir.open_with(&tmp_name, &open_opts) {
                    Ok(fd) => fd.into_std(),
                    Err(err) => {
                        remove_temp_dir_logged(&parent_dir, &tmp_name);
                        return Err(CaPlaneError::UnsafePath(format!("failed to open staged CA root safely: {err}")));
                    }
                };
                if let Err(err) = staged_fd.set_permissions(fs::Permissions::from_mode(0o700)) {
                    drop(staged_fd);
                    remove_temp_dir_logged(&parent_dir, &tmp_name);
                    return Err(CaPlaneError::Io(format!("failed to set 0700 permissions on staged CA root: {err}")));
                }
                let fstat = match staged_fd.metadata() {
                    Ok(meta) => meta,
                    Err(err) => {
                        drop(staged_fd);
                        remove_temp_dir_logged(&parent_dir, &tmp_name);
                        return Err(CaPlaneError::Io(format!("failed to stat staged CA root: {err}")));
                    }
                };
                if !fstat.is_dir() {
                    drop(staged_fd);
                    remove_temp_dir_logged(&parent_dir, &tmp_name);
                    return Err(CaPlaneError::UnsafePath("staged CA root is not a directory".to_string()));
                }
                if let Err(err) = check_dir_private_owner(&fstat) {
                    drop(staged_fd);
                    remove_temp_dir_logged(&parent_dir, &tmp_name);
                    return Err(err);
                }
                drop(staged_fd);

                match nix::fcntl::renameat2(
                    parent_dir.as_fd(),
                    tmp_name.as_str(),
                    parent_dir.as_fd(),
                    root_name,
                    nix::fcntl::RenameFlags::RENAME_NOREPLACE,
                ) {
                    Ok(()) => {
                        let root_dir = open_verified_root_dir(root)?;
                        sync_cap_dir(&parent_dir)?;
                        Ok(root_dir)
                    }
                    Err(nix::errno::Errno::EEXIST | nix::errno::Errno::ENOTEMPTY) => {
                        remove_temp_dir_logged(&parent_dir, &tmp_name);
                        open_verified_root_dir(root)
                    }
                    Err(err) => {
                        remove_temp_dir_logged(&parent_dir, &tmp_name);
                        Err(CaPlaneError::Io(format!("failed to atomically publish CA root directory: {err}")))
                    }
                }
            }
            #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
            {
                #[cfg(unix)]
                let create_res = {
                    use std::os::unix::fs::DirBuilderExt as _;
                    fs::DirBuilder::new().mode(0o700).create(root)
                };
                #[cfg(not(unix))]
                let create_res = fs::create_dir(root);
                match create_res {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        return open_verified_root_dir(root);
                    }
                    Err(err) => {
                        return Err(CaPlaneError::Io(format!("failed to create CA directory: {err}")));
                    }
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    use std::os::unix::fs::PermissionsExt as _;
                    let mut options = fs::OpenOptions::new();
                    options.read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
                    let created_fd = options.open(root).map_err(|err| {
                        CaPlaneError::UnsafePath(format!("failed to open created CA root safely: {err}"))
                    })?;
                    created_fd
                        .set_permissions(fs::Permissions::from_mode(0o700))
                        .map_err(|err| CaPlaneError::Io(format!("failed to set 0700 permissions on CA root: {err}")))?;
                }
                let root_dir = open_verified_root_dir(root)?;
                if let Some(parent) = root.parent() {
                    sync_directory(parent)?;
                }
                Ok(root_dir)
            }
        }
        Err(error) => Err(CaPlaneError::Io(format!("failed to inspect CA directory: {error}"))),
    }
}

fn open_verified_subdir(root_dir: &cap_std::fs::Dir, subdir: &str) -> Result<cap_std::fs::Dir, CaPlaneError> {
    validate_plain_filename(subdir)?;
    let lstat = root_dir.symlink_metadata(subdir).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CaPlaneError::NotFound(format!("CA store subdirectory '{subdir}' missing"))
        } else {
            CaPlaneError::Io(format!("failed to inspect CA subdirectory '{subdir}': {err}"))
        }
    })?;
    if lstat.file_type().is_symlink() || !lstat.is_dir() {
        return Err(CaPlaneError::UnsafePath(format!(
            "CA store subdirectory '{subdir}' must be a non-symlink directory"
        )));
    }
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = root_dir.open_with(subdir, &options).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CaPlaneError::NotFound(format!("CA store subdirectory '{subdir}' missing"))
        } else {
            CaPlaneError::UnsafePath(format!("failed to open CA subdirectory '{subdir}' safely: {err}"))
        }
    })?;
    let std_file = file.into_std();
    let fstat = std_file
        .metadata()
        .map_err(|err| CaPlaneError::Io(format!("failed to stat CA subdirectory '{subdir}': {err}")))?;
    if !fstat.is_dir() {
        return Err(CaPlaneError::UnsafePath(format!("CA store subdirectory '{subdir}' is not a directory")));
    }
    check_dir_private_owner(&fstat)?;
    check_same_cap_and_std_inode(&lstat, &fstat)?;
    Ok(cap_std::fs::Dir::from_std_file(std_file))
}

fn open_optional_verified_subdir(
    root_dir: &cap_std::fs::Dir,
    subdir: &str,
) -> Result<Option<cap_std::fs::Dir>, CaPlaneError> {
    validate_plain_filename(subdir)?;
    match root_dir.symlink_metadata(subdir) {
        Ok(_) => open_verified_subdir(root_dir, subdir).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CaPlaneError::Io(format!("failed to inspect CA subdirectory '{subdir}': {error}"))),
    }
}

fn ensure_verified_subdir(root_dir: &cap_std::fs::Dir, subdir: &str) -> Result<cap_std::fs::Dir, CaPlaneError> {
    validate_plain_filename(subdir)?;
    match root_dir.symlink_metadata(subdir) {
        Ok(_) => open_verified_subdir(root_dir, subdir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(unix)]
            let create_res = {
                use cap_std::fs::DirBuilderExt as _;
                let mut builder = cap_std::fs::DirBuilder::new();
                builder.mode(0o700);
                root_dir.create_dir_with(subdir, &builder)
            };
            #[cfg(not(unix))]
            let create_res = root_dir.create_dir(subdir);
            match create_res {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    return open_verified_subdir(root_dir, subdir);
                }
                Err(err) => {
                    return Err(CaPlaneError::Io(format!("failed to create CA subdirectory '{subdir}': {err}")));
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                use cap_std::fs::OpenOptionsExt as _;
                let mut options = cap_std::fs::OpenOptions::new();
                options.read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK);
                let created_fd = root_dir
                    .open_with(subdir, &options)
                    .map_err(|err| {
                        CaPlaneError::UnsafePath(format!("failed to open created CA subdirectory '{subdir}': {err}"))
                    })?
                    .into_std();
                created_fd
                    .set_permissions(fs::Permissions::from_mode(0o700))
                    .map_err(|err| CaPlaneError::Io(format!("failed to set 0700 permissions on '{subdir}': {err}")))?;
            }
            let verified = open_verified_subdir(root_dir, subdir)?;
            sync_cap_dir(root_dir)?;
            Ok(verified)
        }
        Err(error) => Err(CaPlaneError::Io(format!("failed to inspect CA subdirectory '{subdir}': {error}"))),
    }
}

fn validate_plain_filename(name: &str) -> Result<(), CaPlaneError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.bytes().any(|byte| byte == 0 || byte.is_ascii_control())
    {
        return Err(CaPlaneError::UnsafePath("invalid CA store filename".to_string()));
    }
    Ok(())
}

fn open_private_file_read_in_dir(dir: &cap_std::fs::Dir, filename: &str) -> Result<fs::File, CaPlaneError> {
    validate_plain_filename(filename)?;
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = dir.open_with(filename, &options).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CaPlaneError::NotFound("CA object file not found".to_string())
        } else {
            CaPlaneError::UnsafePath(format!("failed to open CA file safely: {err}"))
        }
    })?;
    let std_file = file.into_std();
    let meta = std_file.metadata().map_err(|err| CaPlaneError::Io(format!("failed to stat CA file: {err}")))?;
    if !meta.is_file() {
        return Err(CaPlaneError::UnsafePath("CA object path is not a regular file".to_string()));
    }
    check_file_private_owner(&meta)?;
    Ok(std_file)
}

fn read_private_file_bounded_in_dir(
    dir: &cap_std::fs::Dir,
    filename: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, CaPlaneError> {
    let file = open_private_file_read_in_dir(dir, filename)?;
    let meta = file.metadata().map_err(|err| CaPlaneError::Io(format!("failed to stat CA file: {err}")))?;
    let max_u64 = usize_to_u64_exact(max_bytes);
    if meta.len() > max_u64 {
        return Err(CaPlaneError::LimitExceeded(format!(
            "CA file size {} exceeds limit of {max_bytes} bytes",
            meta.len()
        )));
    }
    let initial_cap = usize::try_from(meta.len())
        .map_err(|_| CaPlaneError::LimitExceeded(format!("CA file size {} exceeds usize", meta.len())))?;
    let mut bytes = Vec::with_capacity(initial_cap);
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| CaPlaneError::Io(format!("failed to read CA file: {err}")))?;
    if bytes.len() > max_bytes {
        return Err(CaPlaneError::LimitExceeded(format!("CA file exceeded limit of {max_bytes} bytes")));
    }
    Ok(bytes)
}

fn stage_private_temp_file_in_dir(
    dir: &cap_std::fs::Dir,
    filename: &str,
    bytes: &[u8],
) -> Result<String, CaPlaneError> {
    validate_plain_filename(filename)?;
    let dir_meta = dir
        .dir_metadata()
        .map_err(|err| CaPlaneError::Io(format!("failed to stat CA directory before write: {err}")))?;
    check_cap_dir_private_owner(&dir_meta)?;

    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }

    let (tmp_name, mut file) = {
        let mut created = None;
        for _ in 0..16 {
            let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nonce: [u8; 16] = rand::random();
            let candidate = format!(".tmp.{}.{seq}.{filename}", hex::encode(nonce));
            match dir.open_with(&candidate, &options) {
                Ok(file) => {
                    created = Some((candidate, file.into_std()));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(CaPlaneError::Io(format!("failed to stage private CA file: {err}")));
                }
            }
        }
        created
            .ok_or_else(|| CaPlaneError::Io("failed to allocate unique temporary CA file after retries".to_string()))?
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(err) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
            drop(file);
            remove_temp_file_logged(dir, &tmp_name);
            return Err(CaPlaneError::Io(format!("failed to set 0600 permissions: {err}")));
        }
    }
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        remove_temp_file_logged(dir, &tmp_name);
        return Err(CaPlaneError::Io(format!("failed to write staged CA file: {err}")));
    }
    Ok(tmp_name)
}

fn write_private_file_atomic_in_dir(dir: &cap_std::fs::Dir, filename: &str, bytes: &[u8]) -> Result<(), CaPlaneError> {
    let tmp_name = stage_private_temp_file_in_dir(dir, filename, bytes)?;
    if let Err(err) = dir.rename(&tmp_name, dir, filename) {
        remove_temp_file_logged(dir, &tmp_name);
        return Err(CaPlaneError::Io(format!("failed to atomically commit CA file: {err}")));
    }
    sync_cap_dir(dir)
}

fn write_private_file_create_new_in_dir_with_sync<F>(
    dir: &cap_std::fs::Dir,
    filename: &str,
    bytes: &[u8],
    sync_dir: F,
) -> Result<bool, CaPlaneError>
where
    F: FnOnce(&cap_std::fs::Dir) -> Result<(), CaPlaneError>,
{
    let tmp_name = stage_private_temp_file_in_dir(dir, filename, bytes)?;
    let link_res = dir.hard_link(&tmp_name, dir, filename);
    remove_temp_file_logged(dir, &tmp_name);
    match link_res {
        Ok(()) => {
            if let Err(err) = sync_dir(dir) {
                remove_temp_file_logged(dir, filename);
                return Err(err);
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            sync_dir(dir)?;
            Ok(false)
        }
        Err(err) => Err(CaPlaneError::Io(format!("failed to atomically link CA file: {err}"))),
    }
}

fn write_private_file_create_new_in_dir(
    dir: &cap_std::fs::Dir,
    filename: &str,
    bytes: &[u8],
) -> Result<bool, CaPlaneError> {
    write_private_file_create_new_in_dir_with_sync(dir, filename, bytes, sync_cap_dir)
}

struct StepCacheLockGuard {
    file: fs::File,
}

impl Drop for StepCacheLockGuard {
    fn drop(&mut self) {
        if let Err(err) = self.file.unlock() {
            tracing::warn!(%err, "failed to unlock CA step cache lockfile on drop");
        }
    }
}

fn acquire_step_cache_lock(root_dir: &cap_std::fs::Dir) -> Result<StepCacheLockGuard, CaPlaneError> {
    let dir_meta = root_dir
        .dir_metadata()
        .map_err(|err| CaPlaneError::Io(format!("failed to stat CA store root before locking: {err}")))?;
    check_cap_dir_private_owner(&dir_meta)?;

    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = root_dir
        .open_with(STEP_CACHE_LOCK_FILENAME, &options)
        .map_err(|err| CaPlaneError::UnsafePath(format!("failed to open CA step cache lockfile safely: {err}")))?
        .into_std();
    let lstat = root_dir
        .symlink_metadata(STEP_CACHE_LOCK_FILENAME)
        .map_err(|err| CaPlaneError::Io(format!("failed to inspect CA step cache lockfile: {err}")))?;
    if lstat.file_type().is_symlink() || !lstat.is_file() {
        return Err(CaPlaneError::UnsafePath("CA step cache lockfile must be a non-symlink regular file".to_string()));
    }
    let meta = file
        .metadata()
        .map_err(|err| CaPlaneError::Io(format!("failed to stat CA step cache lockfile: {err}")))?;
    if !meta.is_file() {
        return Err(CaPlaneError::UnsafePath("CA step cache lockfile is not a regular file".to_string()));
    }
    check_file_private_owner(&meta)?;
    check_same_cap_and_std_inode(&lstat, &meta)?;
    loop {
        match file.lock() {
            Ok(()) => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(CaPlaneError::Io(format!("failed to lock CA step cache lockfile: {err}")));
            }
        }
    }
    Ok(StepCacheLockGuard { file })
}

// ---------------------------------------------------------------------------
// LatticeCaBaoStore implementation
// ---------------------------------------------------------------------------

fn serialize_manifest_bounded(manifest: &CaBlobManifest) -> Result<Vec<u8>, CaPlaneError> {
    if manifest.chunk_hashes.len() > MAX_MANIFEST_CHUNKS || manifest.chunk_content_hashes.len() > MAX_MANIFEST_CHUNKS {
        return Err(CaPlaneError::LimitExceeded(format!(
            "CA manifest exceeds maximum chunk count of {MAX_MANIFEST_CHUNKS} for {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    let bytes = serde_json::to_vec(manifest)
        .map_err(|err| CaPlaneError::Encoding(format!("failed to serialize CA manifest: {err}")))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(CaPlaneError::LimitExceeded(format!(
            "CA manifest serialized size {} exceeds limit of {MAX_MANIFEST_BYTES} bytes",
            bytes.len()
        )));
    }
    Ok(bytes)
}

fn serialize_step_entry_bounded(entry: &CaStepCacheEntry) -> Result<Vec<u8>, CaPlaneError> {
    if entry.output_artifact_roots.len() > MAX_STEP_ENTRY_BYTES / 64 {
        return Err(CaPlaneError::LimitExceeded(format!(
            "CA step cache entry exceeds maximum artifact root count for {MAX_STEP_ENTRY_BYTES} bytes"
        )));
    }
    let bytes = serde_json::to_vec(entry)
        .map_err(|err| CaPlaneError::Encoding(format!("failed to serialize step cache entry: {err}")))?;
    if bytes.len() > MAX_STEP_ENTRY_BYTES {
        return Err(CaPlaneError::LimitExceeded(format!(
            "CA step cache entry serialized size {} exceeds limit of {MAX_STEP_ENTRY_BYTES} bytes",
            bytes.len()
        )));
    }
    Ok(bytes)
}

impl LatticeCaBaoStore {
    /// Open or create a private `0700` content-addressed 16 KiB Bao store at `root`.
    pub fn open_or_create(root: impl AsRef<Path>) -> Result<Self, CaPlaneError> {
        let root_path = root.as_ref();
        let root_dir = ensure_verified_root_dir(root_path)?;
        let _ = ensure_verified_subdir(&root_dir, CHUNKS_DIR_NAME)?;
        let _ = ensure_verified_subdir(&root_dir, MANIFESTS_DIR_NAME)?;
        let _ = ensure_verified_subdir(&root_dir, STEP_CACHE_DIR_NAME)?;
        Ok(Self {
            root: root_path.to_path_buf(),
        })
    }

    /// Open an existing private `0700` content-addressed 16 KiB Bao store fail-closed.
    pub fn open_existing(root: impl AsRef<Path>) -> Result<Self, CaPlaneError> {
        let root_path = root.as_ref();
        let root_dir = open_verified_root_dir(root_path)?;
        let _ = open_verified_subdir(&root_dir, CHUNKS_DIR_NAME)?;
        let _ = open_verified_subdir(&root_dir, MANIFESTS_DIR_NAME)?;
        let _ = open_optional_verified_subdir(&root_dir, STEP_CACHE_DIR_NAME)?;
        Ok(Self {
            root: root_path.to_path_buf(),
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn chunks_dir(&self) -> PathBuf {
        self.root.join(CHUNKS_DIR_NAME)
    }

    fn open_verified_chunks_dir(&self) -> Result<cap_std::fs::Dir, CaPlaneError> {
        let root_dir = open_verified_root_dir(&self.root)?;
        open_verified_subdir(&root_dir, CHUNKS_DIR_NAME)
    }

    fn open_verified_manifests_dir(&self) -> Result<cap_std::fs::Dir, CaPlaneError> {
        let root_dir = open_verified_root_dir(&self.root)?;
        open_verified_subdir(&root_dir, MANIFESTS_DIR_NAME)
    }

    fn open_optional_verified_step_cache_dir(&self) -> Result<Option<cap_std::fs::Dir>, CaPlaneError> {
        let root_dir = open_verified_root_dir(&self.root)?;
        open_optional_verified_subdir(&root_dir, STEP_CACHE_DIR_NAME)
    }

    fn ensure_verified_step_cache_dir(&self) -> Result<cap_std::fs::Dir, CaPlaneError> {
        let root_dir = open_verified_root_dir(&self.root)?;
        ensure_verified_subdir(&root_dir, STEP_CACHE_DIR_NAME)
    }

    fn lock_step_cache(&self) -> Result<StepCacheLockGuard, CaPlaneError> {
        let root_dir = open_verified_root_dir(&self.root)?;
        acquire_step_cache_lock(&root_dir)
    }

    /// Return the exact on-disk path for a deduplicated chunk keyed by `chunk_content_hash`.
    pub fn chunk_file_path(&self, chunk_content_hash: &str) -> Result<PathBuf, CaPlaneError> {
        if !is_canonical_blake3_hex(chunk_content_hash) {
            return Err(CaPlaneError::InvalidDigest("chunk_content_hash must be 64 lowercase hex chars"));
        }
        Ok(self.chunks_dir().join(format!("{chunk_content_hash}.chunk")))
    }

    fn chunk_filename(chunk_content_hash: &str) -> Result<String, CaPlaneError> {
        if !is_canonical_blake3_hex(chunk_content_hash) {
            return Err(CaPlaneError::InvalidDigest("chunk_content_hash must be 64 lowercase hex chars"));
        }
        Ok(format!("{chunk_content_hash}.chunk"))
    }

    fn manifest_filename(bao_root: &str) -> Result<String, CaPlaneError> {
        if !is_canonical_blake3_hex(bao_root) {
            return Err(CaPlaneError::InvalidDigest("bao_root must be 64 lowercase hex chars"));
        }
        Ok(format!("{bao_root}.json"))
    }

    fn write_dedup_chunk_in_dir(
        chunks_dir: &cap_std::fs::Dir,
        chunk_content_hash: &str,
        chunk_bytes: &[u8],
    ) -> Result<bool, CaPlaneError> {
        let filename = Self::chunk_filename(chunk_content_hash)?;
        if let Ok(existing) = read_private_file_bounded_in_dir(chunks_dir, &filename, BAO_CHUNK_BYTES)
            && blake3::hash(&existing).to_hex().as_str() == chunk_content_hash
        {
            return Ok(false);
        }
        write_private_file_atomic_in_dir(chunks_dir, &filename, chunk_bytes)?;
        Ok(true)
    }

    /// Store `bytes` as content-deduplicated 16 KiB chunks plus an atomic verified manifest.
    pub fn put_bytes(&self, bytes: &[u8]) -> Result<BaoBlobRef, CaPlaneError> {
        let total_bytes = u64::try_from(bytes.len())
            .map_err(|_| CaPlaneError::LimitExceeded("payload length exceeds u64".to_string()))?;
        let chunk_count = bytes.len().div_ceil(BAO_CHUNK_BYTES);
        if chunk_count > MAX_MANIFEST_CHUNKS {
            return Err(CaPlaneError::LimitExceeded(format!(
                "blob chunk count {chunk_count} exceeds manifest limit of {MAX_MANIFEST_CHUNKS}"
            )));
        }
        let mut chunk_hashes = Vec::with_capacity(chunk_count);
        let mut chunk_content_hashes = Vec::with_capacity(chunk_count);
        let mut content_hasher = blake3::Hasher::new();

        for (idx, chunk) in bytes.chunks(BAO_CHUNK_BYTES).enumerate() {
            let chunk_index = usize_to_u64_exact(idx);
            let leaf_hex = compute_bao_leaf_hash(chunk_index, chunk).to_hex().to_string();
            let content_hex = blake3::hash(chunk).to_hex().to_string();
            content_hasher.update(chunk);
            chunk_hashes.push(leaf_hex);
            chunk_content_hashes.push(content_hex);
        }

        let content_blake3 = content_hasher.finalize().to_hex().to_string();
        let bao_root_blake3 = fold_bao_root_from_chunk_hashes(&chunk_hashes, total_bytes)?;
        let manifest = CaBlobManifest {
            schema: CA_MANIFEST_SCHEMA.to_string(),
            bao_root_blake3: bao_root_blake3.clone(),
            content_blake3: content_blake3.clone(),
            total_bytes,
            chunk_bytes: BAO_CHUNK_BYTES_U32,
            chunk_hashes,
            chunk_content_hashes: chunk_content_hashes.clone(),
        };
        let manifest_bytes = serialize_manifest_bounded(&manifest)?;
        let root_dir = open_verified_root_dir(&self.root)?;
        let chunks_dir = open_verified_subdir(&root_dir, CHUNKS_DIR_NAME)?;
        let manifests_dir = open_verified_subdir(&root_dir, MANIFESTS_DIR_NAME)?;
        for (chunk, content_hex) in bytes.chunks(BAO_CHUNK_BYTES).zip(&chunk_content_hashes) {
            let _ = Self::write_dedup_chunk_in_dir(&chunks_dir, content_hex, chunk)?;
        }
        let manifest_name = Self::manifest_filename(&bao_root_blake3)?;
        write_private_file_atomic_in_dir(&manifests_dir, &manifest_name, &manifest_bytes)?;

        let blob_ref = BaoBlobRef {
            bao_root_blake3,
            content_blake3,
            total_bytes,
            chunk_bytes: BAO_CHUNK_BYTES_U32,
            iroh_blob_ticket: None,
            redaction_proof_blake3: None,
        };
        validate_bao_blob_ref(&blob_ref)?;
        Ok(blob_ref)
    }

    /// Read and structurally validate the persisted [`CaBlobManifest`] for `bao_root`.
    pub fn read_manifest(&self, bao_root: &str) -> Result<CaBlobManifest, CaPlaneError> {
        let filename = Self::manifest_filename(bao_root)?;
        let manifests_dir = self.open_verified_manifests_dir()?;
        let bytes = read_private_file_bounded_in_dir(&manifests_dir, &filename, MAX_MANIFEST_BYTES)?;
        let manifest: CaBlobManifest = serde_json::from_slice(&bytes)
            .map_err(|err| CaPlaneError::InvalidManifest(format!("failed to parse CA manifest: {err}")))?;
        validate_manifest_structure(&manifest, bao_root)?;
        Ok(manifest)
    }

    /// Verify EVERY 16 KiB chunk leaf hash, Merkle root, `content_blake3`, and `total_bytes` on
    /// disk fail-closed against `blob_ref`.
    pub fn verify_ref(&self, blob_ref: &BaoBlobRef) -> Result<(), CaPlaneError> {
        validate_bao_blob_ref(blob_ref)?;
        let manifest = self.read_manifest(&blob_ref.bao_root_blake3)?;
        if manifest.content_blake3 != blob_ref.content_blake3
            || manifest.total_bytes != blob_ref.total_bytes
            || manifest.chunk_bytes != blob_ref.chunk_bytes
        {
            return Err(CaPlaneError::VerificationFailed(
                "stored CA manifest metadata does not match BaoBlobRef".to_string(),
            ));
        }
        self.verify_manifest_chunks_on_disk(&manifest, None)?;
        Ok(())
    }

    /// Verify a bare `bao_root_blake3` digest (e.g. from a `ca://<root>` URI) on disk and return
    /// its verified [`BaoBlobRef`].
    pub fn verify_root(&self, bao_root: &str) -> Result<BaoBlobRef, CaPlaneError> {
        let manifest = self.read_manifest(bao_root)?;
        let blob_ref = BaoBlobRef {
            bao_root_blake3: manifest.bao_root_blake3.clone(),
            content_blake3: manifest.content_blake3.clone(),
            total_bytes: manifest.total_bytes,
            chunk_bytes: manifest.chunk_bytes,
            iroh_blob_ticket: None,
            redaction_proof_blake3: None,
        };
        validate_bao_blob_ref(&blob_ref)?;
        self.verify_manifest_chunks_on_disk(&manifest, None)?;
        Ok(blob_ref)
    }

    /// Read and fully verify all bytes for `bao_root`, bounded strictly by `max_bytes`.
    pub fn read_verified_bytes(&self, bao_root: &str, max_bytes: usize) -> Result<Vec<u8>, CaPlaneError> {
        let manifest = self.read_manifest(bao_root)?;
        let max_u64 = usize_to_u64_exact(max_bytes);
        if manifest.total_bytes > max_u64 {
            return Err(CaPlaneError::LimitExceeded(format!(
                "blob size {} exceeds read_verified_bytes cap of {max_bytes}",
                manifest.total_bytes
            )));
        }
        let capacity = usize::try_from(manifest.total_bytes)
            .map_err(|_| CaPlaneError::LimitExceeded(format!("blob size {} exceeds usize", manifest.total_bytes)))?;
        let mut out = Vec::with_capacity(capacity);
        self.verify_manifest_chunks_on_disk(&manifest, Some(&mut out))?;
        Ok(out)
    }

    /// Read and verify a single 16 KiB chunk alongside its `O(log N)` [`BaoInclusionProof`].
    pub fn read_verified_chunk(
        &self,
        bao_root: &str,
        chunk_index: u64,
    ) -> Result<(Vec<u8>, BaoInclusionProof), CaPlaneError> {
        let manifest = self.read_manifest(bao_root)?;
        let idx = usize::try_from(chunk_index)
            .map_err(|_| CaPlaneError::InvalidProof("chunk_index exceeds usize".to_string()))?;
        let content_hash = manifest.chunk_content_hashes.get(idx).ok_or_else(|| {
            CaPlaneError::InvalidProof(format!("chunk_index {chunk_index} out of bounds for manifest"))
        })?;
        let chunks_dir = self.open_verified_chunks_dir()?;
        let chunk_name = Self::chunk_filename(content_hash)?;
        let chunk_bytes = read_private_file_bounded_in_dir(&chunks_dir, &chunk_name, BAO_CHUNK_BYTES)?;
        if blake3::hash(&chunk_bytes).to_hex().as_str() != content_hash {
            return Err(CaPlaneError::VerificationFailed(format!(
                "chunk {chunk_index} failed content digest check on disk"
            )));
        }
        let proof = build_inclusion_proof(&manifest.chunk_hashes, manifest.total_bytes, idx)?;
        verify_inclusion_proof(&proof, &chunk_bytes)?;
        Ok((chunk_bytes, proof))
    }

    /// List all chunk content digests currently stored in the local deduplicated chunk pool.
    pub fn list_chunk_hashes(&self) -> Result<BTreeSet<String>, CaPlaneError> {
        let chunks_dir = self.open_verified_chunks_dir()?;
        let mut hashes = BTreeSet::new();
        let entries =
            chunks_dir.entries().map_err(|err| CaPlaneError::Io(format!("failed to read chunks dir: {err}")))?;
        for entry in entries {
            let entry = entry.map_err(|err| CaPlaneError::Io(format!("failed to read chunk dir entry: {err}")))?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if let Some(stem) = name_str.strip_suffix(".chunk")
                && is_canonical_blake3_hex(stem)
            {
                hashes.insert(stem.to_string());
            }
        }
        Ok(hashes)
    }

    fn verify_manifest_chunks_on_disk(
        &self,
        manifest: &CaBlobManifest,
        mut collector: Option<&mut Vec<u8>>,
    ) -> Result<(), CaPlaneError> {
        let chunks_dir = self.open_verified_chunks_dir()?;
        let chunk_count = expected_chunk_count(manifest.total_bytes);
        let mut recomputed_leaves = Vec::with_capacity(manifest.chunk_hashes.len());
        let mut content_hasher = blake3::Hasher::new();
        let mut observed_bytes: u64 = 0;

        for (idx, (expected_leaf, content_hash)) in
            manifest.chunk_hashes.iter().zip(&manifest.chunk_content_hashes).enumerate()
        {
            let chunk_index = usize_to_u64_exact(idx);
            let target = ChunkTarget {
                total_bytes: manifest.total_bytes,
                chunk_index,
            };
            let expected_len = expected_chunk_len(target, chunk_count)?;
            let chunk_name = Self::chunk_filename(content_hash)?;
            let chunk_bytes = read_private_file_bounded_in_dir(&chunks_dir, &chunk_name, BAO_CHUNK_BYTES)?;
            if chunk_bytes.len() != expected_len {
                return Err(CaPlaneError::VerificationFailed(format!(
                    "chunk {chunk_index} byte length mismatch on disk"
                )));
            }
            if blake3::hash(&chunk_bytes).to_hex().as_str() != content_hash {
                return Err(CaPlaneError::VerificationFailed(format!(
                    "chunk {chunk_index} content hash mismatch on disk"
                )));
            }
            let actual_leaf = compute_bao_leaf_hash(chunk_index, &chunk_bytes).to_hex().to_string();
            if actual_leaf != *expected_leaf {
                return Err(CaPlaneError::VerificationFailed(format!(
                    "chunk {chunk_index} failed ca-bao.16k.v1 leaf hash verification"
                )));
            }
            content_hasher.update(&chunk_bytes);
            observed_bytes = observed_bytes.saturating_add(usize_to_u64_exact(chunk_bytes.len()));
            if let Some(buf) = collector.as_deref_mut() {
                buf.extend_from_slice(&chunk_bytes);
            }
            recomputed_leaves.push(actual_leaf);
        }

        if observed_bytes != manifest.total_bytes {
            return Err(CaPlaneError::VerificationFailed("reconstructed byte length mismatch".to_string()));
        }
        if content_hasher.finalize().to_hex().as_str() != manifest.content_blake3 {
            return Err(CaPlaneError::VerificationFailed("reconstructed content_blake3 mismatch".to_string()));
        }
        let folded_root = fold_bao_root_from_chunk_hashes(&recomputed_leaves, manifest.total_bytes)?;
        if folded_root != manifest.bao_root_blake3 {
            return Err(CaPlaneError::VerificationFailed("folded ca-bao.16k.v1 Merkle root mismatch".to_string()));
        }
        Ok(())
    }
}

fn validate_manifest_structure(manifest: &CaBlobManifest, expected_bao_root: &str) -> Result<(), CaPlaneError> {
    if manifest.schema != CA_MANIFEST_SCHEMA {
        return Err(CaPlaneError::InvalidManifest(format!("unexpected manifest schema '{}'", manifest.schema)));
    }
    if manifest.bao_root_blake3 != expected_bao_root || !is_canonical_blake3_hex(&manifest.bao_root_blake3) {
        return Err(CaPlaneError::InvalidManifest("manifest bao_root_blake3 mismatch".to_string()));
    }
    if !is_canonical_blake3_hex(&manifest.content_blake3) {
        return Err(CaPlaneError::InvalidManifest(
            "manifest content_blake3 must be 64 lowercase hex chars".to_string(),
        ));
    }
    if manifest.chunk_bytes != BAO_CHUNK_BYTES_U32 {
        return Err(CaPlaneError::InvalidManifest(format!("manifest chunk_bytes must equal {BAO_CHUNK_BYTES_U32}")));
    }
    if manifest.total_bytes == 0 && manifest.content_blake3 != EMPTY_CONTENT_BLAKE3 {
        return Err(CaPlaneError::InvalidManifest("empty manifest content_blake3 must equal BLAKE3(\"\")".to_string()));
    }
    if manifest.chunk_hashes.len() > MAX_MANIFEST_CHUNKS || manifest.chunk_content_hashes.len() > MAX_MANIFEST_CHUNKS {
        return Err(CaPlaneError::LimitExceeded(format!(
            "CA manifest exceeds maximum chunk count of {MAX_MANIFEST_CHUNKS}"
        )));
    }
    if manifest.chunk_hashes.len() != manifest.chunk_content_hashes.len() {
        return Err(CaPlaneError::InvalidManifest(
            "manifest chunk_hashes and chunk_content_hashes lengths differ".to_string(),
        ));
    }
    for digest in &manifest.chunk_content_hashes {
        if !is_canonical_blake3_hex(digest) {
            return Err(CaPlaneError::InvalidManifest("manifest chunk_content_hash must be 64 hex chars".to_string()));
        }
    }
    let folded = fold_bao_root_from_chunk_hashes(&manifest.chunk_hashes, manifest.total_bytes)?;
    if folded != manifest.bao_root_blake3 {
        return Err(CaPlaneError::VerificationFailed(
            "manifest chunk_hashes do not fold to bao_root_blake3".to_string(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Verified Cross-Machine CaStepCache
// ---------------------------------------------------------------------------

impl CaStepCache {
    #[must_use]
    pub fn new(store: LatticeCaBaoStore) -> Self {
        Self { store }
    }

    #[must_use]
    pub fn store(&self) -> &LatticeCaBaoStore {
        &self.store
    }

    fn step_entry_filename(step_key: &str) -> Result<String, CaPlaneError> {
        if !is_canonical_blake3_hex(step_key) {
            return Err(CaPlaneError::InvalidDigest("step_key must be 64 lowercase hex chars"));
        }
        Ok(format!("{step_key}.json"))
    }

    fn validate_step_entry_digests(entry: &CaStepCacheEntry) -> Result<(), CaPlaneError> {
        if !is_canonical_blake3_hex(&entry.step_key) {
            return Err(CaPlaneError::InvalidDigest("step_key must be 64 lowercase hex chars"));
        }
        if !is_canonical_blake3_hex(&entry.output_json_bao_root) {
            return Err(CaPlaneError::InvalidDigest("output_json_bao_root must be 64 lowercase hex chars"));
        }
        for root in &entry.output_artifact_roots {
            if !is_canonical_blake3_hex(root) {
                return Err(CaPlaneError::InvalidDigest(
                    "output_artifact_roots entries must be 64 lowercase hex chars",
                ));
            }
        }
        Ok(())
    }

    fn check_non_conflicting_existing_entry(&self, entry: &CaStepCacheEntry) -> Result<bool, CaPlaneError> {
        let Some(existing) = self.get_verified_entry(&entry.step_key)? else {
            return Ok(false);
        };
        if existing.output_json_bao_root != entry.output_json_bao_root
            || existing.output_artifact_roots != entry.output_artifact_roots
        {
            return Err(CaPlaneError::VerificationFailed(format!(
                "refusing to overwrite existing step_cache entry '{}' with conflicting output roots",
                entry.step_key
            )));
        }
        Ok(true)
    }

    fn verify_concurrent_existing_entry(&self, entry: &CaStepCacheEntry) -> Result<(), CaPlaneError> {
        let Some(existing) = self.get_verified_entry(&entry.step_key)? else {
            return Err(CaPlaneError::VerificationFailed(format!(
                "step_cache entry '{}' disappeared concurrently during verification",
                entry.step_key
            )));
        };
        if existing.output_json_bao_root != entry.output_json_bao_root
            || existing.output_artifact_roots != entry.output_artifact_roots
        {
            return Err(CaPlaneError::VerificationFailed(format!(
                "refusing to overwrite existing step_cache entry '{}' with conflicting output roots",
                entry.step_key
            )));
        }
        Ok(())
    }

    /// Persist a step-cache entry after verifying every referenced output blob and embedded CA
    /// reference in the local store, refusing to overwrite an existing key with conflicting roots.
    pub fn put_entry(&self, entry: &CaStepCacheEntry) -> Result<(), CaPlaneError> {
        Self::validate_step_entry_digests(entry)?;
        let bytes = serialize_step_entry_bounded(entry)?;
        let output_bytes = self.store.read_verified_bytes(&entry.output_json_bao_root, MAX_BUNDLE_TOTAL_BYTES)?;
        let output_value: serde_json::Value = serde_json::from_slice(&output_bytes)
            .map_err(|err| CaPlaneError::Encoding(format!("step cache output is not valid JSON: {err}")))?;
        let _ = verify_json_ca_refs(&self.store, &output_value)?;
        let mut verified_artifacts = BTreeSet::from([entry.output_json_bao_root.as_str()]);
        for root in &entry.output_artifact_roots {
            if verified_artifacts.insert(root.as_str()) {
                let _ = self.store.verify_root(root)?;
            }
        }
        let _lock = self.store.lock_step_cache()?;
        if self.check_non_conflicting_existing_entry(entry)? {
            return Ok(());
        }
        let step_cache_dir = self.store.ensure_verified_step_cache_dir()?;
        let filename = Self::step_entry_filename(&entry.step_key)?;
        if !write_private_file_create_new_in_dir(&step_cache_dir, &filename, &bytes)? {
            self.verify_concurrent_existing_entry(entry)?;
        }
        Ok(())
    }

    /// Store a step's structured JSON output into the CA store and record its verified cache entry.
    pub fn record_step_output(
        &self,
        input: &CaStepKeyInput,
        output_json: &serde_json::Value,
        output_artifact_roots: Vec<String>,
        recorded_at_unix_secs: u64,
    ) -> Result<CaStepCacheEntry, CaPlaneError> {
        let step_key = compute_step_key(input)?;
        let provisional = CaStepCacheEntry {
            step_key: step_key.clone(),
            output_json_bao_root: "0".repeat(64),
            output_artifact_roots: output_artifact_roots.clone(),
            recorded_at_unix_secs,
        };
        Self::validate_step_entry_digests(&provisional)?;
        let _ = serialize_step_entry_bounded(&provisional)?;
        let _ = verify_json_ca_refs(&self.store, output_json)?;
        let encoded_output = serde_json::to_vec(output_json)
            .map_err(|err| CaPlaneError::Encoding(format!("failed to encode step output JSON: {err}")))?;
        let output_ref = self.store.put_bytes(&encoded_output)?;
        let entry = CaStepCacheEntry {
            step_key,
            output_json_bao_root: output_ref.bao_root_blake3,
            output_artifact_roots,
            recorded_at_unix_secs,
        };
        self.put_entry(&entry)?;
        Ok(entry)
    }

    /// Look up `step_key` and cryptographically verify its output JSON and artifact blobs on disk.
    pub fn get_verified_entry(&self, step_key: &str) -> Result<Option<CaStepCacheEntry>, CaPlaneError> {
        let filename = Self::step_entry_filename(step_key)?;
        let Some(step_cache_dir) = self.store.open_optional_verified_step_cache_dir()? else {
            return Ok(None);
        };
        let bytes = match read_private_file_bounded_in_dir(&step_cache_dir, &filename, MAX_STEP_ENTRY_BYTES) {
            Ok(bytes) => bytes,
            Err(CaPlaneError::NotFound(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        let entry: CaStepCacheEntry = serde_json::from_slice(&bytes)
            .map_err(|err| CaPlaneError::InvalidBundle(format!("malformed step cache entry: {err}")))?;
        Self::validate_step_entry_digests(&entry)?;
        let _ = serialize_step_entry_bounded(&entry)?;
        if entry.step_key != step_key {
            return Err(CaPlaneError::VerificationFailed("step_cache entry key mismatch".to_string()));
        }
        let _ = self.store.verify_root(&entry.output_json_bao_root)?;
        let mut verified = BTreeSet::from([entry.output_json_bao_root.as_str()]);
        for root in &entry.output_artifact_roots {
            if verified.insert(root.as_str()) {
                let _ = self.store.verify_root(root)?;
            }
        }
        Ok(Some(entry))
    }

    /// Look up `step_key`, verify all referenced blobs, and decode the verified output JSON.
    pub fn get_verified_output_json(
        &self,
        step_key: &str,
        max_bytes: usize,
    ) -> Result<Option<(CaStepCacheEntry, serde_json::Value)>, CaPlaneError> {
        let Some(entry) = self.get_verified_entry(step_key)? else {
            return Ok(None);
        };
        let output_bytes = self.store.read_verified_bytes(&entry.output_json_bao_root, max_bytes)?;
        let output_value: serde_json::Value = serde_json::from_slice(&output_bytes)
            .map_err(|err| CaPlaneError::Encoding(format!("cached step output is not valid JSON: {err}")))?;
        let _ = verify_json_ca_refs(&self.store, &output_value)?;
        Ok(Some((entry, output_value)))
    }

    /// Export a signed portable delta [`VerifiedCacheBundle`] containing the requested step
    /// entries, their manifests, and ONLY the 16 KiB chunks not already present in `have_chunks`.
    pub fn export_cache_bundle(
        &self,
        step_keys: &[String],
        have_chunks: &BTreeSet<String>,
        signing_key: &HostSigningKey,
    ) -> Result<VerifiedCacheBundle, CaPlaneError> {
        if step_keys.len() > MAX_BUNDLE_ENTRIES {
            return Err(CaPlaneError::LimitExceeded("cache bundle exceeds maximum entry count".to_string()));
        }
        let mut entries = Vec::with_capacity(step_keys.len());
        let mut seen_keys = BTreeSet::new();
        let mut required_roots = BTreeSet::new();
        for step_key in step_keys {
            if !seen_keys.insert(step_key.as_str()) {
                return Err(CaPlaneError::InvalidBundle(format!(
                    "duplicate step_key '{step_key}' in cache bundle export"
                )));
            }
            let (entry, output_value) = self
                .get_verified_output_json(step_key, MAX_BUNDLE_TOTAL_BYTES)?
                .ok_or_else(|| CaPlaneError::NotFound(format!("step cache key '{step_key}' not found")))?;
            required_roots.insert(entry.output_json_bao_root.clone());
            for artifact_root in &entry.output_artifact_roots {
                required_roots.insert(artifact_root.clone());
            }
            for ca_ref in extract_ca_refs(&output_value)? {
                match ca_ref {
                    CaJsonRef::BlobRef(blob_ref) => {
                        required_roots.insert(blob_ref.bao_root_blake3);
                    }
                    CaJsonRef::UriRoot(root) => {
                        required_roots.insert(root);
                    }
                }
            }
            entries.push(entry);
        }
        if required_roots.len() > MAX_BUNDLE_MANIFESTS {
            return Err(CaPlaneError::LimitExceeded("cache bundle exceeds maximum manifest count".to_string()));
        }

        let chunks_dir = self.store.open_verified_chunks_dir()?;
        let mut manifests = BTreeMap::new();
        let mut chunks = BTreeMap::new();
        let mut total_chunk_bytes: usize = 0;
        for root in required_roots {
            let manifest = self.store.read_manifest(&root)?;
            for content_hash in &manifest.chunk_content_hashes {
                if have_chunks.contains(content_hash) || chunks.contains_key(content_hash) {
                    continue;
                }
                if chunks.len() >= MAX_BUNDLE_CHUNKS {
                    return Err(CaPlaneError::LimitExceeded("cache bundle exceeds maximum chunk count".to_string()));
                }
                let chunk_name = LatticeCaBaoStore::chunk_filename(content_hash)?;
                let chunk_bytes = read_private_file_bounded_in_dir(&chunks_dir, &chunk_name, BAO_CHUNK_BYTES)?;
                if blake3::hash(&chunk_bytes).to_hex().as_str() != content_hash {
                    return Err(CaPlaneError::VerificationFailed(
                        "local chunk failed verification during bundle export".to_string(),
                    ));
                }
                total_chunk_bytes = total_chunk_bytes.checked_add(chunk_bytes.len()).ok_or_else(|| {
                    CaPlaneError::LimitExceeded("cache bundle total chunk bytes overflow".to_string())
                })?;
                if total_chunk_bytes > MAX_BUNDLE_TOTAL_BYTES {
                    return Err(CaPlaneError::LimitExceeded(format!(
                        "cache bundle decoded chunks exceed limit of {MAX_BUNDLE_TOTAL_BYTES} bytes"
                    )));
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(&chunk_bytes);
                chunks.insert(content_hash.clone(), encoded);
            }
            manifests.insert(root, manifest);
        }

        let mut bundle = VerifiedCacheBundle {
            schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
            entries,
            manifests,
            chunks,
            signature: CaCacheBundleSignature {
                schema: CA_CACHE_BUNDLE_SIGNATURE_SCHEMA.to_string(),
                bundle_blake3: String::new(),
                signature_alg: CA_CACHE_BUNDLE_SIGNATURE_ALG.to_string(),
                signer_pubkey_hex: String::new(),
                ed25519_signature_hex: String::new(),
            },
        };
        sign_cache_bundle(&mut bundle, signing_key)?;
        Ok(bundle)
    }

    /// Verify an authenticated, cryptographically self-consistent cache bundle and admit its
    /// objects into the local store. `trusted_pubkeys_hex` must be non-empty and contain the
    /// producer's 64-char lowercase hex Ed25519 public key.
    pub fn import_verified_cache_bundle(
        &self,
        bundle: &VerifiedCacheBundle,
        trusted_pubkeys_hex: &[String],
    ) -> Result<CacheImportReport, CaPlaneError> {
        verify_cache_bundle_signature(bundle, trusted_pubkeys_hex)?;
        let decoded_chunks = decode_and_verify_bundle_chunks(bundle)?;
        let existing_step_keys = verify_bundle_entries_and_closure(self, bundle, &decoded_chunks)?;

        let mut manifest_bytes = BTreeMap::new();
        for (bao_root, manifest) in &bundle.manifests {
            manifest_bytes.insert(bao_root.clone(), serialize_manifest_bounded(manifest)?);
        }
        let mut entry_commits = BTreeMap::new();
        for entry in &bundle.entries {
            entry_commits.insert(entry.step_key.clone(), (entry, serialize_step_entry_bounded(entry)?));
        }

        let root_dir = open_verified_root_dir(&self.store.root)?;
        let chunks_dir = open_verified_subdir(&root_dir, CHUNKS_DIR_NAME)?;
        let manifests_dir = open_verified_subdir(&root_dir, MANIFESTS_DIR_NAME)?;
        let step_cache_dir = ensure_verified_subdir(&root_dir, STEP_CACHE_DIR_NAME)?;

        let mut chunks_imported: usize = 0;
        let mut chunks_reused: usize = 0;
        for (content_hash, chunk_bytes) in &decoded_chunks {
            if LatticeCaBaoStore::write_dedup_chunk_in_dir(&chunks_dir, content_hash, chunk_bytes)? {
                chunks_imported = chunks_imported.saturating_add(1);
            } else {
                chunks_reused = chunks_reused.saturating_add(1);
            }
        }
        for (bao_root, bytes) in &manifest_bytes {
            let manifest_name = LatticeCaBaoStore::manifest_filename(bao_root)?;
            write_private_file_atomic_in_dir(&manifests_dir, &manifest_name, bytes)?;
        }
        commit_step_cache_entries_with_rollback(self, &step_cache_dir, &entry_commits, &existing_step_keys)?;
        Ok(CacheImportReport {
            entries_imported: bundle.entries.len(),
            manifests_imported: bundle.manifests.len(),
            chunks_imported,
            chunks_reused,
        })
    }
}

fn commit_step_cache_entries_with_rollback(
    cache: &CaStepCache,
    step_cache_dir: &cap_std::fs::Dir,
    entry_commits: &BTreeMap<String, (&CaStepCacheEntry, Vec<u8>)>,
    existing_step_keys: &BTreeSet<String>,
) -> Result<(), CaPlaneError> {
    let _lock = cache.store.lock_step_cache()?;
    let mut newly_written: Vec<String> = Vec::with_capacity(entry_commits.len());
    let rollback = |newly_written: &[String]| {
        for created in newly_written.iter().rev() {
            remove_temp_file_logged(step_cache_dir, created);
        }
        if let Err(err) = sync_cap_dir(step_cache_dir) {
            tracing::warn!(%err, "failed to sync CA step cache dir after rollback");
        }
    };
    for (step_key, (entry, bytes)) in entry_commits {
        if existing_step_keys.contains(step_key) {
            match cache.check_non_conflicting_existing_entry(entry) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(err) => {
                    rollback(&newly_written);
                    return Err(err);
                }
            }
        }
        let filename = match CaStepCache::step_entry_filename(step_key) {
            Ok(name) => name,
            Err(err) => {
                rollback(&newly_written);
                return Err(err);
            }
        };
        match write_private_file_create_new_in_dir(step_cache_dir, &filename, bytes) {
            Ok(true) => {
                newly_written.push(filename);
            }
            Ok(false) => {
                if let Err(err) = cache.verify_concurrent_existing_entry(entry) {
                    rollback(&newly_written);
                    return Err(err);
                }
            }
            Err(err) => {
                rollback(&newly_written);
                return Err(err);
            }
        }
    }
    Ok(())
}

fn cache_bundle_blake3_with_budget(bundle: &VerifiedCacheBundle, max_bytes: usize) -> Result<String, CaPlaneError> {
    let payload = CacheBundleSigningPayload {
        schema: &bundle.schema,
        entries: &bundle.entries,
        manifests: &bundle.manifests,
        chunks: &bundle.chunks,
    };
    let mut writer = Blake3Writer::new(max_bytes);
    if let Err(err) = serde_json::to_writer(&mut writer, &payload) {
        if writer.budget_exceeded {
            return Err(CaPlaneError::LimitExceeded(format!(
                "CA cache bundle serialized payload exceeds maximum budget of {max_bytes} bytes"
            )));
        }
        return Err(CaPlaneError::Encoding(format!("failed to serialize CA cache bundle payload: {err}")));
    }
    Ok(writer.hasher.finalize().to_hex().to_string())
}

fn cache_bundle_blake3(bundle: &VerifiedCacheBundle) -> Result<String, CaPlaneError> {
    cache_bundle_blake3_with_budget(bundle, MAX_BUNDLE_SERIALIZED_BYTES)
}

fn validate_bundle_pre_hash_bounds(bundle: &VerifiedCacheBundle) -> Result<(), CaPlaneError> {
    let max_chunk_b64_len = BAO_CHUNK_BYTES.div_ceil(3).saturating_mul(4);
    let max_total_chunk_b64_len = MAX_BUNDLE_TOTAL_BYTES.div_ceil(3).saturating_mul(4);
    let mut cumulative_chunk_b64_len: usize = 0;
    for (content_hash, b64) in &bundle.chunks {
        if !is_canonical_blake3_hex(content_hash) {
            return Err(CaPlaneError::InvalidBundle("bundle chunk key must be 64 lowercase hex chars".to_string()));
        }
        if b64.len() > max_chunk_b64_len {
            return Err(CaPlaneError::LimitExceeded(format!(
                "bundle chunk base64 length {} exceeds encoded 16 KiB limit {max_chunk_b64_len}",
                b64.len()
            )));
        }
        cumulative_chunk_b64_len = cumulative_chunk_b64_len.checked_add(b64.len()).ok_or_else(|| {
            CaPlaneError::LimitExceeded("cache bundle cumulative base64 byte count overflow".to_string())
        })?;
        if cumulative_chunk_b64_len > max_total_chunk_b64_len {
            return Err(CaPlaneError::LimitExceeded(format!(
                "cache bundle cumulative base64 bytes {cumulative_chunk_b64_len} exceed limit of {max_total_chunk_b64_len}"
            )));
        }
    }

    let max_manifest_digest_budget = MAX_BUNDLE_SERIALIZED_BYTES / 64;
    let mut cumulative_digest_count: usize = 0;
    for (bao_root, manifest) in &bundle.manifests {
        if !is_canonical_blake3_hex(bao_root) {
            return Err(CaPlaneError::InvalidBundle("bundle manifest key must be 64 lowercase hex chars".to_string()));
        }
        if manifest.schema.len() > MAX_MANIFEST_SCHEMA_BYTES {
            return Err(CaPlaneError::LimitExceeded(format!(
                "bundle manifest schema length {} exceeds limit of {MAX_MANIFEST_SCHEMA_BYTES} bytes",
                manifest.schema.len()
            )));
        }
        if !is_canonical_blake3_hex(&manifest.bao_root_blake3) {
            return Err(CaPlaneError::InvalidManifest(
                "manifest bao_root_blake3 must be 64 lowercase hex chars".to_string(),
            ));
        }
        if !is_canonical_blake3_hex(&manifest.content_blake3) {
            return Err(CaPlaneError::InvalidManifest(
                "manifest content_blake3 must be 64 lowercase hex chars".to_string(),
            ));
        }
        if manifest.chunk_hashes.len() > MAX_MANIFEST_CHUNKS
            || manifest.chunk_content_hashes.len() > MAX_MANIFEST_CHUNKS
        {
            return Err(CaPlaneError::LimitExceeded(format!(
                "CA manifest exceeds maximum chunk count of {MAX_MANIFEST_CHUNKS}"
            )));
        }
        cumulative_digest_count = cumulative_digest_count
            .saturating_add(manifest.chunk_hashes.len())
            .saturating_add(manifest.chunk_content_hashes.len());
        if cumulative_digest_count > max_manifest_digest_budget {
            return Err(CaPlaneError::LimitExceeded(format!(
                "cache bundle manifest digest count exceeds serialized budget of {MAX_BUNDLE_SERIALIZED_BYTES} bytes"
            )));
        }
        for digest in &manifest.chunk_hashes {
            if !is_canonical_blake3_hex(digest) {
                return Err(CaPlaneError::InvalidDigest("chunk leaf hash must be 64 lowercase hex chars"));
            }
        }
        for digest in &manifest.chunk_content_hashes {
            if !is_canonical_blake3_hex(digest) {
                return Err(CaPlaneError::InvalidManifest(
                    "manifest chunk_content_hash must be 64 hex chars".to_string(),
                ));
            }
        }
    }

    let max_entry_artifact_roots = MAX_STEP_ENTRY_BYTES / 64;
    for entry in &bundle.entries {
        if entry.output_artifact_roots.len() > max_entry_artifact_roots {
            return Err(CaPlaneError::LimitExceeded(format!(
                "CA step cache entry exceeds maximum artifact root count for {MAX_STEP_ENTRY_BYTES} bytes"
            )));
        }
        CaStepCache::validate_step_entry_digests(entry)?;
    }

    Ok(())
}

fn cache_bundle_signature_message(bundle_blake3: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(CACHE_BUNDLE_SIGNATURE_DOMAIN.len().saturating_add(bundle_blake3.len()));
    message.extend_from_slice(CACHE_BUNDLE_SIGNATURE_DOMAIN);
    message.extend_from_slice(bundle_blake3.as_bytes());
    message
}

fn decode_lower_hex_fixed(hex_value: &str, expected_len: usize, field: &'static str) -> Result<Vec<u8>, CaPlaneError> {
    let bytes = hex_value.as_bytes();
    if bytes.len() != expected_len.saturating_mul(2)
        || !bytes.iter().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CaPlaneError::InvalidBundle(format!("{field} must be {expected_len} bytes of lowercase hex")));
    }
    hex::decode(hex_value).map_err(|_| CaPlaneError::InvalidBundle(format!("{field} is not valid hex")))
}

/// Sign `bundle` with `signing_key`, binding its canonical payload hash and signer identity.
pub fn sign_cache_bundle(bundle: &mut VerifiedCacheBundle, signing_key: &HostSigningKey) -> Result<(), CaPlaneError> {
    let bundle_blake3 = cache_bundle_blake3(bundle)?;
    let message = cache_bundle_signature_message(&bundle_blake3);
    let signature = signing_key
        .sign_bytes(&message)
        .map_err(|err| CaPlaneError::Encoding(format!("failed to sign CA cache bundle: {err}")))?;
    bundle.signature = CaCacheBundleSignature {
        schema: CA_CACHE_BUNDLE_SIGNATURE_SCHEMA.to_string(),
        bundle_blake3,
        signature_alg: CA_CACHE_BUNDLE_SIGNATURE_ALG.to_string(),
        signer_pubkey_hex: signing_key.public_key_hex(),
        ed25519_signature_hex: hex::encode(signature),
    };
    Ok(())
}

/// Verify the producer signature on `bundle` against a non-empty trusted Ed25519 key allowlist.
pub fn verify_cache_bundle_signature(
    bundle: &VerifiedCacheBundle,
    trusted_pubkeys_hex: &[String],
) -> Result<(), CaPlaneError> {
    if trusted_pubkeys_hex.is_empty() {
        return Err(CaPlaneError::VerificationFailed(
            "cache bundle import requires at least one trusted Ed25519 public key".to_string(),
        ));
    }
    if bundle.schema != CA_STEP_CACHE_BUNDLE_SCHEMA {
        return Err(CaPlaneError::InvalidBundle(format!("unexpected bundle schema '{}'", bundle.schema)));
    }
    let signature = &bundle.signature;
    if signature.schema != CA_CACHE_BUNDLE_SIGNATURE_SCHEMA || signature.signature_alg != CA_CACHE_BUNDLE_SIGNATURE_ALG
    {
        return Err(CaPlaneError::InvalidBundle("unexpected cache bundle signature schema or alg".to_string()));
    }
    if !is_canonical_blake3_hex(&signature.bundle_blake3) {
        return Err(CaPlaneError::InvalidBundle(
            "cache bundle signature bundle_blake3 must be 64 lowercase hex chars".to_string(),
        ));
    }
    if bundle.chunks.len() > MAX_BUNDLE_CHUNKS
        || bundle.manifests.len() > MAX_BUNDLE_MANIFESTS
        || bundle.entries.len() > MAX_BUNDLE_ENTRIES
    {
        return Err(CaPlaneError::LimitExceeded("cache bundle exceeds maximum object count".to_string()));
    }
    let pubkey = decode_lower_hex_fixed(&signature.signer_pubkey_hex, 32, "signer_pubkey_hex")?;
    let signature_bytes = decode_lower_hex_fixed(&signature.ed25519_signature_hex, 64, "ed25519_signature_hex")?;
    if !trusted_pubkeys_hex
        .iter()
        .any(|candidate| candidate.trim().eq_ignore_ascii_case(&signature.signer_pubkey_hex))
    {
        return Err(CaPlaneError::VerificationFailed(
            "cache bundle signer is not in the trusted public key allowlist".to_string(),
        ));
    }
    let message = cache_bundle_signature_message(&signature.bundle_blake3);
    let verified =
        basalt::ucan::verified::verify_ed25519_signature(&pubkey, &message, &signature_bytes).unwrap_or(false);
    if !verified {
        return Err(CaPlaneError::VerificationFailed("cache bundle Ed25519 signature verification failed".to_string()));
    }
    validate_bundle_pre_hash_bounds(bundle)?;
    let actual_bundle_blake3 = cache_bundle_blake3(bundle)?;
    if signature.bundle_blake3 != actual_bundle_blake3 {
        return Err(CaPlaneError::VerificationFailed(
            "cache bundle payload does not match signed bundle_blake3".to_string(),
        ));
    }
    Ok(())
}

fn decode_and_verify_bundle_chunks(bundle: &VerifiedCacheBundle) -> Result<BTreeMap<String, Vec<u8>>, CaPlaneError> {
    if bundle.schema != CA_STEP_CACHE_BUNDLE_SCHEMA {
        return Err(CaPlaneError::InvalidBundle(format!("unexpected bundle schema '{}'", bundle.schema)));
    }
    if bundle.chunks.len() > MAX_BUNDLE_CHUNKS
        || bundle.manifests.len() > MAX_BUNDLE_MANIFESTS
        || bundle.entries.len() > MAX_BUNDLE_ENTRIES
    {
        return Err(CaPlaneError::LimitExceeded("cache bundle exceeds maximum object count".to_string()));
    }
    let max_base64_len = BAO_CHUNK_BYTES.div_ceil(3).saturating_mul(4);
    let mut decoded = BTreeMap::new();
    let mut total_decoded_bytes: usize = 0;
    for (content_hash, b64) in &bundle.chunks {
        if !is_canonical_blake3_hex(content_hash) {
            return Err(CaPlaneError::InvalidBundle("bundle chunk key must be 64 lowercase hex chars".to_string()));
        }
        if b64.len() > max_base64_len {
            return Err(CaPlaneError::LimitExceeded(format!(
                "bundle chunk base64 length {} exceeds encoded 16 KiB limit {max_base64_len}",
                b64.len()
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|err| CaPlaneError::InvalidBundle(format!("invalid base64 chunk in bundle: {err}")))?;
        if bytes.len() > BAO_CHUNK_BYTES {
            return Err(CaPlaneError::LimitExceeded("bundle chunk exceeds 16 KiB limit".to_string()));
        }
        total_decoded_bytes = total_decoded_bytes
            .checked_add(bytes.len())
            .ok_or_else(|| CaPlaneError::LimitExceeded("cache bundle total byte count overflow".to_string()))?;
        if total_decoded_bytes > MAX_BUNDLE_TOTAL_BYTES {
            return Err(CaPlaneError::LimitExceeded(format!(
                "cache bundle decoded chunks exceed limit of {MAX_BUNDLE_TOTAL_BYTES} bytes"
            )));
        }
        if blake3::hash(&bytes).to_hex().as_str() != content_hash {
            return Err(CaPlaneError::VerificationFailed(
                "bundle chunk content digest mismatch (poisoned chunk rejected)".to_string(),
            ));
        }
        decoded.insert(content_hash.clone(), bytes);
    }
    Ok(decoded)
}

fn verify_bundle_manifest_with_collector(
    chunks_dir: &cap_std::fs::Dir,
    bao_root: &str,
    manifest: &CaBlobManifest,
    bundle_chunks: &BTreeMap<String, Vec<u8>>,
    mut collector: Option<(&mut Vec<u8>, usize)>,
) -> Result<(), CaPlaneError> {
    let _ = serialize_manifest_bounded(manifest)?;
    validate_manifest_structure(manifest, bao_root)?;
    if let Some((_, max_bytes)) = collector.as_ref() {
        let max_u64 = usize_to_u64_exact(*max_bytes);
        if manifest.total_bytes > max_u64 {
            return Err(CaPlaneError::LimitExceeded(format!(
                "bundle blob size {} exceeds limit of {max_bytes} bytes",
                manifest.total_bytes
            )));
        }
    }
    let chunk_count = expected_chunk_count(manifest.total_bytes);
    let mut content_hasher = blake3::Hasher::new();
    let mut observed_bytes: u64 = 0;

    for (idx, (expected_leaf, content_hash)) in
        manifest.chunk_hashes.iter().zip(&manifest.chunk_content_hashes).enumerate()
    {
        let chunk_index = usize_to_u64_exact(idx);
        let target = ChunkTarget {
            total_bytes: manifest.total_bytes,
            chunk_index,
        };
        let expected_len = expected_chunk_len(target, chunk_count)?;
        let local_bytes;
        let chunk_slice: &[u8] = if let Some(bytes) = bundle_chunks.get(content_hash) {
            bytes.as_slice()
        } else {
            let chunk_name = LatticeCaBaoStore::chunk_filename(content_hash)?;
            local_bytes = read_private_file_bounded_in_dir(chunks_dir, &chunk_name, BAO_CHUNK_BYTES)?;
            if blake3::hash(&local_bytes).to_hex().as_str() != content_hash {
                return Err(CaPlaneError::VerificationFailed(
                    "local reusable chunk failed digest check during bundle import".to_string(),
                ));
            }
            local_bytes.as_slice()
        };
        if chunk_slice.len() != expected_len {
            return Err(CaPlaneError::VerificationFailed(format!("bundle chunk {chunk_index} byte length mismatch")));
        }
        let actual_leaf = compute_bao_leaf_hash(chunk_index, chunk_slice).to_hex().to_string();
        if actual_leaf != *expected_leaf {
            return Err(CaPlaneError::VerificationFailed(format!(
                "bundle chunk {chunk_index} failed ca-bao.16k.v1 leaf hash verification"
            )));
        }
        content_hasher.update(chunk_slice);
        observed_bytes = observed_bytes.saturating_add(usize_to_u64_exact(chunk_slice.len()));
        if let Some((buf, _)) = collector.as_mut() {
            buf.extend_from_slice(chunk_slice);
        }
    }

    if observed_bytes != manifest.total_bytes {
        return Err(CaPlaneError::VerificationFailed("bundle manifest total_bytes mismatch".to_string()));
    }
    if content_hasher.finalize().to_hex().as_str() != manifest.content_blake3 {
        return Err(CaPlaneError::VerificationFailed("bundle manifest content_blake3 mismatch".to_string()));
    }
    Ok(())
}

fn verify_bundle_closure(
    bundle: &VerifiedCacheBundle,
    referenced_roots: &BTreeSet<String>,
) -> Result<(), CaPlaneError> {
    for root in bundle.manifests.keys() {
        if !referenced_roots.contains(root.as_str()) {
            return Err(CaPlaneError::InvalidBundle(format!("cache bundle contains unreferenced manifest '{root}'")));
        }
    }
    let mut referenced_chunks = BTreeSet::new();
    for manifest in bundle.manifests.values() {
        for content_hash in &manifest.chunk_content_hashes {
            referenced_chunks.insert(content_hash.as_str());
        }
    }
    for content_hash in bundle.chunks.keys() {
        if !referenced_chunks.contains(content_hash.as_str()) {
            return Err(CaPlaneError::InvalidBundle(format!(
                "cache bundle contains unreferenced chunk '{content_hash}'"
            )));
        }
    }
    Ok(())
}

fn verify_bundle_entries_and_closure(
    cache: &CaStepCache,
    bundle: &VerifiedCacheBundle,
    decoded_chunks: &BTreeMap<String, Vec<u8>>,
) -> Result<BTreeSet<String>, CaPlaneError> {
    let store = cache.store();
    let chunks_dir = store.open_verified_chunks_dir()?;
    let mut seen_keys = BTreeSet::new();
    let mut existing_step_keys = BTreeSet::new();
    let mut referenced_roots: BTreeSet<String> = BTreeSet::new();

    for entry in &bundle.entries {
        CaStepCache::validate_step_entry_digests(entry)?;
        let _ = serialize_step_entry_bounded(entry)?;
        if !seen_keys.insert(entry.step_key.as_str()) {
            return Err(CaPlaneError::InvalidBundle("duplicate step_key in cache bundle".to_string()));
        }
        if cache.check_non_conflicting_existing_entry(entry)? {
            existing_step_keys.insert(entry.step_key.clone());
        }
        referenced_roots.insert(entry.output_json_bao_root.clone());
        for artifact_root in &entry.output_artifact_roots {
            referenced_roots.insert(artifact_root.clone());
        }
    }

    // Reconstruct and parse every entry's output_json_bao_root as JSON and extract all embedded
    // ca:// URIs and BaoBlobRef objects BEFORE checking closure or committing any files.
    let mut verified_bundle_manifests: BTreeSet<String> = BTreeSet::new();
    let mut verified_local_manifests: BTreeMap<String, CaBlobManifest> = BTreeMap::new();
    let mut decoded_output_refs: BTreeMap<String, Vec<CaJsonRef>> = BTreeMap::new();
    let mut all_embedded_refs: Vec<CaJsonRef> = Vec::with_capacity(bundle.entries.len());

    for entry in &bundle.entries {
        let root = &entry.output_json_bao_root;
        if let Some(cached_refs) = decoded_output_refs.get(root) {
            all_embedded_refs.extend(cached_refs.iter().cloned());
            continue;
        }
        let output_bytes = if let Some(manifest) = bundle.manifests.get(root) {
            let capped_len = manifest.total_bytes.min(1024 * 1024);
            let initial_cap = usize::try_from(capped_len)
                .map_err(|_| CaPlaneError::LimitExceeded("bundle output allocation exceeds usize".to_string()))?;
            let mut buf = Vec::with_capacity(initial_cap);
            verify_bundle_manifest_with_collector(
                &chunks_dir,
                root,
                manifest,
                decoded_chunks,
                Some((&mut buf, MAX_BUNDLE_TOTAL_BYTES)),
            )?;
            verified_bundle_manifests.insert(root.clone());
            buf
        } else {
            let manifest = store.read_manifest(root)?;
            let max_u64 = usize_to_u64_exact(MAX_BUNDLE_TOTAL_BYTES);
            if manifest.total_bytes > max_u64 {
                return Err(CaPlaneError::LimitExceeded(format!(
                    "step output JSON blob size {} exceeds limit of {MAX_BUNDLE_TOTAL_BYTES} bytes",
                    manifest.total_bytes
                )));
            }
            let capped_len = manifest.total_bytes.min(1024 * 1024);
            let initial_cap = usize::try_from(capped_len)
                .map_err(|_| CaPlaneError::LimitExceeded("step output allocation exceeds usize".to_string()))?;
            let mut buf = Vec::with_capacity(initial_cap);
            store.verify_manifest_chunks_on_disk(&manifest, Some(&mut buf))?;
            verified_local_manifests.insert(root.clone(), manifest);
            buf
        };
        let output_value: serde_json::Value = serde_json::from_slice(&output_bytes).map_err(|err| {
            CaPlaneError::InvalidBundle(format!("bundle entry output_json_bao_root is not valid JSON: {err}"))
        })?;
        let embedded = extract_ca_refs(&output_value)?;
        for item in &embedded {
            match item {
                CaJsonRef::BlobRef(blob_ref) => {
                    referenced_roots.insert(blob_ref.bao_root_blake3.clone());
                }
                CaJsonRef::UriRoot(uri_root) => {
                    referenced_roots.insert(uri_root.clone());
                }
            }
        }
        all_embedded_refs.extend(embedded.iter().cloned());
        decoded_output_refs.insert(root.clone(), embedded);
    }

    // Strict reachability: reject any orphan manifests or orphan chunks in the bundle.
    verify_bundle_closure(bundle, &referenced_roots)?;

    // Verify every remaining reachable manifest carried in the bundle.
    for (bao_root, manifest) in &bundle.manifests {
        if verified_bundle_manifests.contains(bao_root) {
            continue;
        }
        verify_bundle_manifest_with_collector(&chunks_dir, bao_root, manifest, decoded_chunks, None)?;
        verified_bundle_manifests.insert(bao_root.clone());
    }

    // Verify every artifact root not carried in bundle.manifests against the local store.
    for entry in &bundle.entries {
        for artifact_root in &entry.output_artifact_roots {
            if !bundle.manifests.contains_key(artifact_root) && !verified_local_manifests.contains_key(artifact_root) {
                let manifest = store.read_manifest(artifact_root)?;
                store.verify_manifest_chunks_on_disk(&manifest, None)?;
                verified_local_manifests.insert(artifact_root.clone(), manifest);
            }
        }
    }

    // Verify every embedded ca:// URI and BaoBlobRef inside every entry's decoded output JSON.
    for item in &all_embedded_refs {
        let (root, blob_ref) = match item {
            CaJsonRef::BlobRef(blob_ref) => {
                validate_bao_blob_ref(blob_ref)?;
                (blob_ref.bao_root_blake3.as_str(), Some(blob_ref))
            }
            CaJsonRef::UriRoot(root) => (root.as_str(), None),
        };
        let manifest = if let Some(manifest) = bundle.manifests.get(root) {
            manifest
        } else {
            if !verified_local_manifests.contains_key(root) {
                let manifest = store.read_manifest(root)?;
                store.verify_manifest_chunks_on_disk(&manifest, None)?;
                verified_local_manifests.insert(root.to_string(), manifest);
            }
            verified_local_manifests
                .get(root)
                .ok_or_else(|| CaPlaneError::VerificationFailed("verified local manifest cache miss".to_string()))?
        };
        if let Some(blob_ref) = blob_ref
            && (manifest.content_blake3 != blob_ref.content_blake3
                || manifest.total_bytes != blob_ref.total_bytes
                || manifest.chunk_bytes != blob_ref.chunk_bytes)
        {
            return Err(CaPlaneError::VerificationFailed(
                "bundle output JSON embedded BaoBlobRef metadata does not match manifest".to_string(),
            ));
        }
    }

    Ok(existing_step_keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_blob_matches_canonical_ca_bao_16k_v1_root() {
        let root = compute_canonical_bao_root_hex(&[]);
        assert_eq!(root, EMPTY_BAO_ROOT_BLAKE3);
        let blob_ref = build_bao_blob_ref(&[], BaoBlobRefMetadata::default()).expect("empty ref");
        assert_eq!(blob_ref.bao_root_blake3, EMPTY_BAO_ROOT_BLAKE3);
        assert_eq!(blob_ref.content_blake3, EMPTY_CONTENT_BLAKE3);
        assert_eq!(blob_ref.total_bytes, 0);
        assert_eq!(blob_ref.chunk_bytes, 16_384);
        verify_bao_blob_ref_bytes(&blob_ref, &[]).expect("verify empty");
    }

    #[test]
    fn inclusion_proof_verifies_odd_and_even_chunk_counts_and_rejects_tamper() {
        for chunk_count in [1usize, 2, 3, 5, 8, 9] {
            let len = chunk_count * BAO_CHUNK_BYTES - 137;
            let data: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
            let root = compute_canonical_bao_root_hex(&data);
            for idx in 0..chunk_count {
                let proof = build_inclusion_proof_from_bytes(&data, idx).expect("build proof");
                assert_eq!(proof.bao_root_blake3, root);
                let start = idx * BAO_CHUNK_BYTES;
                let end = (start + BAO_CHUNK_BYTES).min(data.len());
                let slice = &data[start..end];
                verify_inclusion_proof(&proof, slice).expect("valid proof");

                let mut tampered_slice = slice.to_vec();
                tampered_slice[0] ^= 0x01;
                assert!(verify_inclusion_proof(&proof, &tampered_slice).is_err());

                if !proof.siblings.is_empty() {
                    let mut tampered_proof = proof.clone();
                    let orig = tampered_proof.siblings[0].sibling_hash_blake3.clone();
                    let flipped = if let Some(rest) = orig.strip_prefix('0') {
                        format!("1{rest}")
                    } else {
                        format!("0{}", &orig[1..])
                    };
                    tampered_proof.siblings[0].sibling_hash_blake3 = flipped;
                    assert!(verify_inclusion_proof(&tampered_proof, slice).is_err());
                }
            }
        }
    }

    #[test]
    fn extract_ca_refs_finds_embedded_refs_and_uris_and_rejects_malformed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
        let data = b"hello ca plane";
        let blob_ref = store.put_bytes(data).expect("blob_ref");
        let uri = format!("ca://{}", blob_ref.bao_root_blake3);
        let doc = serde_json::json!({
            "nested": {
                "blob": blob_ref,
                "pointer": uri,
            },
            "unrelated": "plain text"
        });
        let extracted = extract_bao_blob_refs(&store, &doc).expect("extract");
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0], blob_ref);
        assert_eq!(extracted[1], blob_ref);
        for item in &extracted {
            validate_bao_blob_ref(item).expect("extracted descriptors must be structurally valid");
        }

        let bad_uri = serde_json::json!({ "pointer": "ca://not-a-valid-hex" });
        assert!(extract_bao_blob_refs(&store, &bad_uri).is_err());
        let missing_uri = serde_json::json!({ "pointer": format!("ca://{}", "0".repeat(64)) });
        assert!(extract_bao_blob_refs(&store, &missing_uri).is_err());
    }

    #[test]
    fn verify_json_ca_refs_deduplicates_repeated_roots_and_preserves_count() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
        let blob_ref = store.put_bytes(b"duplicate ref payload").expect("put");
        let uri = format!("ca://{}", blob_ref.bao_root_blake3);
        let doc = serde_json::json!({
            "copies": [blob_ref.clone(), blob_ref.clone(), uri, blob_ref],
        });
        assert_eq!(verify_json_ca_refs(&store, &doc).expect("verify duplicates"), 4);

        let mut mismatch = blob_ref;
        mismatch.total_bytes = mismatch.total_bytes.saturating_add(1);
        let invalid = serde_json::json!({ "blob": mismatch });
        assert!(verify_json_ca_refs(&store, &invalid).is_err());
    }

    #[test]
    fn metadata_writers_enforce_read_side_size_limits() {
        let too_many_hashes = MAX_MANIFEST_BYTES / 64 + 1;
        let manifest = CaBlobManifest {
            schema: CA_MANIFEST_SCHEMA.to_string(),
            bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
            content_blake3: EMPTY_CONTENT_BLAKE3.to_string(),
            total_bytes: 0,
            chunk_bytes: BAO_CHUNK_BYTES_U32,
            chunk_hashes: vec!["0".repeat(64); too_many_hashes],
            chunk_content_hashes: vec!["0".repeat(64); too_many_hashes],
        };
        assert!(matches!(serialize_manifest_bounded(&manifest), Err(CaPlaneError::LimitExceeded(_))));

        let too_many_roots = MAX_STEP_ENTRY_BYTES / 64 + 1;
        let entry = CaStepCacheEntry {
            step_key: "0".repeat(64),
            output_json_bao_root: "0".repeat(64),
            output_artifact_roots: vec!["0".repeat(64); too_many_roots],
            recorded_at_unix_secs: 0,
        };
        assert!(matches!(serialize_step_entry_bounded(&entry), Err(CaPlaneError::LimitExceeded(_))));
    }

    #[test]
    fn commit_step_cache_entries_rolls_back_newly_written_files_on_mid_import_error() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
        let cache = CaStepCache::new(store.clone());
        let step_cache_dir = store.ensure_verified_step_cache_dir().expect("step_cache dir");

        let out_a = store.put_bytes(br#"{"v":"a"}"#).expect("put a");
        let out_b = store.put_bytes(br#"{"v":"b"}"#).expect("put b");
        let out_c = store.put_bytes(br#"{"v":"c"}"#).expect("put c");
        let out_conflict = store.put_bytes(br#"{"v":"conflict"}"#).expect("put conflict");

        let existing_key = "1".repeat(64);
        let new_key_first = "2".repeat(64);
        let concurrent_same_key = "3".repeat(64);
        let blocked_key = "4".repeat(64);
        let concurrent_conflict_key = "5".repeat(64);

        let existing_entry = CaStepCacheEntry {
            step_key: existing_key.clone(),
            output_json_bao_root: out_a.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 100,
        };
        let first_entry = CaStepCacheEntry {
            step_key: new_key_first.clone(),
            output_json_bao_root: out_a.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 101,
        };
        let peer_same_entry = CaStepCacheEntry {
            step_key: concurrent_same_key.clone(),
            output_json_bao_root: out_b.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 102,
        };
        let incoming_same_entry = CaStepCacheEntry {
            step_key: concurrent_same_key.clone(),
            output_json_bao_root: out_b.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 999,
        };
        let blocked_entry = CaStepCacheEntry {
            step_key: blocked_key.clone(),
            output_json_bao_root: out_c.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 103,
        };

        cache.put_entry(&existing_entry).expect("seed existing entry");
        // Simulate a peer committing `concurrent_same_key` AFTER `existing_step_keys` was computed.
        cache.put_entry(&peer_same_entry).expect("seed peer concurrent identical entry");
        // Block `blocked_key` by placing a directory at its target path so commit fails mid-import.
        let blocking_dir_name = format!("{blocked_key}.json");
        step_cache_dir.create_dir(&blocking_dir_name).expect("create blocking dir");

        let mut entry_commits = BTreeMap::new();
        entry_commits.insert(
            existing_key.clone(),
            (&existing_entry, serialize_step_entry_bounded(&existing_entry).expect("ser")),
        );
        entry_commits
            .insert(new_key_first.clone(), (&first_entry, serialize_step_entry_bounded(&first_entry).expect("ser")));
        entry_commits.insert(
            concurrent_same_key.clone(),
            (&incoming_same_entry, serialize_step_entry_bounded(&incoming_same_entry).expect("ser")),
        );
        entry_commits
            .insert(blocked_key.clone(), (&blocked_entry, serialize_step_entry_bounded(&blocked_entry).expect("ser")));
        let existing_keys = BTreeSet::from([existing_key.clone()]);

        let err = commit_step_cache_entries_with_rollback(&cache, &step_cache_dir, &entry_commits, &existing_keys)
            .expect_err("mid-import blocking dir must fail closed");
        assert!(matches!(err, CaPlaneError::UnsafePath(_)), "unexpected error: {err:?}");
        assert!(
            !store.root().join(STEP_CACHE_DIR_NAME).join(format!("{new_key_first}.json")).exists(),
            "LAT2-M1: genuinely newly written step_cache file must be rolled back on mid-import error"
        );
        assert!(
            store.root().join(STEP_CACHE_DIR_NAME).join(format!("{existing_key}.json")).exists(),
            "LAT2-M1: pre-existing step_cache file must remain untouched during rollback"
        );
        let preserved_peer = cache
            .get_verified_entry(&concurrent_same_key)
            .expect("read peer entry")
            .expect("LAT2-M1: peer's concurrently committed entry must NOT be deleted on rollback");
        assert_eq!(
            preserved_peer.recorded_at_unix_secs, 102,
            "LAT2-M1: peer's concurrently committed entry must not be mutated"
        );

        // Now test a peer concurrently committing a CONFLICTING root for `concurrent_conflict_key`.
        let peer_conflict_entry = CaStepCacheEntry {
            step_key: concurrent_conflict_key.clone(),
            output_json_bao_root: out_conflict.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 200,
        };
        let incoming_conflict_entry = CaStepCacheEntry {
            step_key: concurrent_conflict_key.clone(),
            output_json_bao_root: out_c.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 201,
        };
        cache.put_entry(&peer_conflict_entry).expect("seed peer conflicting entry");

        let mut conflict_commits = BTreeMap::new();
        conflict_commits
            .insert(new_key_first.clone(), (&first_entry, serialize_step_entry_bounded(&first_entry).expect("ser")));
        conflict_commits.insert(
            concurrent_conflict_key.clone(),
            (&incoming_conflict_entry, serialize_step_entry_bounded(&incoming_conflict_entry).expect("ser")),
        );
        let err = commit_step_cache_entries_with_rollback(&cache, &step_cache_dir, &conflict_commits, &BTreeSet::new())
            .expect_err("concurrent conflicting step_cache entry must fail closed");
        assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");
        assert!(
            !store.root().join(STEP_CACHE_DIR_NAME).join(format!("{new_key_first}.json")).exists(),
            "LAT2-M1: newly written entry must be rolled back on concurrent conflict"
        );
        let surviving_peer = cache
            .get_verified_entry(&concurrent_conflict_key)
            .expect("read surviving peer")
            .expect("LAT2-M1: peer's conflicting entry must survive untouched");
        assert_eq!(surviving_peer.output_json_bao_root, out_conflict.bao_root_blake3);
    }

    #[test]
    fn write_private_file_create_new_is_atomic_write_once_and_cleans_temp() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
        let dir = store.ensure_verified_step_cache_dir().expect("step_cache dir");

        let created = write_private_file_create_new_in_dir(&dir, "once.json", b"first").expect("first write");
        assert!(created, "first create_new write must report created=true");
        let duplicate = write_private_file_create_new_in_dir(&dir, "once.json", b"second").expect("second write");
        assert!(!duplicate, "second create_new write must report created=false");

        let on_disk = read_private_file_bounded_in_dir(&dir, "once.json", 64).expect("read back");
        assert_eq!(on_disk, b"first", "second write must not overwrite existing file");

        let mut leftover_tmps = Vec::new();
        for entry in dir.entries().expect("entries") {
            let name = entry.expect("entry").file_name();
            if name.to_string_lossy().starts_with(".tmp.") {
                leftover_tmps.push(name);
            }
        }
        assert!(leftover_tmps.is_empty(), "temp files must always be cleaned up: {leftover_tmps:?}");
    }

    #[cfg(unix)]
    #[test]
    fn sync_directory_rejects_symlinks_and_non_directories() {
        let temp = tempfile::tempdir().expect("tempdir");
        let real_dir = temp.path().join("real-dir");
        fs::create_dir(&real_dir).expect("create dir");
        sync_directory(&real_dir).expect("sync real directory");

        let symlink_dir = temp.path().join("link-dir");
        std::os::unix::fs::symlink(&real_dir, &symlink_dir).expect("create symlink");
        assert!(
            matches!(sync_directory(&symlink_dir), Err(CaPlaneError::Io(_))),
            "LAT2-L2: sync_directory must reject symlinks via O_NOFOLLOW"
        );

        let regular_file = temp.path().join("regular.txt");
        fs::write(&regular_file, b"not a dir").expect("write file");
        assert!(
            matches!(sync_directory(&regular_file), Err(CaPlaneError::Io(_))),
            "LAT2-L2: sync_directory must reject non-directories via O_DIRECTORY"
        );
    }

    #[test]
    fn concurrent_open_or_create_tolerates_already_exists_races() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("concurrent-ca");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let barrier = std::sync::Arc::clone(&barrier);
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                LatticeCaBaoStore::open_or_create(&root)
            }));
        }
        for handle in handles {
            handle.join().expect("thread join").expect("LAT2-L1: concurrent open_or_create must succeed");
        }
    }

    #[test]
    fn pass3_blake3_writer_enforces_hard_byte_ceiling() {
        let mut writer = Blake3Writer::new(8);
        assert_eq!(writer.write(b"1234").expect("within budget"), 4);
        assert_eq!(writer.remaining, 4);
        assert!(!writer.budget_exceeded);
        assert_eq!(writer.write(b"5678").expect("exact budget"), 4);
        assert_eq!(writer.remaining, 0);
        assert!(!writer.budget_exceeded);
        let err = writer.write(b"9").expect_err("exceeding budget must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(err.to_string(), "bundle serialized size exceeded");
        assert!(writer.budget_exceeded);

        let bundle = VerifiedCacheBundle {
            schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
            entries: Vec::new(),
            manifests: BTreeMap::new(),
            chunks: BTreeMap::new(),
            signature: CaCacheBundleSignature {
                schema: CA_CACHE_BUNDLE_SIGNATURE_SCHEMA.to_string(),
                bundle_blake3: "0".repeat(64),
                signature_alg: CA_CACHE_BUNDLE_SIGNATURE_ALG.to_string(),
                signer_pubkey_hex: "0".repeat(64),
                ed25519_signature_hex: "0".repeat(128),
            },
        };
        assert!(
            matches!(cache_bundle_blake3_with_budget(&bundle, 32), Err(CaPlaneError::LimitExceeded(_))),
            "LAT3-M1: Blake3Writer byte ceiling must map to CaPlaneError::LimitExceeded"
        );
    }

    #[test]
    fn pass3_write_private_file_create_new_cleans_up_on_post_hard_link_sync_error() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
        let dir = store.ensure_verified_step_cache_dir().expect("step_cache dir");

        let err = write_private_file_create_new_in_dir_with_sync(&dir, "sync-fail.json", b"payload", |_| {
            Err(CaPlaneError::Io("injected post-hard_link dir sync failure".to_string()))
        })
        .expect_err("injected sync error must propagate");
        assert!(matches!(err, CaPlaneError::Io(_)), "unexpected error: {err:?}");
        assert!(
            !store.root().join(STEP_CACHE_DIR_NAME).join("sync-fail.json").exists(),
            "LAT3-L1: newly linked file must be removed when post-hard_link sync_cap_dir fails"
        );
        for entry in dir.entries().expect("entries") {
            let name = entry.expect("entry").file_name();
            assert!(!name.to_string_lossy().starts_with(".tmp."), "temp file leaked: {name:?}");
        }

        // Pre-existing file on AlreadyExists must NOT be removed if sync fails.
        assert!(write_private_file_create_new_in_dir(&dir, "existing.json", b"keep").expect("seed existing"));
        let err = write_private_file_create_new_in_dir_with_sync(&dir, "existing.json", b"new", |_| {
            Err(CaPlaneError::Io("injected already-exists sync failure".to_string()))
        })
        .expect_err("sync error on AlreadyExists must propagate");
        assert!(matches!(err, CaPlaneError::Io(_)), "unexpected error: {err:?}");
        let kept = read_private_file_bounded_in_dir(&dir, "existing.json", 64).expect("existing file must survive");
        assert_eq!(kept, b"keep");
    }

    #[test]
    fn pass3_step_cache_lock_serializes_commit_rollback_and_rejects_unsafe_lockfile() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
        let cache = CaStepCache::new(store.clone());
        let out_a = store.put_bytes(br#"{"v":"locked"}"#).expect("put a");
        let out_b = store.put_bytes(br#"{"v":"blocked"}"#).expect("put b");

        // 1. Deterministic lock serialization: holding `.step_cache.lock` blocks `put_entry` until
        //    released.
        let serialized_key = "e".repeat(64);
        let serialized_entry = CaStepCacheEntry {
            step_key: serialized_key.clone(),
            output_json_bao_root: out_a.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 500,
        };
        let guard = store.lock_step_cache().expect("acquire step_cache lock");
        let started = std::sync::Arc::new(std::sync::Barrier::new(2));
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let t_started = std::sync::Arc::clone(&started);
        let t_finished = std::sync::Arc::clone(&finished);
        let t_cache = cache.clone();
        let t_entry = serialized_entry.clone();
        let handle = std::thread::spawn(move || {
            t_started.wait();
            let res = t_cache.put_entry(&t_entry);
            t_finished.store(true, Ordering::SeqCst);
            res
        });
        started.wait();
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(
            !finished.load(Ordering::SeqCst),
            "LAT3-L2: put_entry must block while .step_cache.lock is held exclusively"
        );
        drop(guard);
        handle.join().expect("join blocked put_entry").expect("put_entry succeeds after unlock");
        assert!(cache.get_verified_entry(&serialized_key).expect("read").is_some());

        // 2. Concurrent race between a failing multi-entry rollback writing K and put_entry(K):
        //    put_entry(K) must NEVER lose K to the rolling-back import.
        let step_cache_dir = store.ensure_verified_step_cache_dir().expect("step_cache dir");
        for round in 0u8..16 {
            let key_a = format!("{round:02x}{}", "a".repeat(62));
            let key_block = format!("{round:02x}{}", "f".repeat(62));
            step_cache_dir.create_dir(format!("{key_block}.json")).expect("create blocking dir");

            let entry_a = CaStepCacheEntry {
                step_key: key_a.clone(),
                output_json_bao_root: out_a.bao_root_blake3.clone(),
                output_artifact_roots: Vec::new(),
                recorded_at_unix_secs: 600 + u64::from(round),
            };
            let entry_block = CaStepCacheEntry {
                step_key: key_block.clone(),
                output_json_bao_root: out_b.bao_root_blake3.clone(),
                output_artifact_roots: Vec::new(),
                recorded_at_unix_secs: 700 + u64::from(round),
            };
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let b1 = std::sync::Arc::clone(&barrier);
            let b2 = std::sync::Arc::clone(&barrier);
            let c1 = cache.clone();
            let c2 = cache.clone();
            let e_a_1 = entry_a.clone();
            let e_a_2 = entry_a.clone();
            let t1 = std::thread::spawn(move || {
                let dir = c1.store().ensure_verified_step_cache_dir().expect("dir");
                let mut commits = BTreeMap::new();
                commits.insert(e_a_1.step_key.clone(), (&e_a_1, serialize_step_entry_bounded(&e_a_1).expect("ser")));
                commits.insert(
                    entry_block.step_key.clone(),
                    (&entry_block, serialize_step_entry_bounded(&entry_block).expect("ser")),
                );
                b1.wait();
                commit_step_cache_entries_with_rollback(&c1, &dir, &commits, &BTreeSet::new())
            });
            let t2 = std::thread::spawn(move || {
                b2.wait();
                c2.put_entry(&e_a_2)
            });
            let rollback_res = t1.join().expect("join rollback");
            let put_res = t2.join().expect("join put");
            assert!(rollback_res.is_err(), "blocked import must fail closed");
            put_res.expect("concurrent put_entry must succeed");
            assert!(
                cache.get_verified_entry(&key_a).expect("verify surviving entry").is_some(),
                "LAT3-L2: rolling-back import must NEVER unlink an entry committed by concurrent put_entry (round {round})"
            );
        }

        // 3. Unsafe lockfile permissions and symlinks must fail closed with UnsafePath.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let lock_path = store.root().join(STEP_CACHE_LOCK_FILENAME);
            let mode = fs::metadata(&lock_path).expect("lock meta").permissions().mode() & 0o7777;
            assert_eq!(mode, 0o600, "LAT3-L2: .step_cache.lock must have exact 0600 permissions");

            for bad_mode in [0o644u32, 0o2600u32, 0o4600u32] {
                fs::set_permissions(&lock_path, fs::Permissions::from_mode(bad_mode)).expect("chmod bad lock");
                assert!(
                    matches!(store.lock_step_cache(), Err(CaPlaneError::UnsafePath(_))),
                    "LAT3-L2: lockfile with mode {bad_mode:04o} must fail closed"
                );
            }
            fs::remove_file(&lock_path).expect("remove lockfile");
            let decoy = temp.path().join("decoy.lock");
            fs::write(&decoy, b"").expect("write decoy");
            fs::set_permissions(&decoy, fs::Permissions::from_mode(0o600)).expect("chmod decoy");
            std::os::unix::fs::symlink(&decoy, &lock_path).expect("symlink lockfile");
            assert!(
                matches!(store.lock_step_cache(), Err(CaPlaneError::UnsafePath(_))),
                "LAT3-L2: symlinked .step_cache.lock must fail closed via O_NOFOLLOW"
            );
        }
    }
}
