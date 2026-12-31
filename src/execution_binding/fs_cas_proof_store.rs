//! Filesystem adapter (`FsCasProofStore`) implementing
//! [`lattice_core::cas_proof_cache::CasProofStore`].
//!
//! Persists and loads `<cas_dir>/lattice-proof-<input_b3>.json` atomically via
//! temp-file + `sync_all` + `rename`, confining every path to `cas_dir` and
//! defaulting `cas_dir` from `LATTICE_CAS_DIR` (or `/var/lib/kiln2/cas`).

use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use lattice_core::cas_proof_cache::CasActionProofCache;
use lattice_core::cas_proof_cache::CasProofError;
use lattice_core::cas_proof_cache::CasProofStore;
use lattice_core::cas_proof_cache::hash_bytes_hex;

use crate::operation_pack::ca_plane::BAO_CHUNK_BYTES;
use crate::operation_pack::ca_plane::BAO_CHUNK_BYTES_U32;
use crate::operation_pack::ca_plane::BaoInclusionProof;
use crate::operation_pack::ca_plane::EMPTY_BAO_ROOT_BLAKE3;
use crate::operation_pack::ca_plane::build_inclusion_proof;
use crate::operation_pack::ca_plane::compute_bao_chunk_hashes;
use crate::operation_pack::ca_plane::compute_bao_leaf_hash;
use crate::operation_pack::ca_plane::compute_canonical_bao_root_hex;
use crate::operation_pack::ca_plane::fold_bao_root_from_chunk_hashes;
use crate::operation_pack::ca_plane::is_canonical_blake3_hex;
use crate::operation_pack::ca_plane::verify_inclusion_proof;

/// Environment variable overriding the shared CAS directory for Lattice action proofs.
pub const LATTICE_CAS_DIR_ENV: &str = "LATTICE_CAS_DIR";
/// Default shared CAS directory compatible with `/var/lib/kiln2/cas`.
pub const DEFAULT_KILN2_CAS_DIR: &str = "/var/lib/kiln2/cas";
/// Cross-repo content-addressed 16 KiB Bao Merkle scheme identifier (`onix-ca-bao`).
pub const CA_BAO_16K_V1_SCHEME: &str = "ca-bao.16k.v1";
/// Fixed 16 KiB chunk group size for [`CA_BAO_16K_V1_SCHEME`].
pub const CA_BAO_16K_CHUNK_BYTES: usize = BAO_CHUNK_BYTES;
const STDOUT_BLOB_PREFIX: &str = "lattice-stdout-";
const STDOUT_BLOB_SUFFIX: &str = ".bin";
const STDOUT_BAO_OUTBOARD_SUFFIX: &str = ".ca-bao.16k.v1.json";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Serializable `ca-bao.16k.v1` integrity metadata / Bao outboard aligned with `onix-ca-bao-core`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaBao16kV1Outboard {
    /// Fixed integrity scheme tag (`"ca-bao.16k.v1"`).
    pub scheme: String,
    /// Canonical 64-character lowercase hex BLAKE3 digest of the full payload bytes.
    pub content_blake3: String,
    /// Canonical 64-character lowercase hex `ca-bao.16k.v1` promote-unpaired Merkle root.
    pub bao_root_blake3: String,
    /// Exact payload length in bytes.
    pub total_bytes: u64,
    /// Fixed chunk size in bytes (`16_384`).
    pub chunk_bytes: u32,
    /// Exact 16 KiB chunk count (`ceil(total_bytes / 16_384)`).
    pub total_chunks: u64,
    /// Ordered 64-character lowercase hex `ca-bao.16k.v1` leaf digests.
    pub chunk_hashes: Vec<String>,
}

const fn usize_to_u64_exact(value: usize) -> u64 {
    const { assert!(size_of::<usize>() <= size_of::<u64>()) };
    let mut le_bytes = [0_u8; size_of::<u64>()];
    let src = value.to_le_bytes();
    let mut idx = 0;
    while idx < src.len() {
        le_bytes[idx] = src[idx];
        idx += 1;
    }
    u64::from_le_bytes(le_bytes)
}

