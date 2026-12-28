//! Track B: Zero-trust Ed25519 + Aspen signed pre-commit proof attestations, pure-Rust 16 KiB
//! Bao-tree chunked BLAKE3 outboards & verified byte-range slicing, failure Bao evidence capture,
//! and live Iroh P2P QUIC + Mantle CA store + Aspen lease-pin (`cas-share` / `cas-pull`).
//!
//! All native Ed25519 signing/verifying uses the Verus-verified primitives in
//! `basalt::ucan::verified` (<1ms, zero subprocess), while Aspen (`aspen receipts sign/verify-signed`
//! and `aspen mantle-coord lease-pin`) and Mantle (`mantle store add-path`, `mantle share`,
//! `mantle pull`) are invoked via bounded, validated CLI adapters.

use std::fs;
use std::io::BufRead as _;
use std::io::BufReader;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use clap::Args;
use serde::Deserialize;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::error::Error;
use crate::error::Result;
use crate::pre_commit::compute_proof_attest_blake3;

/// Wire schema identifier for Ed25519 + optional Aspen signed zero-trust proof envelopes.
pub const PRE_COMMIT_SIGNED_PROOF_SCHEMA: &str = "lattice.pre-commit-signed-proof.v1";

/// Signature algorithm identifier for native Ed25519 over canonical BLAKE3/Bao-bound payloads.
pub const PRE_COMMIT_SIGNATURE_ALG: &str = "ed25519-blake3-v1";

/// Aspen receipt purpose bound to pre-commit proof attestations.
pub const ASPEN_PROOF_PURPOSE: &str = "pre-commit-proof";

/// Chunk size (16 KiB) for pure-Rust Bao-tree chunked BLAKE3 outboards, matching
/// `mantle pull --range` native 16 KiB Bao-tree QUIC range streaming.
pub const BAO_CHUNK_BYTES: usize = 16 * 1024;

/// Wire schema identifier for 16 KiB Bao-tree chunked BLAKE3 outboard manifests.
pub const BAO_MANIFEST_SCHEMA: &str = "lattice.pre-commit-bao-manifest.v1";

/// Wire schema identifier for failure Bao evidence attached to `incidents/last-failure.json`.
pub const FAILURE_BAO_EVIDENCE_SCHEMA: &str = "lattice.pre-commit-failure-bao-evidence.v1";

/// Wire schema identifier for `lattice pre-commit cas-share --json` reports.
pub const PRE_COMMIT_CAS_SHARE_SCHEMA: &str = "lattice.pre-commit-cas-share.v1";

/// Wire schema identifier for `lattice pre-commit cas-pull --json` verification reports.
pub const PRE_COMMIT_CAS_PULL_SCHEMA: &str = "lattice.pre-commit-cas-pull.v1";

/// Wire schema identifier for signed CAS bundle sidecar envelopes (`<bundle>.sig.json`).
pub const PRE_COMMIT_BUNDLE_SIGNATURE_SCHEMA: &str = "lattice.pre-commit-bundle-signature.v1";

const BAO_LEAF_DOMAIN: &[u8] = b"lattice.bao16k.leaf.v1\0";
const BAO_PARENT_DOMAIN: &[u8] = b"lattice.bao16k.parent.v1\0";
const BAO_ROOT_DOMAIN: &[u8] = b"lattice.bao16k.root.v1\0";
const BAO_EMPTY_DOMAIN: &[u8] = b"lattice.bao16k.empty.v1\0";
const NO_MANTLE_CAS_ENV: &str = "LATTICE_NO_MANTLE_CAS";
const DEFAULT_SIGNING_KEY_FILENAME: &str = "precommit-signing-key.ed25519";

/// Zeroizing host Ed25519 signing key material loaded from or atomically created at `0600`.
#[derive(Clone)]
pub struct HostSigningKey {
    secret_seed: Zeroizing<[u8; 32]>,
    public_key: [u8; 32],
}

impl std::fmt::Debug for HostSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSigningKey")
            .field("secret_seed", &"<redacted>")
            .field("public_key_hex", &self.public_key_hex())
            .finish()
    }
}

impl HostSigningKey {
    /// Construct a host signing key from a 32-byte Ed25519 secret seed.
    pub fn from_seed(seed: [u8; 32]) -> Result<Self> {
        let public_key = basalt::ucan::verified::derive_ed25519_public_key(&seed).map_err(|error| Error::Config {
            message: format!("failed to derive Ed25519 public key from seed: {error}"),
        })?;
        Ok(Self {
            secret_seed: Zeroizing::new(seed),
            public_key,
        })
    }

    /// Generate a fresh random 32-byte Ed25519 host signing key.
    pub fn generate() -> Result<Self> {
        let seed: [u8; 32] = rand::random();
        Self::from_seed(seed)
    }

    /// Return the 32-byte Ed25519 verifying (public) key.
    #[must_use]
    pub const fn public_key_bytes(&self) -> [u8; 32] {
        self.public_key
    }

    /// Return the lowercase 64-char hex Ed25519 public key.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        hex::encode(self.public_key)
    }

    /// Sign arbitrary payload bytes using the Verus-verified Ed25519 primitive.
    pub fn sign_bytes(&self, payload: &[u8]) -> Result<[u8; 64]> {
        basalt::ucan::verified::sign_ed25519(self.secret_seed.as_slice(), payload).map_err(|error| Error::Config {
            message: format!("failed to sign payload with Ed25519: {error}"),
        })
    }
}

/// Signed zero-trust pre-commit proof attestation envelope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedProofEnvelope {
    pub schema: String,
    pub tree_oid: String,
    pub workflow_path: String,
    pub workflow_revision: String,
    pub passed_nodes: Vec<String>,
    pub proof_blake3: String,
    pub bao_root_blake3: String,
    pub signature_alg: String,
    pub signer_pubkey_hex: String,
    pub ed25519_signature_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspen_signed_path: Option<String>,
    pub signed_at_epoch_secs: u64,
}

#[derive(Debug, Serialize)]
struct CanonicalProofPayload<'a> {
    schema: &'a str,
    tree_oid: &'a str,
    workflow_path: &'a str,
    workflow_revision: &'a str,
    passed_nodes: &'a [String],
    proof_blake3: &'a str,
    signed_at_epoch_secs: u64,
}

/// Pure-Rust 16 KiB Bao-tree chunked BLAKE3 outboard manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaoChunkManifest {
    pub schema: String,
    pub total_bytes: u64,
    pub chunk_bytes: usize,
    pub root_blake3: String,
    pub chunk_hashes: Vec<String>,
}

/// Failure artifact Bao evidence ready to attach directly to `incidents/last-failure.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailureBaoEvidence {
    pub schema: String,
    pub artifact_path: String,
    pub total_bytes: u64,
    pub bao_root_blake3: String,
    pub bao_chunk_count: usize,
    pub manifest_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mantle_store_path: Option<String>,
    pub preview_slice_range: String,
}

/// Ed25519 (+ optional Aspen) signature sidecar envelope for a shared CAS bundle file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedBundleEnvelope {
    pub schema: String,
    pub bundle_blake3: String,
    pub bao_root_blake3: String,
    pub total_bytes: u64,
    pub signature_alg: String,
    pub signer_pubkey_hex: String,
    pub ed25519_signature_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspen_signed_path: Option<String>,
    pub signed_at_epoch_secs: u64,
}

#[derive(Debug, Serialize)]
struct CanonicalBundleSigPayload<'a> {
    schema: &'a str,
    bundle_blake3: &'a str,
    bao_root_blake3: &'a str,
    total_bytes: u64,
    signed_at_epoch_secs: u64,
}

