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

/// Environment variable overriding the shared CAS directory for Lattice action proofs.
pub const LATTICE_CAS_DIR_ENV: &str = "LATTICE_CAS_DIR";
/// Default shared CAS directory compatible with `/var/lib/kiln2/cas`.
pub const DEFAULT_KILN2_CAS_DIR: &str = "/var/lib/kiln2/cas";
const STDOUT_BLOB_PREFIX: &str = "lattice-stdout-";
const STDOUT_BLOB_SUFFIX: &str = ".bin";
const BLAKE3_HEX_LEN: usize = 64;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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
        let is_valid_lower_hex = stdout_b3.len() == BLAKE3_HEX_LEN
            && !stdout_b3.bytes().any(|byte| byte.is_ascii_uppercase())
            && blake3::Hash::from_hex(stdout_b3).is_ok();
        if !is_valid_lower_hex {
            return Err(CasProofError::InvalidDigest { field: "stdout_b3" });
        }
        Ok(self.cas_dir.join(format!("{STDOUT_BLOB_PREFIX}{stdout_b3}{STDOUT_BLOB_SUFFIX}")))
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
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }

        if let Err(error) = fs::rename(&temp_path, path) {
            let _ = fs::remove_file(&temp_path);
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

    use super::DEFAULT_KILN2_CAS_DIR;
    use super::FsCasProofStore;
    use super::fs_cas_proof_cache;
    use super::resolve_cas_dir;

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
}