/// Compute a canonical `ca-bao.16k.v1` [`CaBao16kV1Outboard`] for `bytes` using pure BLAKE3.
#[must_use]
pub fn compute_ca_bao_16k_v1_outboard(bytes: &[u8]) -> CaBao16kV1Outboard {
    let total_bytes = usize_to_u64_exact(bytes.len());
    let chunk_hashes = compute_bao_chunk_hashes(bytes);
    let total_chunks = usize_to_u64_exact(chunk_hashes.len());
    let bao_root_blake3 = if bytes.is_empty() {
        EMPTY_BAO_ROOT_BLAKE3.to_owned()
    } else {
        compute_canonical_bao_root_hex(bytes)
    };
    CaBao16kV1Outboard {
        scheme: CA_BAO_16K_V1_SCHEME.to_owned(),
        content_blake3: hash_bytes_hex(bytes),
        bao_root_blake3,
        total_bytes,
        chunk_bytes: BAO_CHUNK_BYTES_U32,
        total_chunks,
        chunk_hashes,
    }
}

fn validate_ca_bao_16k_v1_header(bytes_len: u64, outboard: &CaBao16kV1Outboard) -> Result<(), CasProofError> {
    if outboard.scheme != CA_BAO_16K_V1_SCHEME {
        return Err(CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!(
                "unsupported Bao outboard scheme `{}` (expected `{CA_BAO_16K_V1_SCHEME}`)",
                outboard.scheme
            ),
        });
    }
    if outboard.chunk_bytes != BAO_CHUNK_BYTES_U32 {
        return Err(CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!(
                "invalid Bao outboard chunk_bytes {} (expected {BAO_CHUNK_BYTES_U32})",
                outboard.chunk_bytes
            ),
        });
    }
    if !is_canonical_blake3_hex(&outboard.content_blake3) {
        return Err(CasProofError::InvalidDigest {
            field: "content_blake3",
        });
    }
    if !is_canonical_blake3_hex(&outboard.bao_root_blake3) {
        return Err(CasProofError::InvalidDigest {
            field: "bao_root_blake3",
        });
    }
    if bytes_len != outboard.total_bytes {
        return Err(CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!(
                "Bao outboard total_bytes mismatch (expected {}, observed {bytes_len})",
                outboard.total_bytes
            ),
        });
    }
    let expected_chunks = bytes_len.div_ceil(u64::from(BAO_CHUNK_BYTES_U32));
    if outboard.total_chunks != expected_chunks || usize_to_u64_exact(outboard.chunk_hashes.len()) != expected_chunks {
        return Err(CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!(
                "Bao outboard chunk count mismatch (expected {expected_chunks}, total_chunks={}, leaves={})",
                outboard.total_chunks,
                outboard.chunk_hashes.len()
            ),
        });
    }
    Ok(())
}

/// Verify raw `bytes` fail-closed against a `ca-bao.16k.v1` [`CaBao16kV1Outboard`].
pub fn verify_ca_bao_16k_v1_outboard(bytes: &[u8], outboard: &CaBao16kV1Outboard) -> Result<(), CasProofError> {
    let observed_bytes = usize_to_u64_exact(bytes.len());
    validate_ca_bao_16k_v1_header(observed_bytes, outboard)?;
    let observed_content = hash_bytes_hex(bytes);
    if observed_content != outboard.content_blake3 {
        return Err(CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!(
                "Bao outboard content_blake3 mismatch (expected {}, observed {observed_content})",
                outboard.content_blake3
            ),
        });
    }
    for (idx, (chunk, expected_leaf)) in bytes.chunks(CA_BAO_16K_CHUNK_BYTES).zip(&outboard.chunk_hashes).enumerate() {
        let chunk_index = usize_to_u64_exact(idx);
        let observed_leaf = compute_bao_leaf_hash(chunk_index, chunk).to_hex().to_string();
        if observed_leaf != *expected_leaf {
            return Err(CasProofError::Storage {
                context: "verify_bao_outboard",
                message: format!(
                    "Bao chunk {chunk_index} leaf digest mismatch (expected {expected_leaf}, observed {observed_leaf})"
                ),
            });
        }
    }
    let folded_root = fold_bao_root_from_chunk_hashes(&outboard.chunk_hashes, outboard.total_bytes).map_err(|err| {
        CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!("Bao Merkle fold failed: {err}"),
        }
    })?;
    if folded_root != outboard.bao_root_blake3 {
        return Err(CasProofError::Storage {
            context: "verify_bao_outboard",
            message: format!("Bao Merkle root mismatch (expected {}, folded {folded_root})", outboard.bao_root_blake3),
        });
    }
    Ok(())
}