/// Structured output from `aspen mantle-coord lease-pin --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AspenLeasePinResult {
    pub lease_id: String,
    pub lease_file_path: String,
    pub host: String,
    pub store_path: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Machine-readable report emitted by `lattice pre-commit cas-share --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CasShareReport {
    pub schema: String,
    pub bundle_path: String,
    pub bao_root_blake3: String,
    pub bao_chunk_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mantle_store_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aspen_lease_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iroh_ticket: Option<String>,
    pub signed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer_pubkey_hex: Option<String>,
}

/// Verification metadata returned by `pull_cas_bundle`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CasPullVerification {
    pub schema: String,
    pub source: String,
    pub bundle_path: String,
    pub fetched_via_iroh: bool,
    pub total_bytes: u64,
    pub bao_root_blake3: String,
    pub bao_chunk_count: usize,
    pub bao_verified: bool,
    pub signed: bool,
    pub signature_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer_pubkey_hex: Option<String>,
}

/// CLI arguments for `lattice pre-commit cas-share`.
#[derive(Debug, Clone, Args)]
pub struct PreCommitCasShareArgs {
    /// Optional existing CAS bundle file to share (otherwise caller exports from `--cas-dir`).
    #[arg(long, value_name = "PATH")]
    pub bundle: Option<PathBuf>,

    /// Optional output path for exported CAS bundle.
    #[arg(long, value_name = "PATH")]
    pub out: Option<PathBuf>,

    /// Shared CAS directory used for exporting bundles, Bao manifests, and Aspen lease state.
    #[arg(long, value_name = "DIR")]
    pub cas_dir: Option<PathBuf>,

    /// Compute Bao manifest + Mantle store ingest + optional Aspen lease-pin without blocking on a live Iroh listener.
    #[arg(long)]
    pub no_serve: bool,

    /// Optional bounded serve duration in seconds when publishing via live Iroh QUIC.
    #[arg(long, value_name = "SECS")]
    pub serve_secs: Option<u64>,

    /// Ingest the bundle into the local Mantle CA store via `mantle store add-path --json`.
    #[arg(long)]
    pub mantle_store: bool,

    /// Pin the ingested Mantle store path in Aspen via `aspen mantle-coord lease-pin`.
    #[arg(long)]
    pub lease_pin: bool,

    /// Aspen GC lease TTL in seconds when `--lease-pin` is enabled (default: 86400).
    #[arg(long, default_value_t = 86_400, value_name = "SECS")]
    pub ttl_secs: u64,

    /// Attach a native Ed25519 (and optional Aspen) signature sidecar to the shared bundle.
    #[arg(long)]
    pub sign: bool,

    /// Optional path to the Ed25519 host signing key.
    #[arg(long, value_name = "PATH")]
    pub key: Option<PathBuf>,

    /// Emit machine-readable JSON (`lattice.pre-commit-cas-share.v1`).
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice pre-commit cas-pull`.
#[derive(Debug, Clone, Args)]
pub struct PreCommitCasPullArgs {
    /// Iroh `BlobTicket` (starting with `blob`) or local CAS bundle file path.
    pub source: String,

    /// Destination path for the verified local bundle file.
    #[arg(long, value_name = "PATH")]
    pub out: Option<PathBuf>,

    /// Shared CAS directory for staging pulled bundles.
    #[arg(long, value_name = "DIR")]
    pub cas_dir: Option<PathBuf>,

    /// Optional byte range `<offset>:<len>` passed to `mantle pull --range`.
    #[arg(long, value_name = "OFFSET:LEN")]
    pub range: Option<String>,

    /// Fail closed unless a valid Ed25519 signature envelope is present and verified.
    #[arg(long)]
    pub require_signed: bool,

    /// Trusted Ed25519 signer public key hex (repeatable; fail closed if signer not in allowlist).
    #[arg(long = "trusted-pubkey", value_name = "HEX")]
    pub trusted_pubkey: Vec<String>,

    /// Expected 64-char hex Bao Merkle root BLAKE3 digest (fail closed on mismatch).
    #[arg(long, value_name = "HEX")]
    pub expected_bao_root: Option<String>,

    /// Emit machine-readable JSON (`lattice.pre-commit-cas-pull.v1`).
    #[arg(long)]
    pub json: bool,
}

// ============================================================================
// Capability 1: Native Ed25519 + Aspen Signed Zero-Trust Proof Attestations
// ============================================================================

/// Resolve the default host Ed25519 signing key path:
/// `$XDG_STATE_HOME/lattice/precommit-signing-key.ed25519` or
/// `$HOME/.local/state/lattice/precommit-signing-key.ed25519`.
pub fn resolve_default_signing_key_path() -> Result<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg)
            .join("lattice")
            .join(DEFAULT_SIGNING_KEY_FILENAME));
    }
    let home = home::home_dir().ok_or_else(|| Error::Config {
        message: "unable to resolve default Ed25519 signing key path (set XDG_STATE_HOME or pass --key)".to_owned(),
    })?;
    Ok(home
        .join(".local")
        .join("state")
        .join("lattice")
        .join(DEFAULT_SIGNING_KEY_FILENAME))
}

/// Load an existing Ed25519 host signing key or atomically create a new one (`0700` dir, `0600` file).
///
/// Refuses symlinks fail-closed and handles concurrent creation races without clobbering.
pub fn load_or_create_host_signing_key(key_path: Option<&Path>) -> Result<(PathBuf, HostSigningKey)> {
    let resolved = match key_path {
        Some(path) if !path.as_os_str().is_empty() => path.to_path_buf(),
        _ => resolve_default_signing_key_path()?,
    };

    if let Ok(meta) = fs::symlink_metadata(&resolved) {
        if meta.file_type().is_symlink() {
            return Err(Error::Config {
                message: format!(
                    "refusing to read Ed25519 signing key from symlink {}",
                    resolved.display()
                ),
            });
        }
        if !meta.is_file() {
            return Err(Error::Config {
                message: format!(
                    "Ed25519 signing key path {} is not a regular file",
                    resolved.display()
                ),
            });
        }
        let key = read_signing_key_file(&resolved)?;
        return Ok((resolved, key));
    }

    if let Some(parent) = resolved.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_0700(parent)?;
    }

    let generated = HostSigningKey::generate()?;
    let encoded_seed = Zeroizing::new(format!("{}\n", hex::encode(generated.secret_seed.as_slice())));

    match create_new_file_0600(&resolved, encoded_seed.as_bytes()) {
        Ok(()) => Ok((resolved, generated)),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            // Concurrent process won the race; load the winner's key cleanly.
            let key = read_signing_key_file(&resolved)?;
            Ok((resolved, key))
        }
        Err(source) => Err(Error::Io { source }),
    }
}

fn read_signing_key_file(path: &Path) -> Result<HostSigningKey> {
    let meta = fs::symlink_metadata(path).map_err(|source| Error::Io { source })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::Config {
            message: format!("refusing non-regular Ed25519 key file {}", path.display()),
        });
    }
    let raw = Zeroizing::new(fs::read(path).map_err(|source| Error::Io { source })?);
    let seed: [u8; 32] = if raw.len() == 32 {
        raw.as_slice().try_into().map_err(|_| Error::Config {
            message: format!("invalid 32-byte Ed25519 key in {}", path.display()),
        })?
    } else {
        let text = std::str::from_utf8(&raw).map_err(|_| Error::Config {
            message: format!("Ed25519 signing key {} is not valid UTF-8 hex", path.display()),
        })?;
        let trimmed = text.trim();
        let decoded = Zeroizing::new(hex::decode(trimmed).map_err(|error| Error::Config {
            message: format!("invalid hex Ed25519 key in {}: {error}", path.display()),
        })?);
        decoded.as_slice().try_into().map_err(|_| Error::Config {
            message: format!(
                "invalid Ed25519 key length in {} (expected 32 bytes / 64 hex chars)",
                path.display()
            ),
        })?
    };
    HostSigningKey::from_seed(seed)
}

