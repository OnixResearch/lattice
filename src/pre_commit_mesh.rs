//! Track B: Zero-trust Ed25519 + Aspen signed pre-commit proof attestations, pure-Rust 16 KiB
//! Bao-tree chunked BLAKE3 outboards & verified byte-range slicing, failure Bao evidence capture,
//! and live Iroh P2P QUIC + Mantle CA store + Aspen lease-pin (`cas-share` / `cas-pull`).
//!
//! All native Ed25519 signing/verifying uses the Verus-verified primitives in
//! `basalt::ucan::verified` (<1ms, zero subprocess), while Aspen (`aspen receipts
//! sign/verify-signed` and `aspen mantle-coord lease-pin`) and Mantle (`mantle store add-path`,
//! `mantle share`, `mantle pull`) are invoked via bounded, timeout-enforced CLI adapters.

use std::collections::BTreeMap;
use std::fs;
use std::io::BufRead as _;
use std::io::BufReader;
use std::io::Read as _;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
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

/// Wire schema identifier for full-field Ed25519 + optional Aspen signed pre-commit receipts.
pub const PRE_COMMIT_SIGNED_RECEIPT_SCHEMA: &str = "lattice.pre-commit-signed-receipt.v2";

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

/// Wire schema identifier for signed CAS bundle signature envelopes (embedded or legacy
/// `.sig.json`).
pub const PRE_COMMIT_BUNDLE_SIGNATURE_SCHEMA: &str = "lattice.pre-commit-bundle-signature.v1";

/// Wire schema identifier for self-contained signed CAS bundles transmitted over Iroh P2P.
pub const PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA: &str = "lattice.pre-commit-signed-cas-bundle.v1";

/// Environment variable providing comma/whitespace-separated trusted Ed25519 public key hex
/// entries.
pub const LATTICE_TRUSTED_PUBKEYS_ENV: &str = "LATTICE_TRUSTED_PUBKEYS";

/// Environment variable opting failure Bao evidence into Mantle CA store ingestion (`1` / `true`).
pub const LATTICE_MANTLE_FAILURE_INGEST_ENV: &str = "LATTICE_MANTLE_FAILURE_INGEST";

/// Environment variable explicitly allowing Aspen's default `"local-dev-key"` during
/// `--verify-aspen`.
pub const LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV: &str = "LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY";

/// Environment variable configuring the Aspen signing/verification key.
pub const LATTICE_ASPEN_KEY_ENV: &str = "LATTICE_ASPEN_KEY";

/// Environment variable configuring the Aspen key ledger path for verification.
pub const LATTICE_ASPEN_KEY_LEDGER_ENV: &str = "LATTICE_ASPEN_KEY_LEDGER";

/// Environment variable configuring the Aspen trust root.
pub const LATTICE_ASPEN_TRUST_ROOT_ENV: &str = "LATTICE_ASPEN_TRUST_ROOT";

/// Environment variable configuring the Aspen signer identity.
pub const LATTICE_ASPEN_SIGNER_ENV: &str = "LATTICE_ASPEN_SIGNER";

const BAO_LEAF_DOMAIN: &[u8] = b"lattice.bao16k.leaf.v1\0";
const BAO_PARENT_DOMAIN: &[u8] = b"lattice.bao16k.parent.v1\0";
const BAO_ROOT_DOMAIN: &[u8] = b"lattice.bao16k.root.v1\0";
const BAO_EMPTY_DOMAIN: &[u8] = b"lattice.bao16k.empty.v1\0";
const NO_MANTLE_CAS_ENV: &str = "LATTICE_NO_MANTLE_CAS";
const DEFAULT_SIGNING_KEY_FILENAME: &str = "precommit-signing-key.ed25519";
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(10);
const KEY_SECURITY_ERROR_PREFIX: &str = "signing key security violation:";

const MANTLE_SUBPROCESS_ENV_KEYS: [&str; 4] = [
    "PATH",
    "KILN_MANTLE_STORE",
    "KILN_MANTLE_STATE",
    "KILN_MANTLE_STORE_PREFIX",
];

/// Returns `true` if `error` represents a fail-closed signing key security violation
/// (symlinked key, non-regular file, or overly permissive file mode).
#[must_use]
pub fn is_key_security_error(error: &Error) -> bool {
    matches!(error, Error::Config { message } if message.starts_with(KEY_SECURITY_ERROR_PREFIX))
}

/// Optional Aspen signing / verification trust configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AspenOptions {
    pub key: Option<String>,
    pub key_ledger: Option<PathBuf>,
    pub trust_root: Option<String>,
    pub signer: Option<String>,
    pub allow_local_dev_key: bool,
}

impl AspenOptions {
    /// Resolve Aspen options from explicit CLI overrides and either explicit `caller_env`
    /// (zero ambient daemon env fallback!) or the current process environment when `caller_env` is
    /// `None`.
    #[must_use]
    pub fn from_cli_and_env(
        key: Option<&str>,
        key_ledger: Option<&Path>,
        trust_root: Option<&str>,
        signer: Option<&str>,
        caller_env: Option<&BTreeMap<String, String>>,
    ) -> Self {
        let env_str = |name: &str| -> Option<String> {
            match caller_env {
                Some(map) => map.get(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()),
                None => std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()),
            }
        };
        let resolved_key = key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| env_str(LATTICE_ASPEN_KEY_ENV));
        let resolved_key_ledger = key_ledger
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| env_str(LATTICE_ASPEN_KEY_LEDGER_ENV).map(PathBuf::from));
        let resolved_trust_root = trust_root
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| env_str(LATTICE_ASPEN_TRUST_ROOT_ENV));
        let resolved_signer = signer
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| env_str(LATTICE_ASPEN_SIGNER_ENV));
        let allow_local_dev_key = env_str(LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV).is_some_and(|v| env_val_truthy(&v));

        Self {
            key: resolved_key,
            key_ledger: resolved_key_ledger,
            trust_root: resolved_trust_root,
            signer: resolved_signer,
            allow_local_dev_key,
        }
    }
}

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
    /// Construct a host signing key from a zeroizing 32-byte Ed25519 secret seed.
    pub fn from_seed(seed: &Zeroizing<[u8; 32]>) -> Result<Self> {
        let public_key =
            basalt::ucan::verified::derive_ed25519_public_key(seed.as_slice()).map_err(|error| Error::Config {
                message: format!("failed to derive Ed25519 public key from seed: {error}"),
            })?;
        Ok(Self {
            secret_seed: seed.clone(),
            public_key,
        })
    }

    /// Generate a fresh random 32-byte Ed25519 host signing key directly into zeroizing memory.
    pub fn generate() -> Result<Self> {
        let mut seed = Zeroizing::new([0u8; 32]);
        rand::fill(&mut *seed);
        Self::from_seed(&seed)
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

/// Signed zero-trust pre-commit proof attestation envelope (`proof-attest --sign`).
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

/// All security-critical fields of a `PreCommitReceipt` bound under
/// `lattice.pre-commit-signed-receipt.v2`.
#[derive(Debug, Clone, Copy)]
pub struct SignedReceiptInput<'a> {
    pub tree_oid: &'a str,
    pub workflow_path: &'a str,
    pub workflow_revision: &'a str,
    pub succeeded: bool,
    pub strict: bool,
    pub run_sim: bool,
    pub worktree_clean: bool,
    pub passed_nodes: &'a [String],
    pub skipped_nodes: &'a [String],
    pub timestamp_epoch_secs: u64,
    pub proof_blake3: &'a str,
    pub signed_at_epoch_secs: u64,
}

#[derive(Debug, Serialize)]
struct CanonicalReceiptPayload<'a> {
    schema: &'a str,
    tree_oid: &'a str,
    workflow_path: &'a str,
    workflow_revision: &'a str,
    succeeded: bool,
    strict: bool,
    run_sim: bool,
    worktree_clean: bool,
    passed_nodes: &'a [String],
    skipped_nodes: &'a [String],
    timestamp_epoch_secs: u64,
    proof_blake3: &'a str,
    signed_at_epoch_secs: u64,
}

/// Native Ed25519 signature fields attached to a `PreCommitReceipt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedReceiptSignature {
    pub signature_alg: String,
    pub signer_pubkey_hex: String,
    pub ed25519_signature_hex: String,
    pub bao_root_blake3: String,
    pub signed_at_epoch_secs: u64,
}

/// Pure-Rust 16 KiB Bao-tree chunked BLAKE3 outboard manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BaoChunkManifest {
    pub schema: String,
    pub total_bytes: u64,
    pub chunk_bytes: usize,
    pub root_blake3: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_blake3: Option<String>,
    pub chunk_hashes: Vec<String>,
}

/// Failure artifact Bao evidence ready to attach directly to `incidents/last-failure.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailureBaoEvidence {
    pub schema: String,
    pub artifact_path: String,
    pub total_bytes: u64,
    pub bao_root_blake3: String,
    #[serde(default)]
    pub content_blake3: String,
    pub bao_chunk_count: usize,
    pub manifest_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mantle_store_path: Option<String>,
    pub preview_slice_range: String,
}

/// Ed25519 (+ optional Aspen) signature envelope for a shared CAS bundle (embedded or legacy
/// sidecar).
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