/// Build an `O(log N)` `ca-bao.16k.v1` chunk inclusion proof from a [`CaBao16kV1Outboard`].
pub fn build_ca_bao_16k_v1_chunk_proof(
    outboard: &CaBao16kV1Outboard,
    chunk_index: usize,
) -> Result<BaoInclusionProof, CasProofError> {
    if outboard.scheme != CA_BAO_16K_V1_SCHEME || outboard.chunk_bytes != BAO_CHUNK_BYTES_U32 {
        return Err(CasProofError::Storage {
            context: "build_bao_chunk_proof",
            message: "outboard metadata does not conform to ca-bao.16k.v1".to_owned(),
        });
    }
    let proof = build_inclusion_proof(&outboard.chunk_hashes, outboard.total_bytes, chunk_index).map_err(|err| {
        CasProofError::Storage {
            context: "build_bao_chunk_proof",
            message: format!("failed to build ca-bao.16k.v1 inclusion proof: {err}"),
        }
    })?;
    if proof.bao_root_blake3 != outboard.bao_root_blake3 {
        return Err(CasProofError::Storage {
            context: "build_bao_chunk_proof",
            message: "outboard bao_root_blake3 does not match folded leaf hashes".to_owned(),
        });
    }
    Ok(proof)
}

/// Verify a single 16 KiB chunk slice against its `ca-bao.16k.v1` [`CaBao16kV1Outboard`] via
/// an `O(log N)` Merkle inclusion proof.
pub fn verify_ca_bao_16k_v1_chunk(
    outboard: &CaBao16kV1Outboard,
    chunk_index: usize,
    chunk_bytes: &[u8],
) -> Result<(), CasProofError> {
    let proof = build_ca_bao_16k_v1_chunk_proof(outboard, chunk_index)?;
    verify_inclusion_proof(&proof, chunk_bytes).map_err(|err| CasProofError::Storage {
        context: "verify_bao_chunk",
        message: format!("ca-bao.16k.v1 chunk {chunk_index} verification failed: {err}"),
    })
}

/// Filesystem-backed [`CasProofStore`] with atomic temp-file writes and strict
/// directory confinement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsCasProofStore {
    cas_dir: PathBuf,
}

impl FsCasProofStore {
    /// Construct a filesystem proof store rooted at `cas_dir`.
    pub fn new(cas_dir: impl Into<PathBuf>) -> Result<Self, CasProofError> {
        let cas_dir = cas_dir.into();
        validate_cas_dir(&cas_dir)?;
        Ok(Self { cas_dir })
    }

    /// Construct a filesystem proof store from `LATTICE_CAS_DIR`, defaulting to
    /// [`DEFAULT_KILN2_CAS_DIR`] (`/var/lib/kiln2/cas`).
    pub fn from_env() -> Result<Self, CasProofError> {
        let env_val = std::env::var(LATTICE_CAS_DIR_ENV).ok();
        let cas_dir = resolve_cas_dir(env_val.as_deref())?;
        Self::new(cas_dir)
    }

    /// Construct a filesystem proof store using `env_override` when present and
    /// non-empty, or `default_dir` otherwise.
    pub fn from_override_or(
        env_override: Option<&str>,
        default_dir: impl Into<PathBuf>,
    ) -> Result<Self, CasProofError> {
        let cas_dir = match env_override.map(str::trim).filter(|value| !value.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => default_dir.into(),
        };
        Self::new(cas_dir)
    }

    /// Return the configured CAS directory.
    #[must_use]
    pub fn cas_dir(&self) -> &Path {
        &self.cas_dir
    }

    /// Wrap this store in a [`CasActionProofCache`] targeting `self.cas_dir()`.
    #[must_use]
    pub fn into_cache(self) -> CasActionProofCache<Self> {
        let cas_dir = self.cas_dir.clone();
        CasActionProofCache::new(cas_dir, self)
    }

    /// Compute the confined path `<cas_dir>/lattice-stdout-<stdout_b3>.bin` for a content-addressed
    /// stdout payload blob.
    pub fn stdout_blob_path(&self, stdout_b3: &str) -> Result<PathBuf, CasProofError> {
        if !is_canonical_blake3_hex(stdout_b3) {
            return Err(CasProofError::InvalidDigest { field: "stdout_b3" });
        }
        Ok(self.cas_dir.join(format!("{STDOUT_BLOB_PREFIX}{stdout_b3}{STDOUT_BLOB_SUFFIX}")))
    }