/// Build the deterministic canonical JSON payload signed by Ed25519, Bao-hashed, and optionally
/// submitted to `aspen receipts sign`.
pub fn canonical_proof_payload_bytes(
    tree_oid: &str,
    workflow_path: &str,
    workflow_revision: &str,
    passed_nodes: &[String],
    proof_blake3: &str,
    signed_at_epoch_secs: u64,
) -> Result<Vec<u8>> {
    let payload = CanonicalProofPayload {
        schema: PRE_COMMIT_SIGNED_PROOF_SCHEMA,
        tree_oid,
        workflow_path,
        workflow_revision,
        passed_nodes,
        proof_blake3,
        signed_at_epoch_secs,
    };
    serde_json::to_vec(&payload).map_err(|error| Error::Config {
        message: format!("failed to serialize canonical signed proof payload: {error}"),
    })
}

/// Sign a pre-commit proof attestation using the native Ed25519 host key (and optionally Aspen
/// `aspen receipts sign --purpose pre-commit-proof` when `aspen_sign` is true and `aspen` is in PATH).
pub fn sign_proof_payload(
    tree_oid: &str,
    workflow_path: &str,
    workflow_revision: &str,
    passed_nodes: &[String],
    proof_blake3: &str,
    key_path: Option<&Path>,
    aspen_sign: bool,
    aspen_out_dir: Option<&Path>,
) -> Result<SignedProofEnvelope> {
    if tree_oid.trim().is_empty() || workflow_path.trim().is_empty() || workflow_revision.trim().is_empty() {
        return Err(Error::Config {
            message: "tree_oid, workflow_path, and workflow_revision must all be non-empty".to_owned(),
        });
    }

    let expected_proof = compute_proof_attest_blake3(tree_oid, workflow_path, workflow_revision, passed_nodes);
    if proof_blake3 != expected_proof {
        return Err(Error::Config {
            message: format!(
                "proof_blake3 mismatch: caller provided '{proof_blake3}', expected canonical '{expected_proof}'"
            ),
        });
    }

    let (resolved_key_path, signing_key) = load_or_create_host_signing_key(key_path)?;
    let signed_at_epoch_secs = current_epoch_secs();
    let payload_bytes = canonical_proof_payload_bytes(
        tree_oid,
        workflow_path,
        workflow_revision,
        passed_nodes,
        proof_blake3,
        signed_at_epoch_secs,
    )?;

    let bao_manifest = compute_bao_manifest(&payload_bytes);
    let signature = signing_key.sign_bytes(&payload_bytes)?;

    let aspen_signed_path = if aspen_sign {
        let out_dir = match aspen_out_dir {
            Some(dir) => dir.to_path_buf(),
            None => resolved_key_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("aspen-receipts"),
        };
        maybe_sign_with_aspen(&payload_bytes, &bao_manifest.root_blake3, &out_dir)?
    } else {
        None
    };

    Ok(SignedProofEnvelope {
        schema: PRE_COMMIT_SIGNED_PROOF_SCHEMA.to_owned(),
        tree_oid: tree_oid.to_owned(),
        workflow_path: workflow_path.to_owned(),
        workflow_revision: workflow_revision.to_owned(),
        passed_nodes: passed_nodes.to_vec(),
        proof_blake3: proof_blake3.to_owned(),
        bao_root_blake3: bao_manifest.root_blake3,
        signature_alg: PRE_COMMIT_SIGNATURE_ALG.to_owned(),
        signer_pubkey_hex: signing_key.public_key_hex(),
        ed25519_signature_hex: hex::encode(signature),
        aspen_signed_path,
        signed_at_epoch_secs,
    })
}

/// Verify a [`SignedProofEnvelope`] fail-closed.
///
/// Recomputes `proof_blake3`, canonical payload bytes, and 16 KiB Bao root `bao_root_blake3`;
/// verifies the Ed25519 signature; enforces `trusted_pubkeys_hex` allowlist when non-empty; and
/// when `verify_aspen` is true, verifies the Aspen signed receipt (`aspen receipts verify-signed
/// --purpose pre-commit-proof`) and its binding to the exact canonical payload.
///
/// Returns `Ok(true)` ONLY when every enabled cryptographic and trust check passes.
pub fn verify_signed_proof_envelope(
    env: &SignedProofEnvelope,
    trusted_pubkeys_hex: &[String],
    verify_aspen: bool,
) -> Result<bool> {
    if env.schema != PRE_COMMIT_SIGNED_PROOF_SCHEMA || env.signature_alg != PRE_COMMIT_SIGNATURE_ALG {
        return Ok(false);
    }
    if env.tree_oid.trim().is_empty()
        || env.workflow_path.trim().is_empty()
        || env.workflow_revision.trim().is_empty()
    {
        return Ok(false);
    }

    let expected_proof = compute_proof_attest_blake3(
        &env.tree_oid,
        &env.workflow_path,
        &env.workflow_revision,
        &env.passed_nodes,
    );
    if env.proof_blake3 != expected_proof {
        return Ok(false);
    }

    let payload_bytes = canonical_proof_payload_bytes(
        &env.tree_oid,
        &env.workflow_path,
        &env.workflow_revision,
        &env.passed_nodes,
        &env.proof_blake3,
        env.signed_at_epoch_secs,
    )?;

    let bao_manifest = compute_bao_manifest(&payload_bytes);
    if env.bao_root_blake3 != bao_manifest.root_blake3 {
        return Ok(false);
    }

    if !is_canonical_hex(&env.signer_pubkey_hex, 64) || !is_canonical_hex(&env.ed25519_signature_hex, 128) {
        return Ok(false);
    }

    if !trusted_pubkeys_hex.is_empty() && !is_pubkey_trusted(&env.signer_pubkey_hex, trusted_pubkeys_hex) {
        return Ok(false);
    }

    let Ok(pubkey_bytes) = hex::decode(&env.signer_pubkey_hex) else {
        return Ok(false);
    };
    let Ok(sig_bytes) = hex::decode(&env.ed25519_signature_hex) else {
        return Ok(false);
    };

    let sig_ok = basalt::ucan::verified::verify_ed25519_signature(&pubkey_bytes, &payload_bytes, &sig_bytes)
        .unwrap_or(false);
    if !sig_ok {
        return Ok(false);
    }

    if verify_aspen {
        let Some(aspen_path_str) = env.aspen_signed_path.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(false);
        };
        let aspen_ok = verify_aspen_signed_receipt(Path::new(aspen_path_str), &payload_bytes)?;
        if !aspen_ok {
            return Ok(false);
        }
    }

    Ok(true)
}

fn maybe_sign_with_aspen(payload_bytes: &[u8], bao_root_hex: &str, out_dir: &Path) -> Result<Option<String>> {
    let Ok(aspen_bin) = which::which("aspen") else {
        return Ok(None);
    };
    ensure_dir_0700(out_dir)?;

    let prefix = &bao_root_hex[..bao_root_hex.len().min(16)];
    let out_path = out_dir.join(format!("proof-{prefix}.aspen.signed"));
    let tmp_payload = unique_temp_path(out_dir, "aspen-payload", "json");

    create_new_file_0600(&tmp_payload, payload_bytes).map_err(|source| Error::Io { source })?;

    let output = Command::new(&aspen_bin)
        .args(["receipts", "sign", "--out"])
        .arg(&out_path)
        .args(["--purpose", ASPEN_PROOF_PURPOSE])
        .arg(&tmp_payload)
        .output();

    let _ = fs::remove_file(&tmp_payload);

    let output = output.map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(Error::Config {
            message: format!(
                "aspen receipts sign failed (status {}): {} {}",
                output.status,
                stderr.trim(),
                stdout.trim()
            ),
        });
    }

    set_file_mode_0600(&out_path)?;
    Ok(Some(out_path.display().to_string()))
}