/// Self-contained signed CAS bundle transmitted as a single Iroh P2P blob (`cas-share --sign`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedCasBundleWrapper {
    pub schema: String,
    pub signature: SignedBundleEnvelope,
    pub bundle: serde_json::Value,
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
    #[serde(default)]
    pub content_blake3: String,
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
    #[serde(default)]
    pub content_blake3: String,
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

    /// Optional output path for exported/signed CAS bundle.
    #[arg(long, value_name = "PATH")]
    pub out: Option<PathBuf>,

    /// Shared CAS directory used for exporting bundles, Bao manifests, and Aspen lease state.
    #[arg(long, value_name = "DIR")]
    pub cas_dir: Option<PathBuf>,

    /// Compute Bao manifest + Mantle store ingest + optional Aspen lease-pin without blocking on a
    /// live Iroh listener.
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

    /// Embed a native Ed25519 signature envelope inside the shared bundle
    /// (`lattice.pre-commit-signed-cas-bundle.v1`).
    #[arg(long)]
    pub sign: bool,

    /// Also co-sign the bundle signature payload with Aspen (`aspen receipts sign --purpose
    /// pre-commit-proof`).
    #[arg(long)]
    pub aspen_sign: bool,

    /// Optional explicit Aspen signing key (overrides `LATTICE_ASPEN_KEY`).
    #[arg(long, value_name = "KEY")]
    pub aspen_key: Option<String>,

    /// Optional Aspen trust root (overrides `LATTICE_ASPEN_TRUST_ROOT`).
    #[arg(long, value_name = "TRUST_ROOT")]
    pub aspen_trust_root: Option<String>,

    /// Optional Aspen signer identity (overrides `LATTICE_ASPEN_SIGNER`).
    #[arg(long, value_name = "SIGNER")]
    pub aspen_signer: Option<String>,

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

    /// Optional byte range `<offset>:<len>` (`len > 0`) for partial range pulls.
    #[arg(long, value_name = "OFFSET:LEN")]
    pub range: Option<String>,

    /// Fail closed unless a valid Ed25519 signature envelope is present and verified against a
    /// non-empty trust allowlist.
    #[arg(long)]
    pub require_signed: bool,

    /// Trusted Ed25519 signer public key hex (repeatable; fail closed if signer not in allowlist).
    #[arg(long = "trusted-pubkey", value_name = "HEX")]
    pub trusted_pubkey: Vec<String>,

    /// Expected 64-char hex Bao Merkle root or standard BLAKE3 digest (fail closed on mismatch).
    #[arg(long, value_name = "HEX")]
    pub expected_bao_root: Option<String>,

    /// Also verify the Aspen signed receipt attached to the bundle signature envelope.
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

    /// Emit machine-readable JSON (`lattice.pre-commit-cas-pull.v1`).
    #[arg(long)]
    pub json: bool,
}

// ============================================================================
// Capability 1: Native Ed25519 + Aspen Signed Zero-Trust Proof Attestations
// ============================================================================

/// Resolve the default host Ed25519 signing key path using explicit `caller_env` when provided
/// (with zero ambient daemon fallback), or process environment when `caller_env` is `None`:
/// `$XDG_STATE_HOME/lattice/precommit-signing-key.ed25519` or
/// `$HOME/.local/state/lattice/precommit-signing-key.ed25519`.
pub fn resolve_default_signing_key_path_with_env(caller_env: Option<&BTreeMap<String, String>>) -> Result<PathBuf> {
    if let Some(env) = caller_env {
        if let Some(xdg) = env.get("XDG_STATE_HOME").map(String::as_str).filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(xdg).join("lattice").join(DEFAULT_SIGNING_KEY_FILENAME));
        }
        if let Some(home) = env.get("HOME").map(String::as_str).filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("lattice")
                .join(DEFAULT_SIGNING_KEY_FILENAME));
        }
        return Err(Error::Config {
            message: "unable to resolve default Ed25519 signing key path from caller_env (set XDG_STATE_HOME or HOME)"
                .to_owned(),
        });
    }

    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("lattice").join(DEFAULT_SIGNING_KEY_FILENAME));
    }
    let home = home::home_dir().ok_or_else(|| Error::Config {
        message: "unable to resolve default Ed25519 signing key path (set XDG_STATE_HOME or pass --key)".to_owned(),
    })?;
    Ok(home.join(".local").join("state").join("lattice").join(DEFAULT_SIGNING_KEY_FILENAME))
}

/// Resolve the default host Ed25519 signing key path from the current process environment.
pub fn resolve_default_signing_key_path() -> Result<PathBuf> {
    resolve_default_signing_key_path_with_env(None)
}

/// Parse comma- and whitespace-separated trusted Ed25519 public key hex entries.
#[must_use]
pub fn parse_trusted_pubkeys_env(raw: &str) -> Vec<String> {
    let estimated = raw.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|t| !t.trim().is_empty()).count();
    let mut out = Vec::with_capacity(estimated);
    for token in raw.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let trimmed = token.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Read-only lookup of an existing host Ed25519 signing key's public key hex.
///
/// NEVER creates directories or generates a key file during verification!
/// Refuses symlinks, non-regular files, and overly permissive permissions fail-closed.
pub fn load_existing_host_signing_pubkey(
    key_path: Option<&Path>,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<Option<String>> {
    let resolved = match key_path {
        Some(path) if !path.as_os_str().is_empty() => path.to_path_buf(),
        _ => match resolve_default_signing_key_path_with_env(caller_env) {
            Ok(path) => path,
            Err(_) => return Ok(None),
        },
    };

    match fs::symlink_metadata(&resolved) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(Error::Config {
                    message: format!(
                        "{KEY_SECURITY_ERROR_PREFIX} refusing to read Ed25519 signing key from symlink {}",
                        resolved.display()
                    ),
                });
            }
            if !meta.is_file() {
                return Err(Error::Config {
                    message: format!(
                        "{KEY_SECURITY_ERROR_PREFIX} Ed25519 signing key path {} is not a regular file",
                        resolved.display()
                    ),
                });
            }
            let key = read_signing_key_file(&resolved)?;
            Ok(Some(key.public_key_hex()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Io { source }),
    }
}