    /// Compute the confined sidecar path
    /// `<cas_dir>/lattice-stdout-<stdout_b3>.ca-bao.16k.v1.json` for a content-addressed stdout
    /// blob's `ca-bao.16k.v1` integrity outboard.
    pub fn stdout_bao_outboard_path(&self, stdout_b3: &str) -> Result<PathBuf, CasProofError> {
        if !is_canonical_blake3_hex(stdout_b3) {
            return Err(CasProofError::InvalidDigest { field: "stdout_b3" });
        }
        Ok(self.cas_dir.join(format!("{STDOUT_BLOB_PREFIX}{stdout_b3}{STDOUT_BAO_OUTBOARD_SUFFIX}")))
    }

    /// Atomically persist raw `stdout_bytes` at `<cas_dir>/lattice-stdout-<stdout_b3>.bin` and
    /// return its 64-character lowercase hex BLAKE3 digest.
    pub fn write_stdout_blob(&self, stdout_bytes: &[u8]) -> Result<String, CasProofError> {
        let stdout_b3 = hash_bytes_hex(stdout_bytes);
        let path = self.stdout_blob_path(&stdout_b3)?;
        self.write_proof(&path, stdout_bytes).map_err(|message| CasProofError::Storage {
            context: "write_stdout_blob",
            message,
        })?;
        Ok(stdout_b3)
    }

    /// Atomically persist raw `stdout_bytes` together with its `ca-bao.16k.v1` Bao outboard
    /// sidecar `<cas_dir>/lattice-stdout-<stdout_b3>.ca-bao.16k.v1.json`.
    pub fn write_stdout_blob_with_bao(&self, stdout_bytes: &[u8]) -> Result<CaBao16kV1Outboard, CasProofError> {
        let outboard = compute_ca_bao_16k_v1_outboard(stdout_bytes);
        let blob_path = self.stdout_blob_path(&outboard.content_blake3)?;
        self.write_proof(&blob_path, stdout_bytes).map_err(|message| CasProofError::Storage {
            context: "write_stdout_blob",
            message,
        })?;
        let outboard_path = self.stdout_bao_outboard_path(&outboard.content_blake3)?;
        let encoded = serde_json::to_vec_pretty(&outboard).map_err(|err| CasProofError::Storage {
            context: "write_bao_outboard",
            message: format!("failed to serialize ca-bao.16k.v1 outboard: {err}"),
        })?;
        self.write_proof(&outboard_path, &encoded).map_err(|message| CasProofError::Storage {
            context: "write_bao_outboard",
            message,
        })?;
        Ok(outboard)
    }

    /// Read the optional `ca-bao.16k.v1` outboard sidecar for `stdout_b3`.
    pub fn read_bao_outboard(&self, stdout_b3: &str) -> Result<Option<CaBao16kV1Outboard>, CasProofError> {
        let path = self.stdout_bao_outboard_path(stdout_b3)?;
        let Some(raw) = self.read_proof(&path).map_err(|message| CasProofError::Storage {
            context: "read_bao_outboard",
            message,
        })?
        else {
            return Ok(None);
        };
        let outboard: CaBao16kV1Outboard = serde_json::from_slice(&raw).map_err(|err| CasProofError::Storage {
            context: "parse_bao_outboard",
            message: format!("failed to parse ca-bao.16k.v1 outboard `{}`: {err}", path.display()),
        })?;
        if outboard.content_blake3 != stdout_b3 {
            return Err(CasProofError::Storage {
                context: "verify_bao_outboard",
                message: format!(
                    "Bao outboard content_blake3 `{}` does not match requested digest `{stdout_b3}`",
                    outboard.content_blake3
                ),
            });
        }
        Ok(Some(outboard))
    }

    /// Read and cryptographically verify `<cas_dir>/lattice-stdout-<stdout_b3>.bin`.
    ///
    /// Returns `Ok(None)` when no blob exists yet, `Ok(Some(bytes))` when its BLAKE3 digest
    /// matches `stdout_b3`, and fails closed with `Err` on any digest mismatch or I/O error.
    pub fn read_verified_stdout_blob(&self, stdout_b3: &str) -> Result<Option<Vec<u8>>, CasProofError> {
        let path = self.stdout_blob_path(stdout_b3)?;
        let Some(bytes) = self.read_proof(&path).map_err(|message| CasProofError::Storage {
            context: "read_stdout_blob",
            message,
        })?
        else {
            return Ok(None);
        };
        let expected =
            blake3::Hash::from_hex(stdout_b3).map_err(|_| CasProofError::InvalidDigest { field: "stdout_b3" })?;
        let observed = blake3::hash(&bytes);
        if observed != expected {
            return Err(CasProofError::Storage {
                context: "verify_stdout_blob",
                message: format!(
                    "CAS stdout blob `{}` failed BLAKE3 integrity verification (expected {stdout_b3}, got {})",
                    path.display(),
                    observed.to_hex()
                ),
            });
        }
        Ok(Some(bytes))
    }