fn verify_aspen_signed_receipt(signed_path: &Path, expected_payload_bytes: &[u8]) -> Result<bool> {
    let Ok(meta) = fs::symlink_metadata(signed_path) else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(false);
    }

    let aspen_bin = which::which("aspen").map_err(|_| Error::Config {
        message: "aspen binary not found in PATH while Aspen receipt verification was requested".to_owned(),
    })?;

    let output = Command::new(&aspen_bin)
        .args(["receipts", "verify-signed", "--purpose", ASPEN_PROOF_PURPOSE])
        .arg(signed_path)
        .output()
        .map_err(|source| Error::Io { source })?;

    if !output.status.success() {
        return Ok(false);
    }

    // Bind the verified Aspen signed receipt to the exact canonical JSON payload so a valid
    // Aspen receipt from another proof cannot be substituted.
    let expected_value: serde_json::Value =
        serde_json::from_slice(expected_payload_bytes).map_err(|error| Error::Config {
            message: format!("canonical payload is not valid JSON: {error}"),
        })?;
    let signed_content = fs::read_to_string(signed_path).map_err(|source| Error::Io { source })?;
    let Some(embedded_json) = extract_aspen_subject_json(&signed_content) else {
        return Ok(false);
    };
    let Ok(actual_value) = serde_json::from_str::<serde_json::Value>(embedded_json) else {
        return Ok(false);
    };
    Ok(actual_value == expected_value)
}

fn extract_aspen_subject_json(signed_content: &str) -> Option<&str> {
    let subject_start = signed_content.find("<subject ")?;
    let rest = &signed_content[subject_start..];
    let json_start = rest.find('{')?;
    let json_slice = &rest[json_start..];
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in json_slice.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&json_slice[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

// ============================================================================
// Capability 2: Pure-Rust 16 KiB Bao-Tree Chunked BLAKE3 Outboard & Slicing
// ============================================================================

fn bao_leaf_digest(chunk_index: u64, chunk: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(BAO_LEAF_DOMAIN);
    hasher.update(&chunk_index.to_le_bytes());
    hasher.update(&(chunk.len() as u64).to_le_bytes());
    hasher.update(chunk);
    *hasher.finalize().as_bytes()
}

fn bao_parent_digest(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(BAO_PARENT_DOMAIN);
    hasher.update(left);
    hasher.update(right);
    *hasher.finalize().as_bytes()
}

fn fold_bao_root(total_bytes: u64, leaf_digests: &[[u8; 32]]) -> String {
    if total_bytes == 0 && leaf_digests.is_empty() {
        return blake3::hash(BAO_EMPTY_DOMAIN).to_hex().to_string();
    }
    let mut level: Vec<[u8; 32]> = leaf_digests.to_vec();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            if pair.len() == 2 {
                next.push(bao_parent_digest(&pair[0], &pair[1]));
            } else {
                next.push(pair[0]);
            }
        }
        level = next;
    }
    let top = level[0];
    let mut root_hasher = blake3::Hasher::new();
    root_hasher.update(BAO_ROOT_DOMAIN);
    root_hasher.update(&total_bytes.to_le_bytes());
    root_hasher.update(&(leaf_digests.len() as u64).to_le_bytes());
    root_hasher.update(&top);
    root_hasher.finalize().to_hex().to_string()
}

/// Build a deterministic 16 KiB binary BLAKE3 Bao-tree outboard manifest over `data`.
#[must_use]
pub fn compute_bao_manifest(data: &[u8]) -> BaoChunkManifest {
    let total_bytes = data.len() as u64;
    if data.is_empty() {
        return BaoChunkManifest {
            schema: BAO_MANIFEST_SCHEMA.to_owned(),
            total_bytes: 0,
            chunk_bytes: BAO_CHUNK_BYTES,
            root_blake3: fold_bao_root(0, &[]),
            chunk_hashes: Vec::new(),
        };
    }

    let mut leaf_digests = Vec::with_capacity(data.len().div_ceil(BAO_CHUNK_BYTES));
    let mut chunk_hashes = Vec::with_capacity(data.len().div_ceil(BAO_CHUNK_BYTES));
    for (idx, chunk) in data.chunks(BAO_CHUNK_BYTES).enumerate() {
        let digest = bao_leaf_digest(idx as u64, chunk);
        leaf_digests.push(digest);
        chunk_hashes.push(hex::encode(digest));
    }

    let root_blake3 = fold_bao_root(total_bytes, &leaf_digests);
    BaoChunkManifest {
        schema: BAO_MANIFEST_SCHEMA.to_owned(),
        total_bytes,
        chunk_bytes: BAO_CHUNK_BYTES,
        root_blake3,
        chunk_hashes,
    }
}