/// Resolve the effective trust allowlist for `--require-signed` verification:
/// - If `explicit` (`--trusted-pubkey`) is non-empty, returns it verbatim.
/// - Otherwise combines `$LATTICE_TRUSTED_PUBKEYS` (from `caller_env` or process env) PLUS the
///   existing local host signing key's public key (loaded strictly read-only).
pub fn resolve_effective_trusted_pubkeys(
    explicit: &[String],
    key_path: Option<&Path>,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<Vec<String>> {
    if !explicit.is_empty() {
        return Ok(explicit.to_vec());
    }
    let mut allowlist = match caller_env {
        Some(env) => env.get(LATTICE_TRUSTED_PUBKEYS_ENV).map(|raw| parse_trusted_pubkeys_env(raw)).unwrap_or_default(),
        None => std::env::var(LATTICE_TRUSTED_PUBKEYS_ENV)
            .map(|raw| parse_trusted_pubkeys_env(&raw))
            .unwrap_or_default(),
    };
    if let Some(local_pk) = load_existing_host_signing_pubkey(key_path, caller_env)?
        && !allowlist.iter().any(|k| k.eq_ignore_ascii_case(&local_pk))
    {
        allowlist.push(local_pk);
    }
    Ok(allowlist)
}

/// Load an existing Ed25519 host signing key or atomically create a new one (`0700` dir, `0600`
/// file), using explicit `caller_env` when resolving the default path.
pub fn load_or_create_host_signing_key_with_env(
    key_path: Option<&Path>,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<(PathBuf, HostSigningKey)> {
    let resolved = match key_path {
        Some(path) if !path.as_os_str().is_empty() => path.to_path_buf(),
        _ => resolve_default_signing_key_path_with_env(caller_env)?,
    };

    if let Ok(meta) = fs::symlink_metadata(&resolved) {
        if meta.file_type().is_symlink() {
            return Err(Error::Config {
                message: format!(
                    "{KEY_SECURITY_ERROR_PREFIX} refusing to read Ed25519 signing key from symlink {}",
                    resolved.display()
                ),
            });
        }
        if !meta.is_file() {
            return Err(Error::Config {
                message: format!(
                    "{KEY_SECURITY_ERROR_PREFIX} Ed25519 signing key path {} is not a regular file",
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

/// Load an existing Ed25519 host signing key or atomically create a new one (`0700` dir, `0600`
/// file).
///
/// Refuses symlinks and overly permissive key files fail-closed and handles concurrent creation
/// races.
pub fn load_or_create_host_signing_key(key_path: Option<&Path>) -> Result<(PathBuf, HostSigningKey)> {
    load_or_create_host_signing_key_with_env(key_path, None)
}

fn read_signing_key_file(path: &Path) -> Result<HostSigningKey> {
    let mut file = open_regular_nofollow(path).map_err(|error| Error::Config {
        message: format!("{KEY_SECURITY_ERROR_PREFIX} failed to open Ed25519 key {}: {error}", path.display()),
    })?;
    let meta = file.metadata().map_err(|source| Error::Io { source })?;
    if !meta.is_file() {
        return Err(Error::Config {
            message: format!("{KEY_SECURITY_ERROR_PREFIX} refusing non-regular Ed25519 key file {}", path.display()),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(Error::Config {
                message: format!(
                    "{KEY_SECURITY_ERROR_PREFIX} refusing Ed25519 signing key {} with overly permissive mode {:04o} (expected 0600)",
                    path.display(),
                    mode
                ),
            });
        }
    }

    let mut raw = Zeroizing::new(Vec::new());
    file.read_to_end(&mut raw).map_err(|source| Error::Io { source })?;
    let mut seed = Zeroizing::new([0u8; 32]);
    if raw.len() == 32 {
        seed.copy_from_slice(&raw);
    } else {
        let text = std::str::from_utf8(&raw).map_err(|_| Error::Config {
            message: format!("Ed25519 signing key {} is not valid UTF-8 hex", path.display()),
        })?;
        let trimmed = text.trim();
        let decoded = Zeroizing::new(hex::decode(trimmed).map_err(|error| Error::Config {
            message: format!("invalid hex Ed25519 key in {}: {error}", path.display()),
        })?);
        if decoded.len() != 32 {
            return Err(Error::Config {
                message: format!("invalid Ed25519 key length in {} (expected 32 bytes / 64 hex chars)", path.display()),
            });
        }
        seed.copy_from_slice(&decoded);
    }
    HostSigningKey::from_seed(&seed)
}

/// Build the deterministic canonical JSON payload signed by Ed25519, Bao-hashed, and optionally
/// submitted to `aspen receipts sign` for `proof-attest --sign`.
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

/// Build the deterministic canonical JSON payload (`lattice.pre-commit-signed-receipt.v2`) binding
/// ALL security-critical fields of a `PreCommitReceipt`.
pub fn canonical_receipt_payload_bytes(input: &SignedReceiptInput<'_>) -> Result<Vec<u8>> {
    let payload = CanonicalReceiptPayload {
        schema: PRE_COMMIT_SIGNED_RECEIPT_SCHEMA,
        tree_oid: input.tree_oid,
        workflow_path: input.workflow_path,
        workflow_revision: input.workflow_revision,
        succeeded: input.succeeded,
        strict: input.strict,
        run_sim: input.run_sim,
        worktree_clean: input.worktree_clean,
        passed_nodes: input.passed_nodes,
        skipped_nodes: input.skipped_nodes,
        timestamp_epoch_secs: input.timestamp_epoch_secs,
        proof_blake3: input.proof_blake3,
        signed_at_epoch_secs: input.signed_at_epoch_secs,
    };
    serde_json::to_vec(&payload).map_err(|error| Error::Config {
        message: format!("failed to serialize canonical signed receipt payload: {error}"),
    })
}

/// Sign a full-field `PreCommitReceipt` (`lattice.pre-commit-signed-receipt.v2`) with Ed25519 ONLY.
///
/// Refuses to sign receipts unless `succeeded && strict && run_sim && worktree_clean` and
/// `timestamp_epoch_secs == signed_at_epoch_secs`. Separated from optional Aspen co-signing so
/// an Aspen failure can never drop the native Ed25519 signature.
pub fn sign_receipt_ed25519(
    input: &SignedReceiptInput<'_>,
    key_path: Option<&Path>,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<(SignedReceiptSignature, Vec<u8>)> {
    if input.tree_oid.trim().is_empty()
        || input.workflow_path.trim().is_empty()
        || input.workflow_revision.trim().is_empty()
    {
        return Err(Error::Config {
            message: "tree_oid, workflow_path, and workflow_revision must all be non-empty".to_owned(),
        });
    }
    if !(input.succeeded && input.strict && input.run_sim && input.worktree_clean) {
        return Err(Error::Config {
            message: "refusing to sign non-clean, non-strict, --no-sim, or failed pre-commit receipt".to_owned(),
        });
    }
    if input.timestamp_epoch_secs != input.signed_at_epoch_secs {
        return Err(Error::Config {
            message: "receipt timestamp_epoch_secs must equal signed_at_epoch_secs when signing".to_owned(),
        });
    }
    let expected_proof =
        compute_proof_attest_blake3(input.tree_oid, input.workflow_path, input.workflow_revision, input.passed_nodes);
    if input.proof_blake3 != expected_proof {
        return Err(Error::Config {
            message: format!(
                "proof_blake3 mismatch: caller provided '{}', expected canonical '{expected_proof}'",
                input.proof_blake3
            ),
        });
    }

    let (_, signing_key) = load_or_create_host_signing_key_with_env(key_path, caller_env)?;
    let payload_bytes = canonical_receipt_payload_bytes(input)?;
    let bao_manifest = compute_bao_manifest(&payload_bytes);
    let signature = signing_key.sign_bytes(&payload_bytes)?;

    Ok((
        SignedReceiptSignature {
            signature_alg: PRE_COMMIT_SIGNATURE_ALG.to_owned(),
            signer_pubkey_hex: signing_key.public_key_hex(),
            ed25519_signature_hex: hex::encode(signature),
            bao_root_blake3: bao_manifest.root_blake3,
            signed_at_epoch_secs: input.signed_at_epoch_secs,
        },
        payload_bytes,
    ))
}

/// Co-sign already-canonicalized proof or receipt payload bytes with Aspen (`aspen receipts sign`).
pub fn sign_payload_with_aspen(
    payload_bytes: &[u8],
    bao_root_hex: &str,
    out_dir: &Path,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<Option<String>> {
    maybe_sign_with_aspen(payload_bytes, bao_root_hex, out_dir, aspen_opts, caller_env)
}

/// Verify a full-field `PreCommitReceipt` signature (`lattice.pre-commit-signed-receipt.v2`)
/// fail-closed.
///
/// Requires `input.timestamp_epoch_secs == input.signed_at_epoch_secs` and cryptographically
/// verifies ALL receipt fields (`succeeded`, `strict`, `run_sim`, `worktree_clean`, `passed_nodes`,
/// `skipped_nodes`, `timestamp_epoch_secs`, `proof_blake3`, `signed_at_epoch_secs`).
#[allow(clippy::too_many_arguments)]
pub fn verify_signed_receipt_payload(
    input: &SignedReceiptInput<'_>,
    signature_alg: &str,
    signer_pubkey_hex: &str,
    ed25519_signature_hex: &str,
    bao_root_blake3: &str,
    aspen_signed_path: Option<&str>,
    trusted_pubkeys_hex: &[String],
    verify_aspen: bool,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<bool> {
    if signature_alg != PRE_COMMIT_SIGNATURE_ALG {
        return Ok(false);
    }
    if input.tree_oid.trim().is_empty()
        || input.workflow_path.trim().is_empty()
        || input.workflow_revision.trim().is_empty()
    {
        return Ok(false);
    }
    if input.timestamp_epoch_secs != input.signed_at_epoch_secs {
        return Ok(false);
    }
    let expected_proof =
        compute_proof_attest_blake3(input.tree_oid, input.workflow_path, input.workflow_revision, input.passed_nodes);
    if input.proof_blake3 != expected_proof {
        return Ok(false);
    }

    let payload_bytes = canonical_receipt_payload_bytes(input)?;
    let bao_manifest = compute_bao_manifest(&payload_bytes);
    if bao_root_blake3 != bao_manifest.root_blake3 {
        return Ok(false);
    }

    if !is_canonical_hex(signer_pubkey_hex, 64) || !is_canonical_hex(ed25519_signature_hex, 128) {
        return Ok(false);
    }
    if !trusted_pubkeys_hex.is_empty() && !is_pubkey_trusted(signer_pubkey_hex, trusted_pubkeys_hex) {
        return Ok(false);
    }

    let Ok(pubkey_bytes) = hex::decode(signer_pubkey_hex) else {
        return Ok(false);
    };
    let Ok(sig_bytes) = hex::decode(ed25519_signature_hex) else {
        return Ok(false);
    };
    let sig_ok =
        basalt::ucan::verified::verify_ed25519_signature(&pubkey_bytes, &payload_bytes, &sig_bytes).unwrap_or(false);
    if !sig_ok {
        return Ok(false);
    }

    if verify_aspen {
        let Some(aspen_path_str) = aspen_signed_path.filter(|s| !s.trim().is_empty()) else {
            return Ok(false);
        };
        let aspen_ok = verify_aspen_signed_receipt(Path::new(aspen_path_str), &payload_bytes, aspen_opts, caller_env)?;
        if !aspen_ok {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Sign a pre-commit proof attestation using the native Ed25519 host key (and optionally Aspen
/// `aspen receipts sign --purpose pre-commit-proof`) with explicit Aspen options and caller env.
#[allow(clippy::too_many_arguments)]
pub fn sign_proof_payload_with_options(
    tree_oid: &str,
    workflow_path: &str,
    workflow_revision: &str,
    passed_nodes: &[String],
    proof_blake3: &str,
    key_path: Option<&Path>,
    aspen_sign: bool,
    aspen_out_dir: Option<&Path>,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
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

    let (resolved_key_path, signing_key) = load_or_create_host_signing_key_with_env(key_path, caller_env)?;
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
            None => resolved_key_path.parent().unwrap_or_else(|| Path::new(".")).join("aspen-receipts"),
        };
        maybe_sign_with_aspen(&payload_bytes, &bao_manifest.root_blake3, &out_dir, aspen_opts, caller_env)?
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

/// Sign a pre-commit proof attestation using process environment defaults.
#[allow(clippy::too_many_arguments)]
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
    let aspen_opts = AspenOptions::from_cli_and_env(None, None, None, None, None);
    sign_proof_payload_with_options(
        tree_oid,
        workflow_path,
        workflow_revision,
        passed_nodes,
        proof_blake3,
        key_path,
        aspen_sign,
        aspen_out_dir,
        &aspen_opts,
        None,
    )
}

/// Verify a [`SignedProofEnvelope`] fail-closed with explicit Aspen verification options and caller
/// env.
pub fn verify_signed_proof_envelope_with_options(
    env: &SignedProofEnvelope,
    trusted_pubkeys_hex: &[String],
    verify_aspen: bool,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<bool> {
    if env.schema != PRE_COMMIT_SIGNED_PROOF_SCHEMA || env.signature_alg != PRE_COMMIT_SIGNATURE_ALG {
        return Ok(false);
    }
    if env.tree_oid.trim().is_empty() || env.workflow_path.trim().is_empty() || env.workflow_revision.trim().is_empty()
    {
        return Ok(false);
    }

    let expected_proof =
        compute_proof_attest_blake3(&env.tree_oid, &env.workflow_path, &env.workflow_revision, &env.passed_nodes);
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

    let sig_ok =
        basalt::ucan::verified::verify_ed25519_signature(&pubkey_bytes, &payload_bytes, &sig_bytes).unwrap_or(false);
    if !sig_ok {
        return Ok(false);
    }

    if verify_aspen {
        let Some(aspen_path_str) = env.aspen_signed_path.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(false);
        };
        let aspen_ok = verify_aspen_signed_receipt(Path::new(aspen_path_str), &payload_bytes, aspen_opts, caller_env)?;
        if !aspen_ok {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Verify a [`SignedProofEnvelope`] fail-closed using process-environment Aspen options.
pub fn verify_signed_proof_envelope(
    env: &SignedProofEnvelope,
    trusted_pubkeys_hex: &[String],
    verify_aspen: bool,
) -> Result<bool> {
    let aspen_opts = AspenOptions::from_cli_and_env(None, None, None, None, None);
    verify_signed_proof_envelope_with_options(env, trusted_pubkeys_hex, verify_aspen, &aspen_opts, None)
}

/// Compute Aspen's exact canonical Preserves packed-binary `blake3:<64hex>` subject reference for
/// a JSON payload so `aspen receipts verify-signed --subject-ref` verifies exact payload binding
/// atomically without re-reading or scraping the signed receipt file.
pub fn compute_aspen_subject_ref(payload_bytes: &[u8]) -> Result<String> {
    let value: serde_json::Value = serde_json::from_slice(payload_bytes).map_err(|error| Error::Config {
        message: format!("canonical payload is not valid JSON for Aspen subject-ref: {error}"),
    })?;
    let mut encoded = Vec::with_capacity(payload_bytes.len() + 32);
    encode_json_as_canonical_preserves(&value, &mut encoded)?;
    Ok(format!("blake3:{}", blake3::hash(&encoded).to_hex()))
}

fn preserves_write_varint(out: &mut Vec<u8>, mut length: usize) {
    while length >= 0x80 {
        out.push(((length & 0x7f) as u8) | 0x80);
        length >>= 7;
    }
    out.push((length & 0x7f) as u8);
}

fn preserves_write_atom(out: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    out.push(tag);
    preserves_write_varint(out, payload.len());
    out.extend_from_slice(payload);
}

fn preserves_encode_signed_i128(value: i128, out: &mut Vec<u8>) {
    if value == 0 {
        preserves_write_atom(out, 0xB0, &[]);
        return;
    }
    let be = value.to_be_bytes();
    let mut start = 0usize;
    if value > 0 {
        while start + 1 < be.len() && be[start] == 0x00 && (be[start + 1] & 0x80) == 0 {
            start += 1;
        }
    } else {
        while start + 1 < be.len() && be[start] == 0xff && (be[start + 1] & 0x80) != 0 {
            start += 1;
        }
    }
    preserves_write_atom(out, 0xB0, &be[start..]);
}

fn encode_json_as_canonical_preserves(value: &serde_json::Value, out: &mut Vec<u8>) -> Result<()> {
    match value {
        serde_json::Value::Null => {
            // Preserves encodes JSON null as Symbol("null") (tag 0xB3).
            preserves_write_atom(out, 0xB3, b"null");
        }
        serde_json::Value::Bool(false) => out.push(0x80),
        serde_json::Value::Bool(true) => out.push(0x81),
        serde_json::Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                preserves_encode_signed_i128(i128::from(i), out);
            } else if let Some(u) = num.as_u64() {
                preserves_encode_signed_i128(i128::from(u), out);
            } else if let Some(f) = num.as_f64() {
                preserves_write_atom(out, 0x87, &f.to_bits().to_be_bytes());
            } else {
                return Err(Error::Config {
                    message: "unsupported JSON number in Aspen canonical payload".to_owned(),
                });
            }
        }
        serde_json::Value::String(s) => {
            preserves_write_atom(out, 0xB1, s.as_bytes());
        }
        serde_json::Value::Array(items) => {
            out.push(0xB5);
            for item in items {
                encode_json_as_canonical_preserves(item, out)?;
            }
            out.push(0x84);
        }
        serde_json::Value::Object(map) => {
            // Preserves canonical dictionary sorts entries by canonical encoded key bytes.
            let mut entries: Vec<(Vec<u8>, &serde_json::Value)> = Vec::with_capacity(map.len());
            for (k, v) in map {
                let mut key_bytes = Vec::with_capacity(k.len() + 4);
                preserves_write_atom(&mut key_bytes, 0xB1, k.as_bytes());
                entries.push((key_bytes, v));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            out.push(0xB7);
            for (key_bytes, v) in entries {
                out.extend_from_slice(&key_bytes);
                encode_json_as_canonical_preserves(v, out)?;
            }
            out.push(0x84);
        }
    }
    Ok(())
}

fn resolve_binary_in_env(binary: &str, caller_env: Option<&BTreeMap<String, String>>) -> Option<PathBuf> {
    if let Some(env) = caller_env {
        if let Some(path_val) = env.get("PATH").filter(|v| !v.is_empty()) {
            return which::which_in(binary, Some(path_val), ".").ok();
        }
        return None;
    }
    which::which(binary).ok()
}

fn apply_caller_path_env(cmd: &mut Command, caller_env: Option<&BTreeMap<String, String>>) {
    if let Some(env) = caller_env
        && let Some(path_val) = env.get("PATH").filter(|v| !v.is_empty())
    {
        cmd.env("PATH", path_val);
    }
}

fn apply_mantle_subprocess_env(cmd: &mut Command, caller_env: Option<&BTreeMap<String, String>>) {
    if let Some(env) = caller_env {
        for key in MANTLE_SUBPROCESS_ENV_KEYS {
            if let Some(val) = env.get(key).filter(|v| !v.is_empty()) {
                cmd.env(key, val);
            } else if key != "PATH" {
                cmd.env_remove(key);
            }
        }
    }
}

fn maybe_sign_with_aspen(
    payload_bytes: &[u8],
    bao_root_hex: &str,
    out_dir: &Path,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<Option<String>> {
    let Some(aspen_bin) = resolve_binary_in_env("aspen", caller_env) else {
        return Ok(None);
    };
    ensure_dir_0700(out_dir)?;

    let prefix = &bao_root_hex[..bao_root_hex.len().min(16)];
    let out_path = out_dir.join(format!("proof-{prefix}.aspen.signed"));
    let tmp_payload = unique_temp_path(out_dir, "aspen-payload", "json");
    let tmp_out = unique_temp_path(out_dir, "aspen-signed", "tmp");

    create_new_file_0600(&tmp_payload, payload_bytes).map_err(|source| Error::Io { source })?;
    // Pre-create tmp_out with 0600 + create_new so Aspen never writes to a world-readable file or
    // symlink.
    if let Err(source) = create_new_file_0600(&tmp_out, &[]) {
        remove_temp_file_logged(&tmp_payload);
        return Err(Error::Io { source });
    }

    let mut cmd = Command::new(&aspen_bin);
    cmd.args(["receipts", "sign", "--out"]).arg(&tmp_out).args(["--purpose", ASPEN_PROOF_PURPOSE]);
    if let Some(key) = aspen_opts.key.as_deref() {
        cmd.args(["--key", key]);
    }
    if let Some(trust_root) = aspen_opts.trust_root.as_deref() {
        cmd.args(["--trust-root", trust_root]);
    }
    if let Some(signer) = aspen_opts.signer.as_deref() {
        cmd.args(["--signer", signer]);
    }
    cmd.arg(&tmp_payload);
    apply_caller_path_env(&mut cmd, caller_env);

    let output = run_command_with_timeout(&mut cmd, SUBPROCESS_TIMEOUT);
    remove_temp_file_logged(&tmp_payload);

    let output = match output {
        Ok(out) => out,
        Err(err) => {
            remove_temp_file_logged(&tmp_out);
            return Err(err);
        }
    };
    if !output.status.success() {
        remove_temp_file_logged(&tmp_out);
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

    if let Err(err) = set_file_mode_0600(&tmp_out) {
        remove_temp_file_logged(&tmp_out);
        return Err(err);
    }
    if let Err(source) = fs::rename(&tmp_out, &out_path) {
        remove_temp_file_logged(&tmp_out);
        return Err(Error::Io { source });
    }
    Ok(Some(out_path.display().to_string()))
}

fn verify_aspen_signed_receipt(
    signed_path: &Path,
    expected_payload_bytes: &[u8],
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<bool> {
    // Reject default hardcoded "local-dev-key" unless explicitly opted in or explicit key/ledger
    // configured.
    if aspen_opts.key.is_none() && aspen_opts.key_ledger.is_none() && !aspen_opts.allow_local_dev_key {
        return Err(Error::Config {
            message: format!(
                "refusing --verify-aspen with default 'local-dev-key' (pass --aspen-key / --aspen-key-ledger, set {LATTICE_ASPEN_KEY_ENV} / {LATTICE_ASPEN_KEY_LEDGER_ENV}, or explicitly opt in via {LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY_ENV}=1)"
            ),
        });
    }

    if open_regular_nofollow(signed_path).is_err() {
        return Ok(false);
    }

    let aspen_bin = resolve_binary_in_env("aspen", caller_env).ok_or_else(|| Error::Config {
        message: "aspen binary not found in PATH while Aspen receipt verification was requested".to_owned(),
    })?;

    let subject_ref = compute_aspen_subject_ref(expected_payload_bytes)?;
    let mut cmd = Command::new(&aspen_bin);
    cmd.args([
        "receipts",
        "verify-signed",
        "--purpose",
        ASPEN_PROOF_PURPOSE,
        "--subject-ref",
        &subject_ref,
    ]);
    if let Some(key) = aspen_opts.key.as_deref() {
        cmd.args(["--key", key]);
    }
    if let Some(ledger) = aspen_opts.key_ledger.as_deref() {
        cmd.arg("--key-ledger").arg(ledger);
    }
    if let Some(trust_root) = aspen_opts.trust_root.as_deref() {
        cmd.args(["--trust-root", trust_root]);
    }
    if let Some(signer) = aspen_opts.signer.as_deref() {
        cmd.args(["--signer", signer]);
    }
    cmd.arg(signed_path);
    apply_caller_path_env(&mut cmd, caller_env);

    let output = run_command_with_timeout(&mut cmd, SUBPROCESS_TIMEOUT)?;
    Ok(output.status.success())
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

/// Build a deterministic 16 KiB binary BLAKE3 Bao-tree outboard manifest over `data`,
/// also recording the standard BLAKE3 digest (`content_blake3`) for Iroh/Mantle interop.
#[must_use]
pub fn compute_bao_manifest(data: &[u8]) -> BaoChunkManifest {
    let total_bytes = data.len() as u64;
    let content_blake3 = Some(blake3::hash(data).to_hex().to_string());
    if data.is_empty() {
        return BaoChunkManifest {
            schema: BAO_MANIFEST_SCHEMA.to_owned(),
            total_bytes: 0,
            chunk_bytes: BAO_CHUNK_BYTES,
            root_blake3: fold_bao_root(0, &[]),
            content_blake3,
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
        content_blake3,
        chunk_hashes,
    }
}

/// Streamingly compute a 16 KiB Bao-tree chunked BLAKE3 manifest (and standard `content_blake3`)
/// from any [`std::io::Read`].
pub fn compute_bao_manifest_from_reader<R: std::io::Read>(reader: &mut R) -> Result<BaoChunkManifest> {
    const MAX_STREAMED_BAO_CHUNKS: usize = 65_536;
    let mut buf = vec![0u8; BAO_CHUNK_BYTES];
    let mut leaf_digests = Vec::with_capacity(64);
    let mut chunk_hashes = Vec::with_capacity(64);
    let mut content_hasher = blake3::Hasher::new();
    let mut total_bytes: u64 = 0;
    let mut chunk_index: u64 = 0;

    loop {
        let mut filled = 0usize;
        while filled < BAO_CHUNK_BYTES {
            let n = reader.read(&mut buf[filled..]).map_err(|source| Error::Io { source })?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        if leaf_digests.len() >= MAX_STREAMED_BAO_CHUNKS {
            return Err(Error::Config {
                message: format!("Bao manifest exceeds maximum chunk limit of {MAX_STREAMED_BAO_CHUNKS}"),
            });
        }
        content_hasher.update(&buf[..filled]);
        let digest = bao_leaf_digest(chunk_index, &buf[..filled]);
        leaf_digests.push(digest);
        chunk_hashes.push(hex::encode(digest));
        total_bytes = total_bytes.checked_add(filled as u64).ok_or_else(|| Error::Config {
            message: "Bao manifest byte counter overflow".to_owned(),
        })?;
        chunk_index += 1;
    }

    let root_blake3 = fold_bao_root(total_bytes, &leaf_digests);
    let content_blake3 = Some(content_hasher.finalize().to_hex().to_string());
    Ok(BaoChunkManifest {
        schema: BAO_MANIFEST_SCHEMA.to_owned(),
        total_bytes,
        chunk_bytes: BAO_CHUNK_BYTES,
        root_blake3,
        content_blake3,
        chunk_hashes,
    })
}

/// Verify an arbitrary chunk-aligned slice (`offset % BAO_CHUNK_BYTES == 0`) against
/// `manifest.chunk_hashes` AND re-verify that `manifest.chunk_hashes` folds up to
/// `manifest.root_blake3`. Rejects any single-bit corruption or alignment violation fail-closed.
pub fn verify_bao_slice(manifest: &BaoChunkManifest, offset: u64, slice: &[u8]) -> Result<()> {
    if manifest.schema != BAO_MANIFEST_SCHEMA {
        return Err(Error::Config {
            message: format!("invalid Bao manifest schema '{}' (expected '{}')", manifest.schema, BAO_MANIFEST_SCHEMA),
        });
    }
    if manifest.chunk_bytes != BAO_CHUNK_BYTES {
        return Err(Error::Config {
            message: format!("unsupported Bao chunk size {} (expected {BAO_CHUNK_BYTES})", manifest.chunk_bytes),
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
            message: format!("Bao slice [{offset}..{end}) exceeds manifest total_bytes {}", manifest.total_bytes),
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
            message: format!("non-EOF Bao slice length {} must be a multiple of {BAO_CHUNK_BYTES} bytes", slice.len()),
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

/// Compute a 16 KiB Bao manifest for `artifact_path`, atomically write
/// `<store_dir>/bao-manifests/<root_prefix>.json` (`0600`), optionally ingest into the local Mantle
/// CA store ONLY when `LATTICE_MANTLE_FAILURE_INGEST=1` (default OFF so normal local failures never
/// spawn `mantle`), and return [`FailureBaoEvidence`] ready to attach to
/// `incidents/last-failure.json`.
pub fn write_bao_evidence_for_file_with_env(
    store_dir: &Path,
    artifact_path: &Path,
    preview_max_bytes: usize,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<FailureBaoEvidence> {
    let mut file = open_regular_nofollow(artifact_path).map_err(|error| Error::Config {
        message: format!(
            "refusing to generate Bao evidence for symlink or non-file {}: {error}",
            artifact_path.display()
        ),
    })?;
    let manifest = compute_bao_manifest_from_reader(&mut file)?;

    ensure_dir_0700(store_dir)?;
    let manifests_dir = store_dir.join("bao-manifests");
    ensure_dir_0700(&manifests_dir)?;

    let root_prefix = &manifest.root_blake3[..manifest.root_blake3.len().min(16)];
    let manifest_path = manifests_dir.join(format!("{root_prefix}.json"));
    write_json_atomic_0600(&manifest_path, &manifest)?;

    let env_lookup = |name: &str| -> Option<String> {
        match caller_env {
            Some(env) => env.get(name).cloned(),
            None => std::env::var(name).ok(),
        }
    };
    let want_mantle_ingest = env_lookup(LATTICE_MANTLE_FAILURE_INGEST_ENV).is_some_and(|v| env_val_truthy(&v))
        && !env_lookup(NO_MANTLE_CAS_ENV).is_some_and(|v| env_val_truthy(&v));

    let mantle_store_path = if want_mantle_ingest {
        let mantle_state = store_dir.join("mantle-state");
        ingest_mantle_store_path_with_env(artifact_path, Some(&mantle_state), caller_env).ok()
    } else {
        None
    };

    let preview_len = manifest.total_bytes.min(preview_max_bytes as u64);
    let preview_slice_range = format!("0:{preview_len}");

    Ok(FailureBaoEvidence {
        schema: FAILURE_BAO_EVIDENCE_SCHEMA.to_owned(),
        artifact_path: artifact_path.display().to_string(),
        total_bytes: manifest.total_bytes,
        bao_root_blake3: manifest.root_blake3,
        content_blake3: manifest.content_blake3.unwrap_or_default(),
        bao_chunk_count: manifest.chunk_hashes.len(),
        manifest_path: manifest_path.display().to_string(),
        mantle_store_path,
        preview_slice_range,
    })
}

/// Process-environment convenience wrapper around [`write_bao_evidence_for_file_with_env`].
pub fn write_bao_evidence_for_file(
    store_dir: &Path,
    artifact_path: &Path,
    preview_max_bytes: usize,
) -> Result<FailureBaoEvidence> {
    write_bao_evidence_for_file_with_env(store_dir, artifact_path, preview_max_bytes, None)
}

// ============================================================================
// Capability 3: Live Iroh P2P QUIC + Mantle CA Store + Aspen Lease-Pin
// ============================================================================

/// Sign raw CAS bundle bytes with the host Ed25519 key (and optionally Aspen receipt).
pub fn sign_bundle_bytes_with_options(
    bundle_bytes: &[u8],
    key_path: Option<&Path>,
    aspen_sign: bool,
    aspen_out_dir: Option<&Path>,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<SignedBundleEnvelope> {
    let (resolved_key_path, signing_key) = load_or_create_host_signing_key_with_env(key_path, caller_env)?;
    let manifest = compute_bao_manifest(bundle_bytes);
    let bundle_blake3 =
        manifest.content_blake3.clone().unwrap_or_else(|| blake3::hash(bundle_bytes).to_hex().to_string());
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
            None => resolved_key_path.parent().unwrap_or_else(|| Path::new(".")).join("aspen-receipts"),
        };
        maybe_sign_with_aspen(&payload_bytes, &manifest.root_blake3, &out_dir, aspen_opts, caller_env)?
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

/// Process-environment convenience wrapper around [`sign_bundle_bytes_with_options`].
pub fn sign_bundle_bytes(
    bundle_bytes: &[u8],
    key_path: Option<&Path>,
    aspen_sign: bool,
    aspen_out_dir: Option<&Path>,
) -> Result<SignedBundleEnvelope> {
    let aspen_opts = AspenOptions::from_cli_and_env(None, None, None, None, None);
    sign_bundle_bytes_with_options(bundle_bytes, key_path, aspen_sign, aspen_out_dir, &aspen_opts, None)
}

/// Verify a [`SignedBundleEnvelope`] against exact bundle bytes, trusted pubkey allowlist,
/// and optional Aspen receipt verification.
pub fn verify_signed_bundle_envelope_with_options(
    bundle_bytes: &[u8],
    envelope: &SignedBundleEnvelope,
    trusted_pubkeys_hex: &[String],
    verify_aspen: bool,
    aspen_opts: &AspenOptions,
    caller_env: Option<&BTreeMap<String, String>>,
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
    let sig_ok =
        basalt::ucan::verified::verify_ed25519_signature(&pubkey_bytes, &payload_bytes, &sig_bytes).unwrap_or(false);
    if !sig_ok {
        return Ok(false);
    }

    if verify_aspen {
        let Some(aspen_path_str) = envelope.aspen_signed_path.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(false);
        };
        let aspen_ok = verify_aspen_signed_receipt(Path::new(aspen_path_str), &payload_bytes, aspen_opts, caller_env)?;
        if !aspen_ok {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Process-environment convenience wrapper around [`verify_signed_bundle_envelope_with_options`].
pub fn verify_signed_bundle_envelope(
    bundle_bytes: &[u8],
    envelope: &SignedBundleEnvelope,
    trusted_pubkeys_hex: &[String],
) -> Result<bool> {
    let aspen_opts = AspenOptions::from_cli_and_env(None, None, None, None, None);
    verify_signed_bundle_envelope_with_options(bundle_bytes, envelope, trusted_pubkeys_hex, false, &aspen_opts, None)
}

/// Read a verified CAS bundle file and unwrap `SignedCasBundleWrapper.bundle` if it is a
/// self-contained `lattice.pre-commit-signed-cas-bundle.v1` file, returning the inner JSON value.
pub fn unwrap_signed_cas_bundle_value(path: &Path) -> Result<serde_json::Value> {
    let bytes = read_regular_nofollow_bytes(path)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| Error::Config {
        message: format!("invalid CAS bundle JSON {}: {error}", path.display()),
    })?;
    if value.get("schema").and_then(serde_json::Value::as_str) == Some(PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA) {
        let wrapper: SignedCasBundleWrapper = serde_json::from_value(value).map_err(|error| Error::Config {
            message: format!("invalid signed CAS bundle wrapper {}: {error}", path.display()),
        })?;
        Ok(wrapper.bundle)
    } else {
        Ok(value)
    }
}

/// Ingest a local regular file into Mantle's local CA store via `mantle store add-path --json`,
/// using explicit `caller_env` when provided (refusing symlinks fail-closed and enforcing a
/// timeout).
pub fn ingest_mantle_store_path_with_env(
    artifact_path: &Path,
    state_dir: Option<&Path>,
    caller_env: Option<&BTreeMap<String, String>>,
) -> Result<String> {
    let _ = open_regular_nofollow(artifact_path).map_err(|error| Error::Config {
        message: format!(
            "refusing to ingest symlink or non-regular file {} into Mantle store: {error}",
            artifact_path.display()
        ),
    })?;

    let mantle_bin = resolve_binary_in_env("mantle", caller_env).ok_or_else(|| Error::Config {
        message: "mantle binary not found in PATH".to_owned(),
    })?;
    let mut cmd = Command::new(mantle_bin);
    cmd.args(["store", "add-path", "--json"]);
    if let Some(dir) = state_dir {
        ensure_dir_0700(dir)?;
        cmd.arg("--state-dir").arg(dir);
    }
    cmd.arg(artifact_path);
    apply_mantle_subprocess_env(&mut cmd, caller_env);

    let output = run_command_with_timeout(&mut cmd, SUBPROCESS_TIMEOUT)?;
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| Error::Config {
            message: "mantle store add-path JSON missing 'store_path'".to_owned(),
        })
}

/// Process-environment convenience wrapper around [`ingest_mantle_store_path_with_env`].
pub fn ingest_mantle_store_path(artifact_path: &Path, state_dir: Option<&Path>) -> Result<String> {
    ingest_mantle_store_path_with_env(artifact_path, state_dir, None)
}

/// Pin a Mantle store path in Aspen via `aspen mantle-coord lease-pin --json`.
///
/// Fails closed if Aspen JSON omits or empties `path`, and enforces a bounded subprocess timeout.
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

    let mut cmd = Command::new(aspen_bin);
    cmd.args(["mantle-coord", "lease-pin", "--state-root"])
        .arg(state_root)
        .args(["--lease-id", lease_id, "--host", host, "--path", store_path])
        .args([
            "--now-ms",
            &now_ms.to_string(),
            "--ttl-ms",
            &ttl_ms.to_string(),
            "--json",
        ]);
    let output = run_command_with_timeout(&mut cmd, SUBPROCESS_TIMEOUT)?;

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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| Error::Config {
            message: "aspen mantle-coord lease-pin JSON missing non-empty 'path'".to_owned(),
        })?;
    let lease = parsed.get("lease");
    let created_at_ms =
        lease.and_then(|l| l.get("created_at_ms")).and_then(serde_json::Value::as_u64).unwrap_or(now_ms);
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

/// Share a local CAS bundle: optionally embed a self-contained Ed25519 (+ optional `--aspen-sign`)
/// signature inside the shared bundle file (`lattice.pre-commit-signed-cas-bundle.v1`), compute its
/// 16 KiB Bao manifest + standard `content_blake3`, optionally ingest into Mantle CA store,
/// optionally pin an Aspen GC lease, and unless `--no-serve`, publish via live `mantle share
/// --json` and immediately print+flush the `CasShareReport` BEFORE waiting for `--serve-secs`.
pub fn share_cas_bundle(args: &PreCommitCasShareArgs, bundle_path: &Path) -> Result<CasShareReport> {
    let raw_input_bytes = read_regular_nofollow_bytes(bundle_path).map_err(|error| Error::Config {
        message: format!("refusing to share symlink or unreadable bundle {}: {error}", bundle_path.display()),
    })?;

    let target_path = args.out.as_deref().unwrap_or(bundle_path);
    let base_state_dir = args
        .cas_dir
        .clone()
        .or_else(|| target_path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let aspen_opts = AspenOptions::from_cli_and_env(
        args.aspen_key.as_deref(),
        None,
        args.aspen_trust_root.as_deref(),
        args.aspen_signer.as_deref(),
        None,
    );

    let (shared_bytes, signed, signer_pubkey_hex) = if args.sign {
        let aspen_dir = base_state_dir.join("aspen-receipts");
        if let Ok(parsed_json) = serde_json::from_slice::<serde_json::Value>(&raw_input_bytes) {
            // Unwrap if already a self-contained signed bundle so re-sharing is idempotent.
            let inner_value = if parsed_json.get("schema").and_then(serde_json::Value::as_str)
                == Some(PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA)
            {
                let existing: SignedCasBundleWrapper =
                    serde_json::from_value(parsed_json).map_err(|error| Error::Config {
                        message: format!("invalid signed CAS bundle {}: {error}", bundle_path.display()),
                    })?;
                existing.bundle
            } else {
                parsed_json
            };
            let canonical_inner_bytes = serde_json::to_vec(&inner_value).map_err(|error| Error::Config {
                message: format!("failed to canonicalize inner CAS bundle JSON: {error}"),
            })?;
            let sig_env = sign_bundle_bytes_with_options(
                &canonical_inner_bytes,
                args.key.as_deref(),
                args.aspen_sign,
                Some(&aspen_dir),
                &aspen_opts,
                None,
            )?;
            let pubkey = sig_env.signer_pubkey_hex.clone();
            let wrapped = SignedCasBundleWrapper {
                schema: PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA.to_owned(),
                signature: sig_env,
                bundle: inner_value,
            };
            let wrapped_bytes = serde_json::to_vec_pretty(&wrapped).map_err(|error| Error::Config {
                message: format!("failed to serialize self-contained signed CAS bundle: {error}"),
            })?;
            write_bytes_atomic_0600(target_path, &wrapped_bytes)?;
            (wrapped_bytes, true, Some(pubkey))
        } else {
            // Non-JSON raw artifact fallback: write target and legacy `.sig.json` sidecar.
            if target_path != bundle_path {
                write_bytes_atomic_0600(target_path, &raw_input_bytes)?;
            }
            let sig_env = sign_bundle_bytes_with_options(
                &raw_input_bytes,
                args.key.as_deref(),
                args.aspen_sign,
                Some(&aspen_dir),
                &aspen_opts,
                None,
            )?;
            let pubkey = sig_env.signer_pubkey_hex.clone();
            let sig_sidecar_path = sidecar_path_for(target_path, "sig.json");
            write_json_atomic_0600(&sig_sidecar_path, &sig_env)?;
            (raw_input_bytes, true, Some(pubkey))
        }
    } else {
        if target_path != bundle_path {
            write_bytes_atomic_0600(target_path, &raw_input_bytes)?;
        }
        (raw_input_bytes, false, None)
    };

    let manifest = compute_bao_manifest(&shared_bytes);
    let content_blake3 =
        manifest.content_blake3.clone().unwrap_or_else(|| blake3::hash(&shared_bytes).to_hex().to_string());
    let bao_sidecar_path = sidecar_path_for(target_path, "bao.json");
    write_json_atomic_0600(&bao_sidecar_path, &manifest)?;

    let mantle_store_path = if args.mantle_store || args.lease_pin {
        let mantle_state = base_state_dir.join("mantle-state");
        Some(ingest_mantle_store_path(target_path, Some(&mantle_state))?)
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

    if args.no_serve {
        return Ok(CasShareReport {
            schema: PRE_COMMIT_CAS_SHARE_SCHEMA.to_owned(),
            bundle_path: target_path.display().to_string(),
            bao_root_blake3: manifest.root_blake3,
            content_blake3,
            bao_chunk_count: manifest.chunk_hashes.len(),
            mantle_store_path,
            aspen_lease_id,
            iroh_ticket: None,
            signed,
            signer_pubkey_hex,
        });
    }

    let (ticket, mut child) = spawn_mantle_share_and_read_ticket(target_path)?;
    let report = CasShareReport {
        schema: PRE_COMMIT_CAS_SHARE_SCHEMA.to_owned(),
        bundle_path: target_path.display().to_string(),
        bao_root_blake3: manifest.root_blake3,
        content_blake3,
        bao_chunk_count: manifest.chunk_hashes.len(),
        mantle_store_path,
        aspen_lease_id,
        iroh_ticket: Some(ticket),
        signed,
        signer_pubkey_hex,
    };
    // Emit and flush the report (including `iroh_ticket`) IMMEDIATELY while the Iroh listener is
    // live — BEFORE entering `--serve-secs` wait loop or blocking on `child.wait()`.
    emit_cas_share_report(&report, args.json)?;

    if let Some(secs) = args.serve_secs {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if child.try_wait().map_err(|source| Error::Io { source })?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        child.kill_and_wait();
    } else if let Err(err) = child.wait() {
        tracing::warn!(%err, "failed waiting on mantle share child process");
    }

    Ok(report)
}

/// CLI entrypoint for `lattice pre-commit cas-share` when given an exported or existing bundle
/// path.
///
/// Emits `lattice.pre-commit-cas-share.v1` JSON when `args.json` is true (or a concise human
/// summary otherwise) and returns `Ok(0)` on success.
pub fn run_cas_share_with_bundle(args: &PreCommitCasShareArgs, bundle_path: &Path) -> Result<i32> {
    let report = share_cas_bundle(args, bundle_path)?;
    // When serving live (with or without `--serve-secs`), `share_cas_bundle` already emitted
    // and flushed the report immediately after capturing the Iroh ticket.
    if args.no_serve {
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
    std::io::stdout().flush().map_err(|source| Error::Io { source })?;
    Ok(())
}

/// Guard ensuring a spawned child subprocess is always killed and reaped on drop.
struct KillOnDropChild {
    child: Option<std::process::Child>,
}

impl KillOnDropChild {
    fn new(child: std::process::Child) -> Self {
        Self { child: Some(child) }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(c) => {
                let res = c.try_wait()?;
                if res.is_some() {
                    self.child = None;
                }
                Ok(res)
            }
            None => Ok(None),
        }
    }

    fn wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.child.take() {
            Some(mut c) => c.wait().map(Some),
            None => Ok(None),
        }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut c) = self.child.take() {
            if let Err(err) = c.kill()
                && err.kind() != std::io::ErrorKind::InvalidInput
            {
                tracing::debug!(%err, "failed to kill subprocess");
            }
            if let Err(err) = c.wait() {
                tracing::debug!(%err, "failed to reap subprocess");
            }
        }
    }
}

impl Drop for KillOnDropChild {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn drain_pipe_to_vec<R: std::io::Read>(mut pipe: R, label: &'static str) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Err(err) = pipe.read_to_end(&mut buf) {
        tracing::debug!(stream = label, %err, "subprocess pipe drain ended with error");
    }
    buf
}

fn join_drain_handle(handle: std::thread::JoinHandle<Vec<u8>>, label: &'static str) -> Vec<u8> {
    match handle.join() {
        Ok(bytes) => bytes,
        Err(_) => {
            tracing::warn!(stream = label, "subprocess pipe drain thread panicked");
            Vec::new()
        }
    }
}

fn join_and_discard_drain_handle(handle: std::thread::JoinHandle<Vec<u8>>, label: &'static str) {
    if handle.join().is_err() {
        tracing::warn!(stream = label, "subprocess pipe drain thread panicked");
    }
}

/// Execute `cmd` with piped stdout/stderr drained on background threads (preventing 64 KiB pipe
/// deadlocks) and enforce `timeout`, killing and reaping the child on timeout or error.
pub fn run_command_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut raw_child = cmd.spawn().map_err(|source| Error::Io { source })?;
    let stdout_pipe = raw_child.stdout.take();
    let stderr_pipe = raw_child.stderr.take();
    let mut child = KillOnDropChild::new(raw_child);

    let stdout_handle =
        std::thread::spawn(move || stdout_pipe.map_or_else(Vec::new, |pipe| drain_pipe_to_vec(pipe, "stdout")));
    let stderr_handle =
        std::thread::spawn(move || stderr_pipe.map_or_else(Vec::new, |pipe| drain_pipe_to_vec(pipe, "stderr")));

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|source| Error::Io { source })? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill_and_wait();
            join_and_discard_drain_handle(stdout_handle, "stdout");
            join_and_discard_drain_handle(stderr_handle, "stderr");
            return Err(Error::Config {
                message: format!("subprocess timed out after {}s", timeout.as_secs()),
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let stdout = join_drain_handle(stdout_handle, "stdout");
    let stderr = join_drain_handle(stderr_handle, "stderr");
    Ok(Output { status, stdout, stderr })
}

fn read_first_json_object_from_reader<R: std::io::Read>(reader: R) -> std::io::Result<String> {
    let mut buf_reader = BufReader::new(reader);
    let mut json_buf = String::new();
    let mut line = String::new();
    let mut depth: i32 = 0;
    let mut saw_open = false;
    let mut in_string = false;
    let mut escaped = false;

    loop {
        line.clear();
        let n = buf_reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        for ch in line.chars() {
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
                '{' => {
                    depth += 1;
                    saw_open = true;
                }
                '}' => {
                    depth -= 1;
                }
                _ => {}
            }
        }
        json_buf.push_str(&line);
        if saw_open && depth <= 0 {
            break;
        }
    }
    Ok(json_buf)
}

fn spawn_mantle_share_and_read_ticket(bundle_path: &Path) -> Result<(String, KillOnDropChild)> {
    let mantle_bin = which::which("mantle").map_err(|_| Error::Config {
        message: "mantle binary not found in PATH for Iroh P2P sharing".to_owned(),
    })?;
    let mut raw_child = Command::new(mantle_bin)
        .args(["share", "--json"])
        .arg(bundle_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Error::Io { source })?;

    let stdout = raw_child.stdout.take().ok_or_else(|| Error::Config {
        message: "failed to capture mantle share stdout".to_owned(),
    })?;
    let stderr = raw_child.stderr.take();
    let mut child = KillOnDropChild::new(raw_child);

    // Drain stderr continuously on a background thread so `mantle share` can never deadlock on a
    // full 64 KiB pipe buffer during long serves.
    let stderr_handle =
        std::thread::spawn(move || stderr.map_or_else(Vec::new, |pipe| drain_pipe_to_vec(pipe, "stderr")));

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = read_first_json_object_from_reader(stdout);
        if tx.send(res).is_err() {
            tracing::debug!("mantle share JSON reader receiver already dropped");
        }
    });

    let json_buf = match rx.recv_timeout(SUBPROCESS_TIMEOUT) {
        Ok(Ok(buf)) => buf,
        Ok(Err(source)) => {
            child.kill_and_wait();
            join_and_discard_drain_handle(stderr_handle, "stderr");
            return Err(Error::Io { source });
        }
        Err(_) => {
            child.kill_and_wait();
            let stderr_bytes = join_drain_handle(stderr_handle, "stderr");
            return Err(Error::Config {
                message: format!(
                    "mantle share --json timed out waiting for ticket after {}s: {}",
                    SUBPROCESS_TIMEOUT.as_secs(),
                    String::from_utf8_lossy(&stderr_bytes).trim()
                ),
            });
        }
    };

    let parsed: serde_json::Value = match serde_json::from_str(json_buf.trim()) {
        Ok(val) => val,
        Err(error) => {
            child.kill_and_wait();
            let stderr_bytes = join_drain_handle(stderr_handle, "stderr");
            return Err(Error::Config {
                message: format!(
                    "failed to parse mantle share --json output: {error} (stderr: {})",
                    String::from_utf8_lossy(&stderr_bytes).trim()
                ),
            });
        }
    };

    let ticket = match parsed
        .get("ticket")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
    {
        Some(t) => t,
        None => {
            child.kill_and_wait();
            join_and_discard_drain_handle(stderr_handle, "stderr");
            return Err(Error::Config {
                message: "mantle share --json output missing 'ticket'".to_owned(),
            });
        }
    };

    Ok((ticket, child))
}

/// Pull (from an Iroh `BlobTicket` via `mantle pull`) or load (from a local path) a CAS bundle,
/// verify its Bao slice/root (supporting both 16 KiB Bao root and standard BLAKE3 root), verify
/// self-contained `lattice.pre-commit-signed-cas-bundle.v1` or legacy `.sig.json` signatures
/// fail-closed against a non-empty trust allowlist when `--require-signed` is set, and return the
/// verified local bundle path along with [`CasPullVerification`] metadata.
pub fn pull_cas_bundle(args: &PreCommitCasPullArgs) -> Result<(PathBuf, CasPullVerification)> {
    let source_trimmed = args.source.trim();
    if source_trimmed.is_empty() {
        return Err(Error::Config {
            message: "cas-pull source must be non-empty".to_owned(),
        });
    }

    let parsed_range = match args.range.as_deref() {
        Some(range) => Some(validate_byte_range(range)?),
        None => None,
    };

    let source_path = Path::new(source_trimmed);
    let (local_bundle_path, fetched_via_iroh, sidecar_origin_path) = if source_path.exists() {
        let raw_source_bytes = read_regular_nofollow_bytes(source_path).map_err(|error| Error::Config {
            message: format!("refusing to pull symlink or unreadable bundle {}: {error}", source_path.display()),
        })?;

        if let Some((offset, len)) = parsed_range {
            let file_len = raw_source_bytes.len() as u64;
            if offset >= file_len {
                return Err(Error::Config {
                    message: format!(
                        "range offset {offset} exceeds source file length {file_len} for {}",
                        source_path.display()
                    ),
                });
            }
            let start = usize::try_from(offset).map_err(|_| Error::Config {
                message: "range offset exceeds addressable usize".to_owned(),
            })?;
            let end_u64 = offset.saturating_add(len).min(file_len);
            let end = usize::try_from(end_u64).map_err(|_| Error::Config {
                message: "range end exceeds addressable usize".to_owned(),
            })?;
            let slice = &raw_source_bytes[start..end];
            let dest = match args.out.as_deref() {
                Some(out) => out.to_path_buf(),
                None => resolve_pull_destination(args, source_trimmed)?,
            };
            write_bytes_atomic_0600(&dest, slice)?;
            (dest, false, Some(source_path.to_path_buf()))
        } else {
            let dest = match args.out.as_deref() {
                Some(out) if out != source_path => {
                    write_bytes_atomic_0600(out, &raw_source_bytes)?;
                    out.to_path_buf()
                }
                _ => source_path.to_path_buf(),
            };
            (dest, false, Some(source_path.to_path_buf()))
        }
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

        let output = run_command_with_timeout(&mut cmd, SUBPROCESS_TIMEOUT)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(Error::Config {
                message: format!("mantle pull failed (status {}): {} {}", output.status, stderr.trim(), stdout.trim()),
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

    let bundle_bytes = read_regular_nofollow_bytes(&local_bundle_path)?;
    let manifest = compute_bao_manifest(&bundle_bytes);
    let content_blake3 =
        manifest.content_blake3.clone().unwrap_or_else(|| blake3::hash(&bundle_bytes).to_hex().to_string());

    let mut bao_verified = fetched_via_iroh;
    let mut reported_bao_root = manifest.root_blake3.clone();
    let mut reported_chunk_count = manifest.chunk_hashes.len();

    let sidecar_manifest_opt =
        if let Some(bao_sidecar) = find_sidecar(&local_bundle_path, sidecar_origin_path.as_deref(), "bao.json") {
            let raw = read_regular_nofollow_bytes(&bao_sidecar)?;
            let sidecar_manifest: BaoChunkManifest = serde_json::from_slice(&raw).map_err(|error| Error::Config {
                message: format!("invalid Bao manifest sidecar {}: {error}", bao_sidecar.display()),
            })?;
            if let Some((offset, _)) = parsed_range {
                verify_bao_slice(&sidecar_manifest, offset, &bundle_bytes)?;
                reported_bao_root = sidecar_manifest.root_blake3.clone();
                reported_chunk_count = sidecar_manifest.chunk_hashes.len();
            } else {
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
            bao_verified = true;
            Some(sidecar_manifest)
        } else {
            None
        };

    if let Some(expected_root) = args.expected_bao_root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if parsed_range.is_some() {
            let Some(sidecar) = &sidecar_manifest_opt else {
                return Err(Error::Config {
                    message: format!(
                        "cannot verify --expected-bao-root '{expected_root}' on a partial --range pull without a .bao.json manifest sidecar"
                    ),
                });
            };
            let matches_bao = sidecar.root_blake3.eq_ignore_ascii_case(expected_root);
            let matches_content =
                sidecar.content_blake3.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(expected_root));
            if !(matches_bao || matches_content) {
                return Err(Error::Config {
                    message: format!(
                        "expected Bao/BLAKE3 root '{expected_root}' does not match manifest root '{}' (content={:?})",
                        sidecar.root_blake3, sidecar.content_blake3
                    ),
                });
            }
            bao_verified = true;
        } else {
            let matches_bao = manifest.root_blake3.eq_ignore_ascii_case(expected_root);
            let matches_content = content_blake3.eq_ignore_ascii_case(expected_root);
            if !(matches_bao || matches_content) {
                return Err(Error::Config {
                    message: format!(
                        "expected Bao/BLAKE3 root '{expected_root}' does not match pulled bundle root '{}' (content_blake3='{}')",
                        manifest.root_blake3, content_blake3
                    ),
                });
            }
            bao_verified = true;
        }
    }

    let must_be_signed = args.require_signed || !args.trusted_pubkey.is_empty() || args.verify_aspen;
    let effective_trusted_pubkeys = if must_be_signed {
        let resolved = resolve_effective_trusted_pubkeys(&args.trusted_pubkey, None, None)?;
        if resolved.is_empty() {
            return Err(Error::Config {
                message: format!(
                    "signature verification requested (--require-signed / --verify-aspen) but no trusted Ed25519 pubkeys are configured (pass --trusted-pubkey, set {LATTICE_TRUSTED_PUBKEYS_ENV}, or initialize a local host signing key)"
                ),
            });
        }
        resolved
    } else {
        Vec::new()
    };

    let aspen_opts = AspenOptions::from_cli_and_env(
        args.aspen_key.as_deref(),
        args.aspen_key_ledger.as_deref(),
        args.aspen_trust_root.as_deref(),
        args.aspen_signer.as_deref(),
        None,
    );

    // Check for self-contained signed CAS bundle (`lattice.pre-commit-signed-cas-bundle.v1`) FIRST
    // (when pulling a full bundle), then fall back to legacy `.sig.json` sidecar.
    let embedded_wrapper: Option<SignedCasBundleWrapper> = if parsed_range.is_none() {
        serde_json::from_slice::<serde_json::Value>(&bundle_bytes)
            .ok()
            .filter(|v| {
                v.get("schema").and_then(serde_json::Value::as_str) == Some(PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA)
            })
            .map(|v| {
                serde_json::from_value::<SignedCasBundleWrapper>(v).map_err(|error| Error::Config {
                    message: format!(
                        "invalid self-contained signed CAS bundle {}: {error}",
                        local_bundle_path.display()
                    ),
                })
            })
            .transpose()?
    } else {
        None
    };

    let (signed, signature_verified, signer_pubkey_hex) = if let Some(wrapper) = embedded_wrapper {
        let canonical_inner = serde_json::to_vec(&wrapper.bundle).map_err(|error| Error::Config {
            message: format!("failed to canonicalize embedded CAS bundle: {error}"),
        })?;
        let verified = verify_signed_bundle_envelope_with_options(
            &canonical_inner,
            &wrapper.signature,
            &effective_trusted_pubkeys,
            args.verify_aspen,
            &aspen_opts,
            None,
        )?;
        if !verified {
            return Err(Error::Config {
                message: format!(
                    "Ed25519/Aspen embedded signature verification FAILED for bundle {} (signer={})",
                    local_bundle_path.display(),
                    wrapper.signature.signer_pubkey_hex
                ),
            });
        }
        // Cryptographically signed embedded bundle binds the inner payload's Bao root.
        bao_verified = true;
        (true, true, Some(wrapper.signature.signer_pubkey_hex))
    } else if let Some(sig_sidecar) = find_sidecar(&local_bundle_path, sidecar_origin_path.as_deref(), "sig.json") {
        let raw = read_regular_nofollow_bytes(&sig_sidecar)?;
        let sig_env: SignedBundleEnvelope = serde_json::from_slice(&raw).map_err(|error| Error::Config {
            message: format!("invalid bundle signature sidecar {}: {error}", sig_sidecar.display()),
        })?;
        let verified = verify_signed_bundle_envelope_with_options(
            &bundle_bytes,
            &sig_env,
            &effective_trusted_pubkeys,
            args.verify_aspen,
            &aspen_opts,
            None,
        )?;
        if !verified {
            return Err(Error::Config {
                message: format!(
                    "Ed25519/Aspen signature verification FAILED for bundle {} (signer={})",
                    local_bundle_path.display(),
                    sig_env.signer_pubkey_hex
                ),
            });
        }
        bao_verified = true;
        (true, true, Some(sig_env.signer_pubkey_hex))
    } else if must_be_signed {
        return Err(Error::Config {
            message: format!(
                "signature required (--require-signed / --trusted-pubkey / --verify-aspen) but bundle {} carries neither an embedded signature envelope nor a .sig.json sidecar",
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
        total_bytes: bundle_bytes.len() as u64,
        bao_root_blake3: reported_bao_root,
        content_blake3,
        bao_chunk_count: reported_chunk_count,
        bao_verified,
        signed,
        signature_verified,
        signer_pubkey_hex,
    };

    Ok((local_bundle_path, verification))
}

fn resolve_pull_destination(args: &PreCommitCasPullArgs, source_id: &str) -> Result<PathBuf> {
    if let Some(out) = args.out.as_deref() {
        return Ok(out.to_path_buf());
    }
    let id_hash = blake3::hash(source_id.as_bytes()).to_hex().to_string();
    let filename = format!("bundle-{}.json", &id_hash[..16]);
    if let Some(cas_dir) = args.cas_dir.as_deref() {
        return Ok(cas_dir.join("pulled").join(filename));
    }
    Ok(std::env::temp_dir().join("lattice-cas-pulled").join(filename))
}

fn validate_byte_range(range: &str) -> Result<(u64, u64)> {
    let Some((offset_str, len_str)) = range.split_once(':') else {
        return Err(Error::Config {
            message: format!("invalid --range '{range}': expected '<offset>:<len>'"),
        });
    };
    let offset: u64 = offset_str.parse().map_err(|_| Error::Config {
        message: format!("invalid --range offset '{offset_str}'"),
    })?;
    let len: u64 = len_str.parse().map_err(|_| Error::Config {
        message: format!("invalid --range length '{len_str}'"),
    })?;
    if len == 0 {
        return Err(Error::Config {
            message: format!("invalid --range '{range}': length must be greater than 0"),
        });
    }
    if offset.checked_add(len).is_none() {
        return Err(Error::Config {
            message: format!("invalid --range '{range}': offset + len overflow"),
        });
    }
    Ok((offset, len))
}

// ============================================================================
// Internal Helpers (Atomic 0600/0700 IO, O_NOFOLLOW, Hex/Trust Validation)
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
    if open_regular_nofollow(&p).is_ok() {
        return Some(p);
    }
    if let Some(orig) = origin {
        let o = sidecar_path_for(orig, suffix);
        if open_regular_nofollow(&o).is_ok() {
            return Some(o);
        }
    }
    None
}

fn open_regular_nofollow(path: &Path) -> Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).map_err(|source| Error::Io { source })?;
    let meta = file.metadata().map_err(|source| Error::Io { source })?;
    if !meta.is_file() {
        return Err(Error::Config {
            message: format!("path {} is not a regular file", path.display()),
        });
    }
    Ok(file)
}

fn read_regular_nofollow_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut file = open_regular_nofollow(path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|source| Error::Io { source })?;
    Ok(buf)
}

fn env_val_truthy(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
}

fn is_canonical_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_pubkey_trusted(signer_pubkey_hex: &str, trusted_pubkeys_hex: &[String]) -> bool {
    trusted_pubkeys_hex.iter().any(|candidate| candidate.trim().eq_ignore_ascii_case(signer_pubkey_hex))
}

fn current_epoch_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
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

/// Create `dir` (and parents) with mode `0700`, refusing symlinks or non-directories fail-closed.
pub fn ensure_dir_0700(dir: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(Error::Config {
                message: format!("{KEY_SECURITY_ERROR_PREFIX} refusing to use symlinked directory {}", dir.display()),
            });
        }
        if !meta.is_dir() {
            return Err(Error::Config {
                message: format!("path {} exists and is not a directory", dir.display()),
            });
        }
    }
    fs::create_dir_all(dir).map_err(|source| Error::Io { source })?;
    let meta = fs::symlink_metadata(dir).map_err(|source| Error::Io { source })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(Error::Config {
            message: format!("{KEY_SECURITY_ERROR_PREFIX} refusing symlinked or non-directory path {}", dir.display()),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|source| Error::Io { source })?;
    }
    Ok(())
}

fn set_file_mode_0600(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|source| Error::Io { source })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::Config {
            message: format!("refusing to chmod symlink or non-file {}", path.display()),
        });
    }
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
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn remove_temp_file_logged(path: &Path) {
    if let Err(err) = fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %err, "failed to remove temporary mesh file");
    }
}

fn write_bytes_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| Error::Io { source })?;
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("mesh");
    let tmp = unique_temp_path(parent, stem, "tmp");
    if let Err(source) = create_new_file_0600(&tmp, bytes) {
        remove_temp_file_logged(&tmp);
        return Err(Error::Io { source });
    }
    if let Err(source) = fs::rename(&tmp, path) {
        remove_temp_file_logged(&tmp);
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
        assert_eq!(manifest.content_blake3.as_deref(), Some(blake3::hash(&[]).to_hex().as_str()));
        verify_bao_slice(&manifest, 0, &[]).expect("empty slice verifies empty manifest");
    }

    #[test]
    fn bao_multichunk_streaming_matches_in_memory() {
        let data: Vec<u8> = (0..(BAO_CHUNK_BYTES * 3 + 777)).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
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
    fn validate_byte_range_checks_format_and_rejects_zero_len() {
        assert_eq!(validate_byte_range("0:16384").expect("valid range"), (0, 16_384));
        assert!(validate_byte_range("0:0").is_err(), "zero-length range must be rejected");
        assert!(validate_byte_range("16384:0").is_err(), "zero-length range must be rejected");
        assert!(validate_byte_range("16384").is_err());
        assert!(validate_byte_range("abc:10").is_err());
        assert!(validate_byte_range("0:xyz").is_err());
    }

    #[test]
    fn json_framing_ignores_braces_inside_quoted_strings() {
        let sample = "{\"path\":\"/tmp/dir{with}braces/file.json\",\"ticket\":\"blob123\"}\nextra";
        let framed = read_first_json_object_from_reader(std::io::Cursor::new(sample)).expect("framed json");
        let parsed: serde_json::Value = serde_json::from_str(framed.trim()).expect("valid json");
        assert_eq!(parsed["ticket"], "blob123");
    }

    #[test]
    fn aspen_subject_ref_matches_canonical_preserves_hash() {
        let ref_val = compute_aspen_subject_ref(br#"{"hello":"world"}"#).expect("subject ref");
        assert_eq!(ref_val, "blake3:2960650d78e0a3b84f5d701a34b300f00d2b569ccc972577f8781cd859194ccf");
    }
}