    /// Read and verify `<cas_dir>/lattice-stdout-<stdout_b3>.bin`, additionally verifying its
    /// `ca-bao.16k.v1` outboard sidecar fail-closed whenever one is present.
    ///
    /// Preserves compatibility with legacy stdout blobs written without a Bao outboard sidecar.
    pub fn read_verified_stdout_blob_with_bao(&self, stdout_b3: &str) -> Result<Option<Vec<u8>>, CasProofError> {
        let Some(bytes) = self.read_verified_stdout_blob(stdout_b3)? else {
            return Ok(None);
        };
        if let Some(outboard) = self.read_bao_outboard(stdout_b3)? {
            verify_ca_bao_16k_v1_outboard(&bytes, &outboard)?;
        }
        Ok(Some(bytes))
    }

    /// Read and verify `<cas_dir>/lattice-stdout-<stdout_b3>.bin`, requiring a valid
    /// `ca-bao.16k.v1` outboard sidecar to exist and verify fail-closed.
    pub fn read_strict_bao_verified_stdout_blob(&self, stdout_b3: &str) -> Result<Option<Vec<u8>>, CasProofError> {
        let Some(bytes) = self.read_verified_stdout_blob(stdout_b3)? else {
            return Ok(None);
        };
        let Some(outboard) = self.read_bao_outboard(stdout_b3)? else {
            return Err(CasProofError::Storage {
                context: "verify_bao_outboard",
                message: format!("missing required ca-bao.16k.v1 outboard sidecar for stdout blob `{stdout_b3}`"),
            });
        };
        verify_ca_bao_16k_v1_outboard(&bytes, &outboard)?;
        Ok(Some(bytes))
    }

    fn validate_confined_path(&self, path: &Path) -> Result<String, String> {
        if path.components().any(|component| matches!(component, Component::ParentDir)) {
            return Err(format!("proof path `{}` contains parent traversal", path.display()));
        }
        let Some(parent) = path.parent() else {
            return Err(format!("proof path `{}` has no parent directory", path.display()));
        };
        if parent != self.cas_dir {
            return Err(format!(
                "proof path `{}` escapes configured CAS directory `{}`",
                path.display(),
                self.cas_dir.display()
            ));
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(format!("proof path `{}` has non-UTF-8 or missing file name", path.display()));
        };
        if file_name.is_empty() || file_name.contains('/') || file_name.contains('\\') {
            return Err(format!("invalid proof file name `{file_name}`"));
        }
        Ok(file_name.to_owned())
    }
}

/// Resolve the CAS directory path from an optional `LATTICE_CAS_DIR` value,
/// defaulting to [`DEFAULT_KILN2_CAS_DIR`].
pub fn resolve_cas_dir(env_override: Option<&str>) -> Result<PathBuf, CasProofError> {
    let dir = match env_override.map(str::trim).filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(DEFAULT_KILN2_CAS_DIR),
    };
    validate_cas_dir(&dir)?;
    Ok(dir)
}

/// Construct a [`CasActionProofCache<FsCasProofStore>`] rooted at `cas_dir`.
pub fn fs_cas_proof_cache(cas_dir: impl Into<PathBuf>) -> Result<CasActionProofCache<FsCasProofStore>, CasProofError> {
    Ok(FsCasProofStore::new(cas_dir)?.into_cache())
}

/// Construct a [`CasActionProofCache<FsCasProofStore>`] from `LATTICE_CAS_DIR`
/// or [`DEFAULT_KILN2_CAS_DIR`].
pub fn fs_cas_proof_cache_from_env() -> Result<CasActionProofCache<FsCasProofStore>, CasProofError> {
    Ok(FsCasProofStore::from_env()?.into_cache())
}

fn validate_cas_dir(cas_dir: &Path) -> Result<(), CasProofError> {
    if cas_dir.as_os_str().is_empty() {
        return Err(CasProofError::InvalidCasDir {
            reason: "CAS directory path is empty".to_owned(),
        });
    }
    if cas_dir.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(CasProofError::InvalidCasDir {
            reason: "CAS directory path must not contain `..` segments".to_owned(),
        });
    }
    Ok(())
}