/// Streamingly compute a 16 KiB Bao-tree chunked BLAKE3 manifest from any [`std::io::Read`].
pub fn compute_bao_manifest_from_reader<R: std::io::Read>(reader: &mut R) -> Result<BaoChunkManifest> {
    let mut buf = vec![0u8; BAO_CHUNK_BYTES];
    let mut leaf_digests = Vec::new();
    let mut chunk_hashes = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut chunk_index: u64 = 0;

    loop {
        let mut filled = 0usize;
        while filled < BAO_CHUNK_BYTES {
            let n = reader
                .read(&mut buf[filled..])
                .map_err(|source| Error::Io { source })?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        let digest = bao_leaf_digest(chunk_index, &buf[..filled]);
        leaf_digests.push(digest);
        chunk_hashes.push(hex::encode(digest));
        total_bytes = total_bytes.checked_add(filled as u64).ok_or_else(|| Error::Config {
            message: "Bao manifest byte counter overflow".to_owned(),
        })?;
        chunk_index += 1;
    }

    let root_blake3 = fold_bao_root(total_bytes, &leaf_digests);
    Ok(BaoChunkManifest {
        schema: BAO_MANIFEST_SCHEMA.to_owned(),
        total_bytes,
        chunk_bytes: BAO_CHUNK_BYTES,
        root_blake3,
        chunk_hashes,
    })
}

/// Verify an arbitrary chunk-aligned slice (`offset % BAO_CHUNK_BYTES == 0`) against
/// `manifest.chunk_hashes` AND re-verify that `manifest.chunk_hashes` folds up to
/// `manifest.root_blake3`. Rejects any single-bit corruption or alignment violation fail-closed.
pub fn verify_bao_slice(manifest: &BaoChunkManifest, offset: u64, slice: &[u8]) -> Result<()> {
    if manifest.schema != BAO_MANIFEST_SCHEMA {
        return Err(Error::Config {
            message: format!(
                "invalid Bao manifest schema '{}' (expected '{}')",
                manifest.schema, BAO_MANIFEST_SCHEMA
            ),
        });
    }
    if manifest.chunk_bytes != BAO_CHUNK_BYTES {
        return Err(Error::Config {
            message: format!(
                "unsupported Bao chunk size {} (expected {BAO_CHUNK_BYTES})",
                manifest.chunk_bytes
            ),
        });
    }

    let expected_chunks: usize = if manifest.total_bytes == 0 {
        0
    } else {
        usize::try_from(manifest.total_bytes.div_ceil(BAO_CHUNK_BYTES as u64)).map_err(|_| Error::Config {
            message: "Bao chunk count exceeds addressable usize".to_owned(),
        })?
    };
    if manifest.chunk_hashes.len() != expected_chunks {
        return Err(Error::Config {
            message: format!(
                "Bao manifest chunk count mismatch: manifest has {}, expected {expected_chunks} for {} bytes",
                manifest.chunk_hashes.len(),
                manifest.total_bytes
            ),
        });
    }

    let mut leaf_digests = Vec::with_capacity(manifest.chunk_hashes.len());
    for (idx, hex_digest) in manifest.chunk_hashes.iter().enumerate() {
        if !is_canonical_hex(hex_digest, 64) {
            return Err(Error::Config {
                message: format!("invalid canonical 64-char hex chunk hash at index {idx}"),
            });
        }
        let decoded = hex::decode(hex_digest).map_err(|error| Error::Config {
            message: format!("invalid hex chunk hash at index {idx}: {error}"),
        })?;
        let arr: [u8; 32] = decoded.try_into().map_err(|_| Error::Config {
            message: format!("chunk hash at index {idx} is not 32 bytes"),
        })?;
        leaf_digests.push(arr);
    }

    let recomputed_root = fold_bao_root(manifest.total_bytes, &leaf_digests);
    if recomputed_root != manifest.root_blake3 {
        return Err(Error::Config {
            message: format!(
                "Bao manifest root mismatch: manifest claims '{}', folded chunk hashes yield '{recomputed_root}'",
                manifest.root_blake3
            ),
        });
    }

    let chunk_u64 = BAO_CHUNK_BYTES as u64;
    if !offset.is_multiple_of(chunk_u64) {
        return Err(Error::Config {
            message: format!("Bao slice offset {offset} is not aligned to {BAO_CHUNK_BYTES}-byte chunks"),
        });
    }

    let end = offset.checked_add(slice.len() as u64).ok_or_else(|| Error::Config {
        message: "Bao slice offset + len overflow".to_owned(),
    })?;
    if end > manifest.total_bytes {
        return Err(Error::Config {
            message: format!(
                "Bao slice [{offset}..{end}) exceeds manifest total_bytes {}",
                manifest.total_bytes
            ),
        });
    }

    if slice.is_empty() {
        if manifest.total_bytes == 0 && offset == 0 {
            return Ok(());
        }
        return Err(Error::Config {
            message: "empty Bao slice is only valid for an empty (0-byte) artifact".to_owned(),
        });
    }

    if end < manifest.total_bytes && !slice.len().is_multiple_of(BAO_CHUNK_BYTES) {
        return Err(Error::Config {
            message: format!(
                "non-EOF Bao slice length {} must be a multiple of {BAO_CHUNK_BYTES} bytes",
                slice.len()
            ),
        });
    }

    let start_chunk = usize::try_from(offset / chunk_u64).map_err(|_| Error::Config {
        message: "Bao start chunk index overflow".to_owned(),
    })?;
    for (rel_idx, chunk) in slice.chunks(BAO_CHUNK_BYTES).enumerate() {
        let chunk_idx = start_chunk + rel_idx;
        let expected = leaf_digests.get(chunk_idx).ok_or_else(|| Error::Config {
            message: format!("Bao chunk index {chunk_idx} out of bounds"),
        })?;
        let actual = bao_leaf_digest(chunk_idx as u64, chunk);
        if actual != *expected {
            return Err(Error::Config {
                message: format!(
                    "Bao chunk {chunk_idx} verification failed (expected {}, got {})",
                    hex::encode(expected),
                    hex::encode(actual)
                ),
            });
        }
    }

    Ok(())
}

/// Compute a 16 KiB Bao manifest for `artifact_path`, atomically write `<store_dir>/bao-manifests/<root_prefix>.json`
/// (`0600`), best-effort ingest into the local Mantle CA store (unless `LATTICE_NO_MANTLE_CAS=1`),
/// and return [`FailureBaoEvidence`] ready to attach to `incidents/last-failure.json`.
pub fn write_bao_evidence_for_file(
    store_dir: &Path,
    artifact_path: &Path,
    preview_max_bytes: usize,
) -> Result<FailureBaoEvidence> {
    let meta = fs::symlink_metadata(artifact_path).map_err(|source| Error::Io { source })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::Config {
            message: format!(
                "refusing to generate Bao evidence for symlink or non-file {}",
                artifact_path.display()
            ),
        });
    }

    let mut file = fs::File::open(artifact_path).map_err(|source| Error::Io { source })?;
    let manifest = compute_bao_manifest_from_reader(&mut file)?;

    ensure_dir_0700(store_dir)?;
    let manifests_dir = store_dir.join("bao-manifests");
    ensure_dir_0700(&manifests_dir)?;

    let root_prefix = &manifest.root_blake3[..manifest.root_blake3.len().min(16)];
    let manifest_path = manifests_dir.join(format!("{root_prefix}.json"));
    write_json_atomic_0600(&manifest_path, &manifest)?;

    let mantle_store_path = if std::env::var(NO_MANTLE_CAS_ENV).as_deref() == Ok("1") {
        None
    } else {
        let mantle_state = store_dir.join("mantle-state");
        ingest_mantle_store_path(artifact_path, Some(&mantle_state)).ok()
    };

    let preview_len = manifest.total_bytes.min(preview_max_bytes as u64);
    let preview_slice_range = format!("0:{preview_len}");

    Ok(FailureBaoEvidence {
        schema: FAILURE_BAO_EVIDENCE_SCHEMA.to_owned(),
        artifact_path: artifact_path.display().to_string(),
        total_bytes: manifest.total_bytes,
        bao_root_blake3: manifest.root_blake3,
        bao_chunk_count: manifest.chunk_hashes.len(),
        manifest_path: manifest_path.display().to_string(),
        mantle_store_path,
        preview_slice_range,
    })
}

// ============================================================================
// Capability 3: Live Iroh P2P QUIC + Mantle CA Store + Aspen Lease-Pin
// ============================================================================

/// Sign raw CAS bundle bytes with the host Ed25519 key (and optionally Aspen receipt).
pub fn sign_bundle_bytes(
    bundle_bytes: &[u8],
    key_path: Option<&Path>,
    aspen_sign: bool,
    aspen_out_dir: Option<&Path>,
) -> Result<SignedBundleEnvelope> {
    let (resolved_key_path, signing_key) = load_or_create_host_signing_key(key_path)?;
    let manifest = compute_bao_manifest(bundle_bytes);
    let bundle_blake3 = blake3::hash(bundle_bytes).to_hex().to_string();
    let signed_at_epoch_secs = current_epoch_secs();

    let payload = CanonicalBundleSigPayload {
        schema: PRE_COMMIT_BUNDLE_SIGNATURE_SCHEMA,
        bundle_blake3: &bundle_blake3,
        bao_root_blake3: &manifest.root_blake3,
        total_bytes: manifest.total_bytes,
        signed_at_epoch_secs,
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|error| Error::Config {
        message: format!("failed to serialize canonical bundle signature payload: {error}"),
    })?;
    let sig = signing_key.sign_bytes(&payload_bytes)?;

    let aspen_signed_path = if aspen_sign {
        let out_dir = match aspen_out_dir {
            Some(dir) => dir.to_path_buf(),
            None => resolved_key_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("aspen-receipts"),
        };
        maybe_sign_with_aspen(&payload_bytes, &manifest.root_blake3, &out_dir)?
    } else {
        None
    };

    Ok(SignedBundleEnvelope {
        schema: PRE_COMMIT_BUNDLE_SIGNATURE_SCHEMA.to_owned(),
        bundle_blake3,
        bao_root_blake3: manifest.root_blake3,
        total_bytes: manifest.total_bytes,
        signature_alg: PRE_COMMIT_SIGNATURE_ALG.to_owned(),
        signer_pubkey_hex: signing_key.public_key_hex(),
        ed25519_signature_hex: hex::encode(sig),
        aspen_signed_path,
        signed_at_epoch_secs,
    })
}