impl CasProofStore for FsCasProofStore {
    fn read_proof(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        let _file_name = self.validate_confined_path(path)?;
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("failed to read CAS proof `{}`: {error}", path.display())),
        }
    }

    fn write_proof(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let file_name = self.validate_confined_path(path)?;
        fs::create_dir_all(&self.cas_dir)
            .map_err(|error| format!("failed to create CAS directory `{}`: {error}", self.cas_dir.display()))?;

        let pid = std::process::id();
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = self.cas_dir.join(format!(".{file_name}.tmp-{pid}-{seq}"));

        let write_result = (|| -> Result<(), String> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|error| format!("failed to create temp proof `{}`: {error}", temp_path.display()))?;
            file.write_all(bytes)
                .map_err(|error| format!("failed to write temp proof `{}`: {error}", temp_path.display()))?;
            file.sync_all()
                .map_err(|error| format!("failed to sync temp proof `{}`: {error}", temp_path.display()))?;
            Ok(())
        })();

        if let Err(error) = write_result {
            if let Err(cleanup_err) = fs::remove_file(&temp_path)
                && cleanup_err.kind() != ErrorKind::NotFound
            {
                tracing::warn!(path = %temp_path.display(), error = %cleanup_err, "failed to clean up temp CAS proof");
            }
            return Err(error);
        }

        if let Err(error) = fs::rename(&temp_path, path) {
            if let Err(cleanup_err) = fs::remove_file(&temp_path)
                && cleanup_err.kind() != ErrorKind::NotFound
            {
                tracing::warn!(path = %temp_path.display(), error = %cleanup_err, "failed to clean up temp CAS proof");
            }
            return Err(format!(
                "failed to atomically rename temp proof `{}` to `{}`: {error}",
                temp_path.display(),
                path.display()
            ));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use lattice_core::cas_proof_cache::CasActionProofInput;
    use lattice_core::cas_proof_cache::CasProofLookup;
    use lattice_core::cas_proof_cache::CasProofStore;
    use lattice_core::cas_proof_cache::hash_bytes_hex;

    use super::CA_BAO_16K_CHUNK_BYTES;
    use super::CA_BAO_16K_V1_SCHEME;
    use super::CaBao16kV1Outboard;
    use super::DEFAULT_KILN2_CAS_DIR;
    use super::FsCasProofStore;
    use super::compute_ca_bao_16k_v1_outboard;
    use super::fs_cas_proof_cache;
    use super::resolve_cas_dir;
    use super::verify_ca_bao_16k_v1_chunk;
    use super::verify_ca_bao_16k_v1_outboard;
    use crate::operation_pack::ca_plane::EMPTY_BAO_ROOT_BLAKE3;
    use crate::operation_pack::ca_plane::EMPTY_CONTENT_BLAKE3;

    #[test]
    fn resolve_cas_dir_defaults_to_kiln2_cas_and_honors_override() {
        assert_eq!(resolve_cas_dir(None).unwrap(), PathBuf::from(DEFAULT_KILN2_CAS_DIR));
        assert_eq!(resolve_cas_dir(Some("   ")).unwrap(), PathBuf::from(DEFAULT_KILN2_CAS_DIR));
        assert_eq!(resolve_cas_dir(Some("/var/lib/custom-cas")).unwrap(), PathBuf::from("/var/lib/custom-cas"));
        assert!(resolve_cas_dir(Some("/var/lib/../etc")).is_err());
    }

    #[test]
    fn fs_cas_proof_store_hit_miss_and_tamper_fail_closed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let cache = fs_cas_proof_cache(temp_dir.path()).unwrap();

        let input = CasActionProofInput {
            inputs_b3: vec![hash_bytes_hex(b"input-alpha"), hash_bytes_hex(b"input-beta")],
            tool_binary_b3: hash_bytes_hex(b"lattice-tool-v1"),
        };

        // Initial lookup is a MISS.
        assert_eq!(cache.lookup(&input).unwrap(), CasProofLookup::Miss);

        // Write verified proof atomically and confirm HIT on identical inputs (reordered).
        let stored = cache.put(&input, 0, b"verified-stdout").unwrap();
        let reordered_input = CasActionProofInput {
            inputs_b3: vec![hash_bytes_hex(b"input-beta"), hash_bytes_hex(b"input-alpha")],
            tool_binary_b3: hash_bytes_hex(b"lattice-tool-v1"),
        };
        assert_eq!(cache.lookup(&reordered_input).unwrap(), CasProofLookup::Hit(stored.clone()));

        // 1-byte input mutation -> MISS.
        let mutated_input = CasActionProofInput {
            inputs_b3: vec![hash_bytes_hex(b"input-alphb"), hash_bytes_hex(b"input-beta")],
            tool_binary_b3: hash_bytes_hex(b"lattice-tool-v1"),
        };
        assert_eq!(cache.lookup(&mutated_input).unwrap(), CasProofLookup::Miss);

        // 1-byte disk corruption -> fail-closed Tampered.
        let proof_path = cache.proof_path(&stored.input_b3).unwrap();
        let mut on_disk = fs::read(&proof_path).unwrap();
        let idx = on_disk
            .windows(b"\"exit_code\": 0".len())
            .position(|window| window == b"\"exit_code\": 0")
            .expect("exit_code field present");
        let digit_idx = idx + b"\"exit_code\": ".len();
        on_disk[digit_idx] = b'1';
        fs::write(&proof_path, &on_disk).unwrap();

        let tampered = cache.lookup(&input).unwrap();
        assert!(matches!(tampered, CasProofLookup::Tampered { .. }), "expected Tampered, got {tampered:?}");
    }

    #[test]
    fn fs_cas_proof_store_rejects_path_escape() {
        let temp_dir = tempfile::tempdir().unwrap();
        let store = FsCasProofStore::new(temp_dir.path()).unwrap();
        let outside = temp_dir.path().join("..").join("escape.json");
        assert!(store.read_proof(&outside).is_err());
        assert!(store.write_proof(&outside, b"{}").is_err());
    }

    #[test]
    fn fs_cas_stdout_blob_round_trip_and_tamper_fail_closed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let store = FsCasProofStore::new(temp_dir.path()).unwrap();
        let digest = store.write_stdout_blob(b"deterministic-output\n").unwrap();
        assert_eq!(digest, hash_bytes_hex(b"deterministic-output\n"));
        assert_eq!(store.read_verified_stdout_blob(&digest).unwrap(), Some(b"deterministic-output\n".to_vec()));

        let blob_path = store.stdout_blob_path(&digest).unwrap();
        fs::write(&blob_path, b"corrupted-output-----\n").unwrap();
        let err = store.read_verified_stdout_blob(&digest).unwrap_err();
        assert!(matches!(err, lattice_core::cas_proof_cache::CasProofError::Storage {
            context: "verify_stdout_blob",
            ..
        }));
        assert!(store.read_verified_stdout_blob("not-a-blake3-digest").is_err());
    }

    #[test]
    fn ca_bao_16k_v1_empty_blob_matches_canonical_onix_ca_bao_constants() {
        let outboard = compute_ca_bao_16k_v1_outboard(&[]);
        assert_eq!(outboard.scheme, CA_BAO_16K_V1_SCHEME);
        assert_eq!(outboard.content_blake3, EMPTY_CONTENT_BLAKE3);
        assert_eq!(outboard.bao_root_blake3, EMPTY_BAO_ROOT_BLAKE3);
        assert_eq!(outboard.total_bytes, 0);
        assert_eq!(outboard.total_chunks, 0);
        assert!(outboard.chunk_hashes.is_empty());
        assert!(verify_ca_bao_16k_v1_outboard(&[], &outboard).is_ok());
    }

    #[test]
    fn ca_bao_16k_v1_multi_chunk_round_trip_and_chunk_proofs() {
        let temp_dir = tempfile::tempdir().unwrap();
        let store = FsCasProofStore::new(temp_dir.path()).unwrap();

        // Test 1-chunk, 2-chunk, 3-chunk (odd trailing promote-unpaired), and 5-chunk payloads.
        for total_len in [
            17_usize,
            CA_BAO_16K_CHUNK_BYTES + 7,
            CA_BAO_16K_CHUNK_BYTES * 2 + 511,
            CA_BAO_16K_CHUNK_BYTES * 4 + 123,
        ] {
            let payload: Vec<u8> = (0..total_len).map(|i| u8::try_from((i * 31 + 7) & 0xff).unwrap()).collect();
            let outboard = store.write_stdout_blob_with_bao(&payload).unwrap();
            assert_eq!(outboard.scheme, CA_BAO_16K_V1_SCHEME);
            assert_eq!(outboard.total_bytes, u64::try_from(total_len).unwrap());
            assert_eq!(outboard.total_chunks, u64::try_from(total_len.div_ceil(CA_BAO_16K_CHUNK_BYTES)).unwrap());
            assert_eq!(outboard.chunk_hashes.len(), total_len.div_ceil(CA_BAO_16K_CHUNK_BYTES));

            let loaded_outboard = store.read_bao_outboard(&outboard.content_blake3).unwrap().unwrap();
            assert_eq!(loaded_outboard, outboard);

            let verified = store.read_strict_bao_verified_stdout_blob(&outboard.content_blake3).unwrap().unwrap();
            assert_eq!(verified, payload);

            for (chunk_idx, chunk_slice) in payload.chunks(CA_BAO_16K_CHUNK_BYTES).enumerate() {
                verify_ca_bao_16k_v1_chunk(&outboard, chunk_idx, chunk_slice).unwrap();
                let mut tampered_chunk = chunk_slice.to_vec();
                tampered_chunk[0] ^= 0x01;
                assert!(verify_ca_bao_16k_v1_chunk(&outboard, chunk_idx, &tampered_chunk).is_err());
            }
        }
    }

    #[test]
    fn ca_bao_16k_v1_tampered_outboard_and_legacy_compat_fail_closed() {
        let temp_dir = tempfile::tempdir().unwrap();
        let store = FsCasProofStore::new(temp_dir.path()).unwrap();

        // Legacy blob without Bao sidecar remains compatible with non-strict verifier,
        // while strict verifier fails closed.
        let legacy_digest = store.write_stdout_blob(b"legacy-stdout-without-bao").unwrap();
        assert_eq!(
            store.read_verified_stdout_blob_with_bao(&legacy_digest).unwrap(),
            Some(b"legacy-stdout-without-bao".to_vec())
        );
        assert!(store.read_strict_bao_verified_stdout_blob(&legacy_digest).is_err());

        // Write a 3-chunk blob with Bao outboard and tamper with outboard metadata on disk.
        let payload = vec![0x5a_u8; CA_BAO_16K_CHUNK_BYTES * 2 + 99];
        let outboard = store.write_stdout_blob_with_bao(&payload).unwrap();
        let outboard_path = store.stdout_bao_outboard_path(&outboard.content_blake3).unwrap();

        // 1. Tamper bao_root_blake3.
        let mut bad_root = outboard.clone();
        bad_root.bao_root_blake3 = hash_bytes_hex(b"wrong-bao-root");
        fs::write(&outboard_path, serde_json::to_vec(&bad_root).unwrap()).unwrap();
        assert!(store.read_verified_stdout_blob_with_bao(&outboard.content_blake3).is_err());

        // 2. Tamper one leaf digest in chunk_hashes.
        let mut bad_leaf = outboard.clone();
        bad_leaf.chunk_hashes[1] = hash_bytes_hex(b"wrong-leaf-hash");
        fs::write(&outboard_path, serde_json::to_vec(&bad_leaf).unwrap()).unwrap();
        assert!(store.read_verified_stdout_blob_with_bao(&outboard.content_blake3).is_err());

        // 3. Tamper scheme.
        let mut bad_scheme: CaBao16kV1Outboard = outboard.clone();
        bad_scheme.scheme = "ca-bao.4k.v0".to_owned();
        assert!(verify_ca_bao_16k_v1_outboard(&payload, &bad_scheme).is_err());

        // 4. Tamper chunk_bytes.
        let mut bad_chunk_size = outboard.clone();
        bad_chunk_size.chunk_bytes = 4_096;
        assert!(verify_ca_bao_16k_v1_outboard(&payload, &bad_chunk_size).is_err());

        // 5. Restore valid outboard and tamper 1 byte of the blob itself -> fail closed.
        fs::write(&outboard_path, serde_json::to_vec(&outboard).unwrap()).unwrap();
        assert_eq!(
            store.read_strict_bao_verified_stdout_blob(&outboard.content_blake3).unwrap(),
            Some(payload.clone())
        );
        let blob_path = store.stdout_blob_path(&outboard.content_blake3).unwrap();
        let mut corrupted_blob = payload;
        corrupted_blob[CA_BAO_16K_CHUNK_BYTES + 10] ^= 0xff;
        fs::write(&blob_path, &corrupted_blob).unwrap();
        assert!(store.read_strict_bao_verified_stdout_blob(&outboard.content_blake3).is_err());
    }
}