/// Verify a [`SignedBundleEnvelope`] against exact bundle bytes and optional trusted pubkey list.
pub fn verify_signed_bundle_envelope(
    bundle_bytes: &[u8],
    envelope: &SignedBundleEnvelope,
    trusted_pubkeys_hex: &[String],
) -> Result<bool> {
    if envelope.schema != PRE_COMMIT_BUNDLE_SIGNATURE_SCHEMA || envelope.signature_alg != PRE_COMMIT_SIGNATURE_ALG {
        return Ok(false);
    }
    let actual_blake3 = blake3::hash(bundle_bytes).to_hex().to_string();
    if envelope.bundle_blake3 != actual_blake3 {
        return Ok(false);
    }
    let manifest = compute_bao_manifest(bundle_bytes);
    if envelope.bao_root_blake3 != manifest.root_blake3 || envelope.total_bytes != manifest.total_bytes {
        return Ok(false);
    }
    if !is_canonical_hex(&envelope.signer_pubkey_hex, 64) || !is_canonical_hex(&envelope.ed25519_signature_hex, 128) {
        return Ok(false);
    }
    if !trusted_pubkeys_hex.is_empty() && !is_pubkey_trusted(&envelope.signer_pubkey_hex, trusted_pubkeys_hex) {
        return Ok(false);
    }

    let payload = CanonicalBundleSigPayload {
        schema: PRE_COMMIT_BUNDLE_SIGNATURE_SCHEMA,
        bundle_blake3: &envelope.bundle_blake3,
        bao_root_blake3: &envelope.bao_root_blake3,
        total_bytes: envelope.total_bytes,
        signed_at_epoch_secs: envelope.signed_at_epoch_secs,
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|error| Error::Config {
        message: format!("failed to serialize canonical bundle signature payload: {error}"),
    })?;
    let Ok(pubkey_bytes) = hex::decode(&envelope.signer_pubkey_hex) else {
        return Ok(false);
    };
    let Ok(sig_bytes) = hex::decode(&envelope.ed25519_signature_hex) else {
        return Ok(false);
    };
    Ok(
        basalt::ucan::verified::verify_ed25519_signature(&pubkey_bytes, &payload_bytes, &sig_bytes)
            .unwrap_or(false),
    )
}

/// Ingest a local file into Mantle's local CA store via `mantle store add-path --json`.
pub fn ingest_mantle_store_path(artifact_path: &Path, state_dir: Option<&Path>) -> Result<String> {
    let mantle_bin = which::which("mantle").map_err(|_| Error::Config {
        message: "mantle binary not found in PATH".to_owned(),
    })?;
    let mut cmd = Command::new(mantle_bin);
    cmd.args(["store", "add-path", "--json"]);
    if let Some(dir) = state_dir {
        ensure_dir_0700(dir)?;
        cmd.arg("--state-dir").arg(dir);
    }
    cmd.arg(artifact_path);

    let output = cmd.output().map_err(|source| Error::Io { source })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(Error::Config {
            message: format!(
                "mantle store add-path failed (status {}): {} {}",
                output.status,
                stderr.trim(),
                stdout.trim()
            ),
        });
    }

    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| Error::Config {
        message: format!("failed to parse mantle store add-path JSON: {error}"),
    })?;
    parsed
        .get("store_path")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| Error::Config {
            message: "mantle store add-path JSON missing 'store_path'".to_owned(),
        })
}

/// Pin a Mantle store path in Aspen via `aspen mantle-coord lease-pin --json`.
pub fn pin_mantle_store_lease(
    state_root: &Path,
    lease_id: &str,
    host: &str,
    store_path: &str,
    now_ms: u64,
    ttl_ms: u64,
) -> Result<AspenLeasePinResult> {
    if lease_id.trim().is_empty() || host.trim().is_empty() || store_path.trim().is_empty() {
        return Err(Error::Config {
            message: "lease_id, host, and store_path must be non-empty".to_owned(),
        });
    }
    let aspen_bin = which::which("aspen").map_err(|_| Error::Config {
        message: "aspen binary not found in PATH for mantle-coord lease-pin".to_owned(),
    })?;
    ensure_dir_0700(state_root)?;

    let output = Command::new(aspen_bin)
        .args(["mantle-coord", "lease-pin", "--state-root"])
        .arg(state_root)
        .args(["--lease-id", lease_id, "--host", host, "--path", store_path])
        .args(["--now-ms", &now_ms.to_string(), "--ttl-ms", &ttl_ms.to_string(), "--json"])
        .output()
        .map_err(|source| Error::Io { source })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(Error::Config {
            message: format!(
                "aspen mantle-coord lease-pin failed (status {}): {} {}",
                output.status,
                stderr.trim(),
                stdout.trim()
            ),
        });
    }

    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| Error::Config {
        message: format!("failed to parse aspen lease-pin JSON: {error}"),
    })?;
    let lease_file_path = parsed
        .get("path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let lease = parsed.get("lease");
    let created_at_ms = lease
        .and_then(|l| l.get("created_at_ms"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(now_ms);
    let expires_at_ms = lease
        .and_then(|l| l.get("expires_at_ms"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| now_ms.saturating_add(ttl_ms));

    Ok(AspenLeasePinResult {
        lease_id: lease_id.to_owned(),
        lease_file_path,
        host: host.to_owned(),
        store_path: store_path.to_owned(),
        created_at_ms,
        expires_at_ms,
    })
}

/// Share a local CAS bundle: compute its 16 KiB Bao manifest, optionally sign with Ed25519 (+ Aspen),
/// optionally ingest into Mantle CA store, optionally pin an Aspen GC lease, and unless `--no-serve`,
/// publish via live `mantle share --json` to mint an Iroh P2P QUIC `BlobTicket`.
pub fn share_cas_bundle(args: &PreCommitCasShareArgs, bundle_path: &Path) -> Result<CasShareReport> {
    let meta = fs::symlink_metadata(bundle_path).map_err(|source| Error::Io { source })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::Config {
            message: format!(
                "refusing to share symlink or non-file bundle {}",
                bundle_path.display()
            ),
        });
    }

    let bundle_bytes = fs::read(bundle_path).map_err(|source| Error::Io { source })?;
    let manifest = compute_bao_manifest(&bundle_bytes);
    let bao_sidecar_path = sidecar_path_for(bundle_path, "bao.json");
    write_json_atomic_0600(&bao_sidecar_path, &manifest)?;

    let base_state_dir = args
        .cas_dir
        .clone()
        .or_else(|| bundle_path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let (signed, signer_pubkey_hex) = if args.sign {
        let aspen_dir = base_state_dir.join("aspen-receipts");
        let sig_env = sign_bundle_bytes(&bundle_bytes, args.key.as_deref(), true, Some(&aspen_dir))?;
        let sig_sidecar_path = sidecar_path_for(bundle_path, "sig.json");
        write_json_atomic_0600(&sig_sidecar_path, &sig_env)?;
        (true, Some(sig_env.signer_pubkey_hex))
    } else {
        (false, None)
    };

    let mantle_store_path = if args.mantle_store || args.lease_pin {
        let mantle_state = base_state_dir.join("mantle-state");
        Some(ingest_mantle_store_path(bundle_path, Some(&mantle_state))?)
    } else {
        None
    };

    let aspen_lease_id = if args.lease_pin {
        let store_path = mantle_store_path.as_deref().ok_or_else(|| Error::Config {
            message: "--lease-pin requires Mantle store ingestion".to_owned(),
        })?;
        let lease_id = format!("lattice-cas-{}", &manifest.root_blake3[..16]);
        let host = current_hostname();
        let aspen_state = base_state_dir.join("aspen-state");
        let now_ms = current_epoch_millis();
        let ttl_ms = args.ttl_secs.max(1).saturating_mul(1_000);
        let pinned = pin_mantle_store_lease(&aspen_state, &lease_id, &host, store_path, now_ms, ttl_ms)?;
        Some(pinned.lease_id)
    } else {
        None
    };

    let iroh_ticket = if args.no_serve {
        None
    } else {
        let (ticket, mut child) = spawn_mantle_share_and_read_ticket(bundle_path)?;
        if let Some(secs) = args.serve_secs {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < deadline {
                if child.try_wait().map_err(|source| Error::Io { source })?.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        } else {
            let report = CasShareReport {
                schema: PRE_COMMIT_CAS_SHARE_SCHEMA.to_owned(),
                bundle_path: bundle_path.display().to_string(),
                bao_root_blake3: manifest.root_blake3.clone(),
                bao_chunk_count: manifest.chunk_hashes.len(),
                mantle_store_path: mantle_store_path.clone(),
                aspen_lease_id: aspen_lease_id.clone(),
                iroh_ticket: Some(ticket.clone()),
                signed,
                signer_pubkey_hex: signer_pubkey_hex.clone(),
            };
            emit_cas_share_report(&report, args.json)?;
            let _ = child.wait();
            return Ok(report);
        }
        Some(ticket)
    };

    Ok(CasShareReport {
        schema: PRE_COMMIT_CAS_SHARE_SCHEMA.to_owned(),
        bundle_path: bundle_path.display().to_string(),
        bao_root_blake3: manifest.root_blake3,
        bao_chunk_count: manifest.chunk_hashes.len(),
        mantle_store_path,
        aspen_lease_id,
        iroh_ticket,
        signed,
        signer_pubkey_hex,
    })
}

/// CLI entrypoint for `lattice pre-commit cas-share` when given an exported or existing bundle path.
///
/// Emits `lattice.pre-commit-cas-share.v1` JSON when `args.json` is true (or a concise human
/// summary otherwise) and returns `Ok(0)` on success.
pub fn run_cas_share_with_bundle(args: &PreCommitCasShareArgs, bundle_path: &Path) -> Result<i32> {
    let report = share_cas_bundle(args, bundle_path)?;
    // When serving live without `--serve-secs`, `share_cas_bundle` already emitted the report
    // before blocking on the Iroh listener so peers can consume the ticket immediately.
    if args.no_serve || args.serve_secs.is_some() {
        emit_cas_share_report(&report, args.json)?;
    }
    Ok(0)
}

fn emit_cas_share_report(report: &CasShareReport, as_json: bool) -> Result<()> {
    if as_json {
        let text = serde_json::to_string_pretty(report).map_err(|error| Error::Config {
            message: format!("failed to serialize cas-share JSON: {error}"),
        })?;
        println!("{text}");
    } else {
        println!(
            "lattice pre-commit cas-share: bundle={} bao_root={} chunks={} signed={} ticket={}",
            report.bundle_path,
            &report.bao_root_blake3[..16],
            report.bao_chunk_count,
            report.signed,
            report.iroh_ticket.as_deref().unwrap_or("none")
        );
    }
    let _ = std::io::stdout().flush();
    Ok(())
}

fn spawn_mantle_share_and_read_ticket(bundle_path: &Path) -> Result<(String, std::process::Child)> {
    let mantle_bin = which::which("mantle").map_err(|_| Error::Config {
        message: "mantle binary not found in PATH for Iroh P2P sharing".to_owned(),
    })?;
    let mut child = Command::new(mantle_bin)
        .args(["share", "--json"])
        .arg(bundle_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Error::Io { source })?;

    let stdout = child.stdout.take().ok_or_else(|| Error::Config {
        message: "failed to capture mantle share stdout".to_owned(),
    })?;
    let mut reader = BufReader::new(stdout);
    let mut json_buf = String::new();
    let mut line = String::new();
    let mut depth: i32 = 0;
    let mut saw_open = false;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|source| Error::Io { source })?;
        if n == 0 {
            break;
        }
        for ch in line.chars() {
            if ch == '{' {
                depth += 1;
                saw_open = true;
            } else if ch == '}' {
                depth -= 1;
            }
        }
        json_buf.push_str(&line);
        if saw_open && depth <= 0 {
            break;
        }
    }

    let parsed: serde_json::Value = serde_json::from_str(json_buf.trim()).map_err(|error| {
        let _ = child.kill();
        let _ = child.wait();
        Error::Config {
            message: format!("failed to parse mantle share --json output: {error}"),
        }
    })?;

    let ticket = parsed
        .get("ticket")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            Error::Config {
                message: "mantle share --json output missing 'ticket'".to_owned(),
            }
        })?;

    Ok((ticket, child))
}

/// Pull (from an Iroh `BlobTicket` via `mantle pull`) or load (from a local path) a CAS bundle,
/// verify its 16 KiB Bao Merkle root and optional Ed25519 signature sidecar fail-closed, and return
/// the verified local bundle path along with [`CasPullVerification`] metadata.
pub fn pull_cas_bundle(args: &PreCommitCasPullArgs) -> Result<(PathBuf, CasPullVerification)> {
    let source_trimmed = args.source.trim();
    if source_trimmed.is_empty() {
        return Err(Error::Config {
            message: "cas-pull source must be non-empty".to_owned(),
        });
    }

    if let Some(range) = args.range.as_deref() {
        validate_byte_range(range)?;
    }

    let source_path = Path::new(source_trimmed);
    let (local_bundle_path, fetched_via_iroh, sidecar_origin_path) = if source_path.exists() {
        let meta = fs::symlink_metadata(source_path).map_err(|source| Error::Io { source })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(Error::Config {
                message: format!(
                    "refusing to pull symlink or non-file bundle {}",
                    source_path.display()
                ),
            });
        }
        let dest = match args.out.as_deref() {
            Some(out) if out != source_path => {
                let bytes = fs::read(source_path).map_err(|source| Error::Io { source })?;
                write_bytes_atomic_0600(out, &bytes)?;
                out.to_path_buf()
            }
            _ => source_path.to_path_buf(),
        };
        (dest, false, Some(source_path.to_path_buf()))
    } else if source_trimmed.starts_with("blob") {
        let dest = resolve_pull_destination(args, source_trimmed)?;
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent)?;
        }
        let mantle_bin = which::which("mantle").map_err(|_| Error::Config {
            message: "mantle binary not found in PATH for Iroh P2P cas-pull".to_owned(),
        })?;
        let mut cmd = Command::new(mantle_bin);
        cmd.arg("pull").arg("--out").arg(&dest);
        if let Some(range) = args.range.as_deref() {
            cmd.arg("--range").arg(range);
        }
        cmd.arg("--json").arg(source_trimmed);

        let output = cmd.output().map_err(|source| Error::Io { source })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(Error::Config {
                message: format!(
                    "mantle pull failed (status {}): {} {}",
                    output.status,
                    stderr.trim(),
                    stdout.trim()
                ),
            });
        }
        set_file_mode_0600(&dest)?;
        (dest, true, None)
    } else {
        return Err(Error::Config {
            message: format!(
                "cas-pull source '{source_trimmed}' is neither an existing local file nor an Iroh BlobTicket"
            ),
        });
    };

    let bundle_bytes = fs::read(&local_bundle_path).map_err(|source| Error::Io { source })?;
    let manifest = compute_bao_manifest(&bundle_bytes);

    // If a Bao sidecar exists alongside either the pulled file or its local origin, verify every chunk.
    if let Some(bao_sidecar) = find_sidecar(&local_bundle_path, sidecar_origin_path.as_deref(), "bao.json") {
        let raw = fs::read(&bao_sidecar).map_err(|source| Error::Io { source })?;
        let sidecar_manifest: BaoChunkManifest = serde_json::from_slice(&raw).map_err(|error| Error::Config {
            message: format!("invalid Bao manifest sidecar {}: {error}", bao_sidecar.display()),
        })?;
        if sidecar_manifest.root_blake3 != manifest.root_blake3 {
            return Err(Error::Config {
                message: format!(
                    "Bao sidecar root mismatch for {}: sidecar claims '{}', computed '{}'",
                    local_bundle_path.display(),
                    sidecar_manifest.root_blake3,
                    manifest.root_blake3
                ),
            });
        }
        verify_bao_slice(&sidecar_manifest, 0, &bundle_bytes)?;
    }

    if let Some(expected_root) = args.expected_bao_root.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && !manifest.root_blake3.eq_ignore_ascii_case(expected_root)
    {
        return Err(Error::Config {
            message: format!(
                "expected Bao root '{expected_root}' does not match pulled bundle root '{}'",
                manifest.root_blake3
            ),
        });
    }

    let (signed, signature_verified, signer_pubkey_hex) =
        if let Some(sig_sidecar) = find_sidecar(&local_bundle_path, sidecar_origin_path.as_deref(), "sig.json") {
            let raw = fs::read(&sig_sidecar).map_err(|source| Error::Io { source })?;
            let sig_env: SignedBundleEnvelope = serde_json::from_slice(&raw).map_err(|error| Error::Config {
                message: format!("invalid bundle signature sidecar {}: {error}", sig_sidecar.display()),
            })?;
            let verified = verify_signed_bundle_envelope(&bundle_bytes, &sig_env, &args.trusted_pubkey)?;
            if !verified {
                return Err(Error::Config {
                    message: format!(
                        "Ed25519 signature verification FAILED for bundle {} (signer={})",
                        local_bundle_path.display(),
                        sig_env.signer_pubkey_hex
                    ),
                });
            }
            (true, true, Some(sig_env.signer_pubkey_hex))
        } else if args.require_signed || !args.trusted_pubkey.is_empty() {
            return Err(Error::Config {
                message: format!(
                    "signature required (--require-signed / --trusted-pubkey) but no .sig.json sidecar found for {}",
                    local_bundle_path.display()
                ),
            });
        } else {
            (false, false, None)
        };

    let verification = CasPullVerification {
        schema: PRE_COMMIT_CAS_PULL_SCHEMA.to_owned(),
        source: source_trimmed.to_owned(),
        bundle_path: local_bundle_path.display().to_string(),
        fetched_via_iroh,
        total_bytes: manifest.total_bytes,
        bao_root_blake3: manifest.root_blake3,
        bao_chunk_count: manifest.chunk_hashes.len(),
        bao_verified: true,
        signed,
        signature_verified,
        signer_pubkey_hex,
    };

    Ok((local_bundle_path, verification))
}

fn resolve_pull_destination(args: &PreCommitCasPullArgs, ticket: &str) -> Result<PathBuf> {
    if let Some(out) = args.out.as_deref() {
        return Ok(out.to_path_buf());
    }
    let ticket_hash = blake3::hash(ticket.as_bytes()).to_hex().to_string();
    let filename = format!("bundle-{}.json", &ticket_hash[..16]);
    if let Some(cas_dir) = args.cas_dir.as_deref() {
        return Ok(cas_dir.join("pulled").join(filename));
    }
    Ok(std::env::temp_dir().join("lattice-cas-pulled").join(filename))
}

fn validate_byte_range(range: &str) -> Result<()> {
    let Some((offset_str, len_str)) = range.split_once(':') else {
        return Err(Error::Config {
            message: format!("invalid --range '{range}': expected '<offset>:<len>'"),
        });
    };
    let _offset: u64 = offset_str.parse().map_err(|_| Error::Config {
        message: format!("invalid --range offset '{offset_str}'"),
    })?;
    let _len: u64 = len_str.parse().map_err(|_| Error::Config {
        message: format!("invalid --range length '{len_str}'"),
    })?;
    Ok(())
}

// ============================================================================
// Internal Helpers (Atomic 0600/0700 IO, Hex/Trust Validation, Sidecar Paths)
// ============================================================================

/// Compute the sidecar file path `<path>.<suffix>` (e.g. `bundle.json.sig.json`).
#[must_use]
pub fn sidecar_path_for(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(suffix);
    PathBuf::from(os)
}

fn find_sidecar(primary: &Path, origin: Option<&Path>, suffix: &str) -> Option<PathBuf> {
    let p = sidecar_path_for(primary, suffix);
    if p.is_file() && fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink()) {
        return Some(p);
    }
    if let Some(orig) = origin {
        let o = sidecar_path_for(orig, suffix);
        if o.is_file() && fs::symlink_metadata(&o).is_ok_and(|m| !m.file_type().is_symlink()) {
            return Some(o);
        }
    }
    None
}

fn is_canonical_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_pubkey_trusted(signer_pubkey_hex: &str, trusted_pubkeys_hex: &[String]) -> bool {
    trusted_pubkeys_hex
        .iter()
        .any(|candidate| candidate.trim().eq_ignore_ascii_case(signer_pubkey_hex))
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn current_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn current_hostname() -> String {
    if let Ok(val) = std::env::var("HOSTNAME")
        && !val.trim().is_empty()
    {
        return val.trim().to_owned();
    }
    if let Ok(raw) = fs::read_to_string("/etc/hostname")
        && !raw.trim().is_empty()
    {
        return raw.trim().to_owned();
    }
    "localhost".to_owned()
}

fn unique_temp_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{prefix}.{}.{}.{ext}", std::process::id(), seq))
}

fn ensure_dir_0700(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|source| Error::Io { source })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|source| Error::Io { source })?;
    }
    Ok(())
}

fn set_file_mode_0600(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|source| Error::Io { source })?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn create_new_file_0600(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn write_bytes_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| Error::Io { source })?;
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("mesh");
    let tmp = unique_temp_path(parent, stem, "tmp");
    if let Err(source) = create_new_file_0600(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Io { source });
    }
    if let Err(source) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Io { source });
    }
    Ok(())
}

fn write_json_atomic_0600<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| Error::Config {
        message: format!("failed to serialize JSON for {}: {error}", path.display()),
    })?;
    write_bytes_atomic_0600(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bao_empty_manifest_and_slice_verify() {
        let manifest = compute_bao_manifest(&[]);
        assert_eq!(manifest.schema, BAO_MANIFEST_SCHEMA);
        assert_eq!(manifest.total_bytes, 0);
        assert_eq!(manifest.chunk_bytes, BAO_CHUNK_BYTES);
        assert!(manifest.chunk_hashes.is_empty());
        assert_eq!(manifest.root_blake3.len(), 64);
        verify_bao_slice(&manifest, 0, &[]).expect("empty slice verifies empty manifest");
    }

    #[test]
    fn bao_multichunk_streaming_matches_in_memory() {
        let data: Vec<u8> = (0..(BAO_CHUNK_BYTES * 3 + 777))
            .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
            .collect();
        let mem = compute_bao_manifest(&data);
        let mut cursor = std::io::Cursor::new(&data);
        let streamed = compute_bao_manifest_from_reader(&mut cursor).expect("streamed manifest");
        assert_eq!(mem, streamed);
        assert_eq!(mem.chunk_hashes.len(), 4);
        verify_bao_slice(&mem, BAO_CHUNK_BYTES as u64, &data[BAO_CHUNK_BYTES..BAO_CHUNK_BYTES * 2])
            .expect("middle chunk slice verifies");
        verify_bao_slice(&mem, (BAO_CHUNK_BYTES * 3) as u64, &data[BAO_CHUNK_BYTES * 3..])
            .expect("final partial chunk verifies");
    }

    #[test]
    fn bao_rejects_unaligned_offset_and_tampered_manifest_root() {
        let data = vec![0xABu8; BAO_CHUNK_BYTES * 2 + 100];
        let mut manifest = compute_bao_manifest(&data);
        assert!(verify_bao_slice(&manifest, 1, &data[1..BAO_CHUNK_BYTES + 1]).is_err());

        manifest.root_blake3 = "0".repeat(64);
        assert!(verify_bao_slice(&manifest, 0, &data[..BAO_CHUNK_BYTES]).is_err());
    }

    #[test]
    fn validate_byte_range_checks_format() {
        validate_byte_range("0:16384").expect("valid range");
        assert!(validate_byte_range("16384").is_err());
        assert!(validate_byte_range("abc:10").is_err());
        assert!(validate_byte_range("0:xyz").is_err());
    }
}
