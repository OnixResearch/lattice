//! Pillar #5a: Valence Proof-Cache Short-Circuit + Signed Receipt & Lineage Emitter.
//!
//! Computes exact bit-for-bit `valence-core::proof_cache` content-addressed keys,
//! reads BOTH single-file `valence.verification-cache.v1` stores AND Valence's
//! O(1) sharded store directories (`<dir>/<key[0..2]>/<key_hash>.json` and
//! `<dir>/by-fn/<fn[0..2]>/<fn_hash>.json`), enforces fail-closed short-circuiting,
//! and emits canonical `valence.verification-receipt.v1` + `valence.lineage-graph.v1`
//! bundles with optional BLAKE3 keyed-MAC attestation.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;

use serde::Deserialize;
use serde::Serialize;

use super::hash_length_prefixed;
use super::write_bytes_atomic;

/// Canonical length of a lowercase hexadecimal BLAKE3 digest.
pub const BLAKE3_HEX_LEN: usize = 64;

/// Schema identifier for Lattice's Valence short-circuit outcome.
pub const VALENCE_GATE_SCHEMA: &str = "lattice.valence-gate.v1";

/// Schema identifier for Lattice's emitted receipt + lineage bundle.
pub const GATE_RECEIPT_BUNDLE_SCHEMA: &str = "lattice.valence-receipt-bundle.v1";

/// Domain separator for content-addressed proof-cache keys
/// (matches `valence-core::proof_cache::PROOF_CACHE_KEY_DOMAIN`).
pub const PROOF_CACHE_KEY_DOMAIN: &str = "valence.proof-cache.key.v1";

/// Schema identifier for an individual cached verification receipt.
pub const VERIFICATION_RECEIPT_SCHEMA: &str = "valence.verification-receipt.v1";

/// Schema identifier for a serialized single-file verification cache store.
pub const VERIFICATION_CACHE_SCHEMA: &str = "valence.verification-cache.v1";

/// Schema identifier for serialized Valence lineage graphs.
pub const LINEAGE_GRAPH_SCHEMA: &str = "valence.lineage-graph.v1";

/// Domain separator for cryptographic receipt attestation payloads
/// (matches `valence-core::proof_cache::RECEIPT_ATTESTATION_DOMAIN`).
pub const RECEIPT_ATTESTATION_DOMAIN: &str = "valence.receipt-attestation.v1";

/// Algorithm identifier for pure BLAKE3 keyed-MAC receipt attestations
/// (matches `valence-core::proof_cache::RECEIPT_ATTESTATION_ALG_BLAKE3_MAC`).
pub const RECEIPT_ATTESTATION_ALG_BLAKE3_MAC: &str = "blake3-keyed-mac-v1";

const BY_FN_DIR: &str = "by-fn";

/// Returns `true` iff `value` is a canonical lowercase 64-character hexadecimal BLAKE3 digest.
#[must_use]
pub fn is_canonical_blake3_hex(value: &str) -> bool {
    value.len() == BLAKE3_HEX_LEN
        && value
            .as_bytes()
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validates that `value` is a canonical lowercase 64-character BLAKE3 hex digest.
pub fn validate_blake3_hex(field: &str, value: &str) -> Result<(), String> {
    if is_canonical_blake3_hex(value) {
        Ok(())
    } else {
        Err(format!(
            "field `{field}` must be a canonical lowercase {BLAKE3_HEX_LEN}-char BLAKE3 hex digest, got `{value}`"
        ))
    }
}

/// Normalizes a Valence verifier kind into its canonical lowercase snake_case wire name.
pub fn normalize_verifier_kind(kind: &str) -> Result<&'static str, String> {
    match kind {
        "lean4_proof" | "lean4-proof" => Ok("lean4_proof"),
        "kani_harness" | "kani-harness" => Ok("kani_harness"),
        "verus_proof" | "verus-proof" => Ok("verus_proof"),
        "octet_fcis_pure" | "octet-fcis-pure" => Ok("octet_fcis_pure"),
        "vein_semantic_equiv" | "vein-semantic-equiv" => Ok("vein_semantic_equiv"),
        "chaos_control_dst" | "chaos-control-dst" => Ok("chaos_control_dst"),
        "kamacite_contract" | "kamacite-contract" => Ok("kamacite_contract"),
        "noble_npkg" | "noble-npkg" => Ok("noble_npkg"),
        "nickel_contract" | "nickel-contract" => Ok("nickel_contract"),
        other => Err(format!(
            "unknown verification kind `{other}`; expected one of: \
             lean4_proof, kani_harness, verus_proof, octet_fcis_pure, \
             vein_semantic_equiv, chaos_control_dst, kamacite_contract, \
             noble_npkg, nickel_contract"
        )),
    }
}

/// Computes the canonical `valence-core::proof_cache` content-addressed key hash:
/// `BLAKE3(len_prefixed("valence.proof-cache.key.v1") || len_prefixed(canonical_fn_blake3) ||
///  len_prefixed(contract_hash) || len_prefixed(policy_hash) || len_prefixed(verifier_kind))`.
///
/// Fails closed if any digest is not a strict lowercase 64-hex BLAKE3 digest or if
/// `verifier_kind` is unknown.
pub fn compute_valence_key_hash(
    canonical_fn_blake3: &str,
    contract_hash: &str,
    policy_hash: &str,
    verifier_kind: &str,
) -> Result<String, String> {
    validate_blake3_hex("canonical_fn_blake3", canonical_fn_blake3)?;
    validate_blake3_hex("contract_hash", contract_hash)?;
    validate_blake3_hex("policy_hash", policy_hash)?;
    let canonical_kind = normalize_verifier_kind(verifier_kind)?;

    let mut hasher = blake3::Hasher::new();
    hash_length_prefixed(&mut hasher, PROOF_CACHE_KEY_DOMAIN.as_bytes());
    hash_length_prefixed(&mut hasher, canonical_fn_blake3.as_bytes());
    hash_length_prefixed(&mut hasher, contract_hash.as_bytes());
    hash_length_prefixed(&mut hasher, policy_hash.as_bytes());
    hash_length_prefixed(&mut hasher, canonical_kind.as_bytes());
    Ok(hasher.finalize().to_hex().to_string())
}

/// Default provenance badge matching `valence-core::proof_cache::VerificationKind`.
#[must_use]
pub fn default_provenance_badge(verifier_kind: &str, verdict: ValenceVerdict) -> &'static str {
    match verdict {
        ValenceVerdict::Verified => match verifier_kind {
            "lean4_proof" => "✓ Lean 4 proved",
            "kani_harness" => "✓ Kani panic-free",
            "verus_proof" => "✓ Verus proved",
            "octet_fcis_pure" => "✓ FCIS pure",
            "vein_semantic_equiv" => "✓ Vein equiv",
            "chaos_control_dst" => "✓ ChaosControl DST",
            "kamacite_contract" => "✓ Kamacite contract",
            "noble_npkg" => "✓ Noble .npkg v3 proved",
            "nickel_contract" => "✓ Nickel contract verified",
            _ => "✓ Verified",
        },
        ValenceVerdict::Refuted => match verifier_kind {
            "lean4_proof" => "✗ Lean 4 refuted",
            "kani_harness" => "✗ Kani refuted",
            "verus_proof" => "✗ Verus refuted",
            "octet_fcis_pure" => "✗ FCIS impure",
            "vein_semantic_equiv" => "✗ Vein diverged",
            "chaos_control_dst" => "✗ ChaosControl DST failed",
            "kamacite_contract" => "✗ Kamacite contract violated",
            "noble_npkg" => "✗ Noble .npkg v3 refuted",
            "nickel_contract" => "✗ Nickel contract violated",
            _ => "✗ Refuted",
        },
        ValenceVerdict::Unknown => match verifier_kind {
            "lean4_proof" => "? Lean 4 unknown",
            "kani_harness" => "? Kani unknown",
            "verus_proof" => "? Verus unknown",
            "octet_fcis_pure" => "? FCIS unknown",
            "vein_semantic_equiv" => "? Vein equiv unknown",
            "chaos_control_dst" => "? ChaosControl DST unknown",
            "kamacite_contract" => "? Kamacite contract unknown",
            "noble_npkg" => "? Noble .npkg unknown",
            "nickel_contract" => "? Nickel contract unknown",
            _ => "? Unknown",
        },
    }
}

/// Verification verdict matching `valence-core::proof_cache::VerificationVerdict`.
///
/// Forms a fail-closed join-semilattice under merge: `Unknown < Verified < Refuted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValenceVerdict {
    #[serde(alias = "Verified", alias = "VERIFIED")]
    Verified,
    #[serde(alias = "Refuted", alias = "REFUTED")]
    Refuted,
    #[serde(alias = "Unknown", alias = "UNKNOWN")]
    Unknown,
}

impl ValenceVerdict {
    /// Canonical lowercase wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Refuted => "refuted",
            Self::Unknown => "unknown",
        }
    }

    const fn merge_rank(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Verified => 1,
            Self::Refuted => 2,
        }
    }
}

impl fmt::Display for ValenceVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ValenceVerdict {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "verified" => Ok(Self::Verified),
            "refuted" => Ok(Self::Refuted),
            "unknown" => Ok(Self::Unknown),
            _ => Err(format!(
                "unknown verification verdict `{value}`; expected one of: verified, refuted, unknown"
            )),
        }
    }
}

/// Cryptographic attestation envelope compatible with `valence-core::proof_cache::ReceiptAttestation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptAttestation {
    pub algorithm: String,
    pub key_id: String,
    pub payload_blake3: String,
    pub signature_hex: String,
}

/// Content-addressed verification receipt wire-compatible with
/// `valence-core::proof_cache::CachedVerificationReceipt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValenceVerificationReceipt {
    pub schema: String,
    pub key_hash: String,
    pub canonical_fn_blake3: String,
    pub contract_hash: String,
    pub policy_hash: String,
    pub verifier_kind: String,
    pub verifier_version: String,
    pub verdict: ValenceVerdict,
    pub proof_artifact_hash: Option<String>,
    pub provenance_badge: String,
    pub observed_repos: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attestation: Option<ReceiptAttestation>,
}

impl ValenceVerificationReceipt {
    /// Computes the deterministic BLAKE3 payload digest signed by [`ReceiptAttestation`],
    /// matching `valence-core::proof_cache::CachedVerificationReceipt::attestation_payload_blake3`.
    #[must_use]
    pub fn attestation_payload_blake3(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hash_length_prefixed(&mut hasher, RECEIPT_ATTESTATION_DOMAIN.as_bytes());
        hash_length_prefixed(&mut hasher, self.key_hash.as_bytes());
        hash_length_prefixed(&mut hasher, self.verdict.as_str().as_bytes());
        match &self.proof_artifact_hash {
            Some(proof_hash) => {
                hasher.update(&[1u8]);
                hash_length_prefixed(&mut hasher, proof_hash.as_bytes());
            }
            None => {
                hasher.update(&[0u8]);
            }
        }
        hasher.finalize().to_hex().to_string()
    }

    /// Validates receipt schema, canonical lowercase 64-hex digests, recomputed `key_hash`,
    /// non-empty metadata fields, and optional attestation payload consistency.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != VERIFICATION_RECEIPT_SCHEMA {
            return Err(format!(
                "invalid receipt schema `{}`; expected `{VERIFICATION_RECEIPT_SCHEMA}`",
                self.schema
            ));
        }
        let expected_key_hash = compute_valence_key_hash(
            &self.canonical_fn_blake3,
            &self.contract_hash,
            &self.policy_hash,
            &self.verifier_kind,
        )?;
        let canonical_kind = normalize_verifier_kind(&self.verifier_kind)?;
        if self.verifier_kind != canonical_kind {
            return Err(format!(
                "receipt verifier_kind `{}` must be canonical `{canonical_kind}`",
                self.verifier_kind
            ));
        }
        validate_blake3_hex("key_hash", &self.key_hash)?;
        if self.key_hash != expected_key_hash {
            return Err(format!(
                "receipt key_hash mismatch: expected `{expected_key_hash}`, found `{}`",
                self.key_hash
            ));
        }
        if self.verifier_version.trim().is_empty() {
            return Err("field `verifier_version` must not be empty".to_owned());
        }
        if let Some(proof_hash) = &self.proof_artifact_hash {
            validate_blake3_hex("proof_artifact_hash", proof_hash)?;
        }
        if self.provenance_badge.trim().is_empty() {
            return Err("field `provenance_badge` must not be empty".to_owned());
        }
        for repo in &self.observed_repos {
            if repo.trim().is_empty() {
                return Err("field `observed_repos` must not contain empty repository names".to_owned());
            }
        }
        if let Some(attestation) = &self.attestation {
            if attestation.algorithm.trim().is_empty() {
                return Err("field `attestation.algorithm` must not be empty".to_owned());
            }
            if attestation.key_id.trim().is_empty() {
                return Err("field `attestation.key_id` must not be empty".to_owned());
            }
            validate_blake3_hex("attestation.payload_blake3", &attestation.payload_blake3)?;
            validate_blake3_hex("attestation.signature_hex", &attestation.signature_hex)?;
            let expected_payload = self.attestation_payload_blake3();
            if attestation.payload_blake3 != expected_payload {
                return Err(format!(
                    "attestation payload_blake3 mismatch: expected `{expected_payload}`, found `{}`",
                    attestation.payload_blake3
                ));
            }
        }
        Ok(())
    }

    /// Signs this receipt using pure BLAKE3 keyed-MAC (`blake3-keyed-mac-v1`).
    pub fn sign_blake3_mac(
        &mut self,
        key_id: impl Into<String>,
        key_bytes: &[u8; 32],
    ) -> Result<(), String> {
        let key_id = key_id.into();
        if key_id.trim().is_empty() {
            return Err("attestation key_id must not be empty".to_owned());
        }
        self.attestation = None;
        self.validate()?;
        let payload_blake3 = self.attestation_payload_blake3();
        let signature_hex = blake3::keyed_hash(key_bytes, payload_blake3.as_bytes())
            .to_hex()
            .to_string();
        self.attestation = Some(ReceiptAttestation {
            algorithm: RECEIPT_ATTESTATION_ALG_BLAKE3_MAC.to_owned(),
            key_id,
            payload_blake3,
            signature_hex,
        });
        Ok(())
    }

    /// Verifies this receipt's pure BLAKE3 keyed-MAC attestation in constant time.
    pub fn verify_blake3_mac(&self, key_bytes: &[u8; 32]) -> Result<(), String> {
        self.validate()?;
        let Some(attestation) = self.attestation.as_ref() else {
            return Err("receipt attestation is missing".to_owned());
        };
        if attestation.algorithm != RECEIPT_ATTESTATION_ALG_BLAKE3_MAC {
            return Err(format!(
                "unsupported attestation algorithm `{}`; expected `{RECEIPT_ATTESTATION_ALG_BLAKE3_MAC}`",
                attestation.algorithm
            ));
        }
        let expected_payload = self.attestation_payload_blake3();
        if attestation.payload_blake3 != expected_payload {
            return Err(format!(
                "attestation payload_blake3 mismatch: expected `{expected_payload}`, found `{}`",
                attestation.payload_blake3
            ));
        }
        let expected_mac = blake3::keyed_hash(key_bytes, expected_payload.as_bytes());
        let provided_mac = blake3::Hash::from_hex(&attestation.signature_hex)
            .map_err(|error| format!("invalid attestation signature_hex: {error}"))?;
        if expected_mac != provided_mac {
            return Err("receipt attestation signature verification failed".to_owned());
        }
        Ok(())
    }
}

/// Single-file Valence proof-cache store (`valence.verification-cache.v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValenceVerificationCache {
    pub schema: String,
    pub entries: BTreeMap<String, ValenceVerificationReceipt>,
}

impl Default for ValenceVerificationCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ValenceVerificationCache {
    /// Creates an empty single-file Valence proof-cache store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema: VERIFICATION_CACHE_SCHEMA.to_owned(),
            entries: BTreeMap::new(),
        }
    }

    /// Validates store schema, every contained receipt, and map-key binding.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != VERIFICATION_CACHE_SCHEMA {
            return Err(format!(
                "invalid cache store schema `{}`; expected `{VERIFICATION_CACHE_SCHEMA}`",
                self.schema
            ));
        }
        for (map_key, receipt) in &self.entries {
            receipt.validate()?;
            if map_key != &receipt.key_hash {
                return Err(format!(
                    "cache map key `{map_key}` does not match receipt key_hash `{}`",
                    receipt.key_hash
                ));
            }
        }
        Ok(())
    }

    /// Inserts or merges a validated receipt using Valence's fail-closed semilattice
    /// (`Unknown < Verified < Refuted`) and repo unioning. Returns `true` if modified.
    pub fn insert_or_merge(&mut self, incoming: ValenceVerificationReceipt) -> Result<bool, String> {
        incoming.validate()?;
        let key_hash = incoming.key_hash.clone();
        match self.entries.get_mut(&key_hash) {
            None => {
                self.entries.insert(key_hash, incoming);
                Ok(true)
            }
            Some(existing) => {
                let mut changed = false;
                for repo in &incoming.observed_repos {
                    if existing.observed_repos.insert(repo.clone()) {
                        changed = true;
                    }
                }
                let incoming_rank = incoming.verdict.merge_rank();
                let existing_rank = existing.verdict.merge_rank();
                if incoming_rank > existing_rank {
                    existing.verdict = incoming.verdict;
                    existing.verifier_version = incoming.verifier_version;
                    existing.proof_artifact_hash = incoming.proof_artifact_hash;
                    existing.provenance_badge = incoming.provenance_badge;
                    existing.attestation = incoming.attestation;
                    changed = true;
                } else if incoming_rank == existing_rank {
                    if existing.proof_artifact_hash.is_none() && incoming.proof_artifact_hash.is_some() {
                        existing.proof_artifact_hash = incoming.proof_artifact_hash;
                        changed = true;
                    }
                    if existing.attestation.is_none() && incoming.attestation.is_some() {
                        existing.attestation = incoming.attestation;
                        changed = true;
                    }
                }
                Ok(changed)
            }
        }
    }
}

/// Content-addressed short-circuit query for a single Valence gate check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValenceGateQuery {
    pub canonical_fn_blake3: String,
    pub contract_hash: String,
    pub policy_hash: String,
    pub verifier_kind: String,
}

impl ValenceGateQuery {
    /// Computes the canonical Valence key hash after validating all fields fail-closed.
    pub fn compute_key_hash(&self) -> Result<String, String> {
        compute_valence_key_hash(
            &self.canonical_fn_blake3,
            &self.contract_hash,
            &self.policy_hash,
            &self.verifier_kind,
        )
    }
}

/// Decision branch for [`ValenceShortCircuitOutcome`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ValenceShortCircuitDecision {
    Hit {
        key_hash: String,
        verdict: String,
        provenance_badge: String,
        observed_repos: BTreeSet<String>,
    },
    Miss {
        key_hash: String,
        reason: String,
        refuted: bool,
    },
}

/// Deterministic Valence proof-cache short-circuit result (`lattice.valence-gate.v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValenceShortCircuitOutcome {
    pub schema: String,
    pub key_hash: String,
    pub hit: bool,
    pub refuted: bool,
    pub decision: ValenceShortCircuitDecision,
}

impl ValenceShortCircuitOutcome {
    /// Returns `true` iff the receipt matched and carried a verified verdict.
    #[must_use]
    pub const fn is_hit(&self) -> bool {
        self.hit
    }

    /// Returns `true` iff a matching receipt existed with a `refuted` verdict.
    #[must_use]
    pub const fn is_refuted(&self) -> bool {
        self.refuted
    }

    fn hit_from_receipt(receipt: &ValenceVerificationReceipt) -> Self {
        Self {
            schema: VALENCE_GATE_SCHEMA.to_owned(),
            key_hash: receipt.key_hash.clone(),
            hit: true,
            refuted: false,
            decision: ValenceShortCircuitDecision::Hit {
                key_hash: receipt.key_hash.clone(),
                verdict: receipt.verdict.as_str().to_owned(),
                provenance_badge: receipt.provenance_badge.clone(),
                observed_repos: receipt.observed_repos.clone(),
            },
        }
    }

    fn miss(key_hash: String, reason: impl Into<String>, refuted: bool) -> Self {
        let reason = reason.into();
        Self {
            schema: VALENCE_GATE_SCHEMA.to_owned(),
            key_hash: key_hash.clone(),
            hit: false,
            refuted,
            decision: ValenceShortCircuitDecision::Miss {
                key_hash,
                reason,
                refuted,
            },
        }
    }
}

/// Checks whether a proof-cache store satisfies `query` for safe short-circuiting.
///
/// Supports BOTH single-file `valence.verification-cache.v1` JSON stores AND Valence's
/// O(1) sharded store directory (`<dir>/<key[0..2]>/<key_hash>.json` and
/// `<dir>/by-fn/<fn[0..2]>/<fn_hash>.json`).
///
/// Fail-closed rules:
/// - Rejects malformed query digests or tampered/corrupt cache entries with `Err`.
/// - Returns `Hit` ONLY when a valid matching receipt has `verdict == verified`.
/// - Returns `Miss { refuted: true, .. }` when the matching receipt has `verdict == refuted`.
/// - Returns `Miss { refuted: false, .. }` when missing or `verdict == unknown`.
pub fn check_valence_short_circuit(
    store_path: &Path,
    query: &ValenceGateQuery,
) -> Result<ValenceShortCircuitOutcome, String> {
    let key_hash = query.compute_key_hash()?;

    let receipt = match std::fs::metadata(store_path) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ValenceShortCircuitOutcome::miss(
                key_hash,
                format!("valence proof cache `{}` does not exist", store_path.display()),
                false,
            ));
        }
        Err(error) => {
            return Err(format!(
                "failed inspecting valence proof cache `{}`: {error}",
                store_path.display()
            ));
        }
        Ok(meta) if meta.is_dir() => lookup_exact_in_sharded_dir(store_path, &key_hash, &query.canonical_fn_blake3)?,
        Ok(meta) if meta.is_file() => lookup_exact_in_single_file(store_path, &key_hash)?,
        Ok(_) => {
            return Err(format!(
                "valence proof cache `{}` is neither a regular file nor a directory",
                store_path.display()
            ));
        }
    };

    let Some(receipt) = receipt else {
        return Ok(ValenceShortCircuitOutcome::miss(
            key_hash,
            "no matching receipt in valence proof cache",
            false,
        ));
    };

    match receipt.verdict {
        ValenceVerdict::Verified => Ok(ValenceShortCircuitOutcome::hit_from_receipt(&receipt)),
        ValenceVerdict::Refuted => Ok(ValenceShortCircuitOutcome::miss(
            key_hash,
            format!(
                "matching receipt is refuted ({})",
                receipt.provenance_badge
            ),
            true,
        )),
        ValenceVerdict::Unknown => Ok(ValenceShortCircuitOutcome::miss(
            key_hash,
            format!(
                "matching receipt verdict is unknown ({})",
                receipt.provenance_badge
            ),
            false,
        )),
    }
}

/// Looks up all validated receipts for `canonical_fn_blake3` across either a single-file
/// JSON cache or an O(1) sharded store directory (`<dir>/by-fn/<fn[0..2]>/<fn_hash>.json`).
pub fn lookup_valence_receipts_by_fn(
    store_path: &Path,
    canonical_fn_blake3: &str,
) -> Result<Vec<ValenceVerificationReceipt>, String> {
    validate_blake3_hex("canonical_fn_blake3", canonical_fn_blake3)?;

    let meta = match std::fs::metadata(store_path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "failed inspecting valence proof cache `{}`: {error}",
                store_path.display()
            ));
        }
        Ok(meta) => meta,
    };

    if meta.is_file() {
        let store = read_single_file_store(store_path)?;
        let receipts = store
            .entries
            .into_values()
            .filter(|receipt| receipt.canonical_fn_blake3 == canonical_fn_blake3)
            .collect();
        return Ok(receipts);
    }

    if !meta.is_dir() {
        return Err(format!(
            "valence proof cache `{}` is neither a regular file nor a directory",
            store_path.display()
        ));
    }

    let index_path = fn_index_shard_path(store_path, canonical_fn_blake3)?;
    let Some(index_text) = read_optional_file(&index_path)? else {
        return Ok(Vec::new());
    };
    let key_hashes: BTreeSet<String> = serde_json::from_str(&index_text).map_err(|error| {
        format!(
            "invalid sharded by-fn index `{}`: {error}",
            index_path.display()
        )
    })?;

    let mut receipts = Vec::with_capacity(key_hashes.len());
    for key_hash in key_hashes {
        validate_blake3_hex("by_fn.key_hash", &key_hash)?;
        let shard_path = receipt_shard_path(store_path, &key_hash)?;
        let Some(receipt_text) = read_optional_file(&shard_path)? else {
            return Err(format!(
                "dangling by-fn index entry `{key_hash}`: missing shard `{}`",
                shard_path.display()
            ));
        };
        let receipt = parse_validated_sharded_receipt(&receipt_text, &key_hash, &shard_path)?;
        if receipt.canonical_fn_blake3 != canonical_fn_blake3 {
            return Err(format!(
                "by-fn index `{}` references receipt `{key_hash}` with mismatched canonical_fn_blake3 `{}`",
                index_path.display(),
                receipt.canonical_fn_blake3
            ));
        }
        receipts.push(receipt);
    }
    Ok(receipts)
}

/// Target node kind linked from a workflow revision inside `valence.lineage-graph.v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageTargetKind {
    FormalProof,
    Artifact,
}

impl LineageTargetKind {
    #[must_use]
    pub const fn as_valence_kind(self) -> &'static str {
        match self {
            Self::FormalProof => "formal_proof",
            Self::Artifact => "artifact",
        }
    }

    #[must_use]
    pub const fn edge_relation(self) -> &'static str {
        match self {
            Self::FormalProof => "verified_by",
            Self::Artifact => "produces",
        }
    }
}

/// BLAKE3 keyed-MAC signing key with redacted `Debug` formatting.
#[derive(Clone, PartialEq, Eq)]
pub struct MacSigningKey {
    pub key_id: String,
    pub key_bytes: [u8; 32],
}

impl fmt::Debug for MacSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MacSigningKey")
            .field("key_id", &self.key_id)
            .field("key_bytes", &"[redacted]")
            .finish()
    }
}

/// Inputs required to emit a canonical Valence receipt + lineage bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateReceiptInput {
    pub workflow_id: String,
    pub workflow_revision: String,
    pub canonical_fn_blake3: String,
    pub contract_hash: String,
    pub policy_hash: String,
    pub verifier_kind: String,
    pub verifier_version: String,
    pub verdict: ValenceVerdict,
    pub proof_artifact_hash: Option<String>,
    pub provenance_badge: Option<String>,
    pub observed_repos: BTreeSet<String>,
    pub target_node_kind: LineageTargetKind,
    pub target_node_id: Option<String>,
    pub source_path: Option<String>,
    pub mac_signing_key: Option<MacSigningKey>,
}

/// Node in `valence.lineage-graph.v1` wire-compatible with `valence-core::lineage_graph::LineageNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValenceLineageNode {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_fn_blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// Edge in `valence.lineage-graph.v1` wire-compatible with `valence-core::lineage_graph::LineageEdge`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValenceLineageEdge {
    pub from_id: String,
    pub to_id: String,
    pub relation: String,
}

/// Cross-language trust lineage DAG (`valence.lineage-graph.v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValenceLineageGraph {
    pub schema: String,
    pub nodes: BTreeMap<String, ValenceLineageNode>,
    pub edges: Vec<ValenceLineageEdge>,
}

/// Combined gate receipt + lineage bundle emitted after executing a verified gate node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValenceGateReceiptBundle {
    pub schema: String,
    pub workflow_id: String,
    pub workflow_revision: String,
    pub attestation_payload_blake3: String,
    pub receipt: ValenceVerificationReceipt,
    pub lineage: ValenceLineageGraph,
}

/// Pure builder emitting a canonical `valence.verification-receipt.v1`, a
/// `valence.lineage-graph.v1` edge linking `workflow_revision` → `FormalProof`/`Artifact`,
/// and optional BLAKE3 keyed-MAC attestation.
pub fn emit_gate_receipt_bundle(input: &GateReceiptInput) -> Result<ValenceGateReceiptBundle, String> {
    if input.workflow_id.trim().is_empty() {
        return Err("field `workflow_id` must not be empty".to_owned());
    }
    let normalized_revision = normalize_workflow_revision_hex(&input.workflow_revision)?;
    let canonical_kind = normalize_verifier_kind(&input.verifier_kind)?;
    let key_hash = compute_valence_key_hash(
        &input.canonical_fn_blake3,
        &input.contract_hash,
        &input.policy_hash,
        canonical_kind,
    )?;

    let provenance_badge = match &input.provenance_badge {
        Some(badge) if !badge.trim().is_empty() => badge.clone(),
        Some(_) => return Err("field `provenance_badge` must not be blank".to_owned()),
        None => default_provenance_badge(canonical_kind, input.verdict).to_owned(),
    };

    let mut receipt = ValenceVerificationReceipt {
        schema: VERIFICATION_RECEIPT_SCHEMA.to_owned(),
        key_hash: key_hash.clone(),
        canonical_fn_blake3: input.canonical_fn_blake3.clone(),
        contract_hash: input.contract_hash.clone(),
        policy_hash: input.policy_hash.clone(),
        verifier_kind: canonical_kind.to_owned(),
        verifier_version: input.verifier_version.clone(),
        verdict: input.verdict,
        proof_artifact_hash: input.proof_artifact_hash.clone(),
        provenance_badge,
        observed_repos: input.observed_repos.clone(),
        attestation: None,
    };
    receipt.validate()?;

    let attestation_payload_blake3 = receipt.attestation_payload_blake3();
    if let Some(signing_key) = &input.mac_signing_key {
        receipt.sign_blake3_mac(signing_key.key_id.clone(), &signing_key.key_bytes)?;
    }

    let primary_repo = input.observed_repos.iter().next().cloned();
    let workflow_node_id = format!("workflow:{}@{}", input.workflow_id.trim(), normalized_revision);
    let target_node_id = match &input.target_node_id {
        Some(id) if !id.trim().is_empty() => id.trim().to_owned(),
        Some(_) => return Err("field `target_node_id` must not be blank".to_owned()),
        None => format!("{}:{key_hash}", input.target_node_kind.as_valence_kind()),
    };
    if workflow_node_id == target_node_id {
        return Err(format!(
            "lineage target_node_id `{target_node_id}` must differ from workflow node id"
        ));
    }

    let mut nodes = BTreeMap::new();
    nodes.insert(
        workflow_node_id.clone(),
        ValenceLineageNode {
            id: workflow_node_id.clone(),
            kind: "artifact".to_owned(),
            label: Some(format!("workflow {}", input.workflow_id.trim())),
            canonical_fn_blake3: None,
            contract_hash: Some(input.contract_hash.clone()),
            source_path: input.source_path.clone(),
            repo: primary_repo.clone(),
        },
    );
    nodes.insert(
        target_node_id.clone(),
        ValenceLineageNode {
            id: target_node_id.clone(),
            kind: input.target_node_kind.as_valence_kind().to_owned(),
            label: Some(receipt.provenance_badge.clone()),
            canonical_fn_blake3: Some(input.canonical_fn_blake3.clone()),
            contract_hash: Some(input.contract_hash.clone()),
            source_path: input.source_path.clone(),
            repo: primary_repo,
        },
    );

    let lineage = ValenceLineageGraph {
        schema: LINEAGE_GRAPH_SCHEMA.to_owned(),
        nodes,
        edges: vec![ValenceLineageEdge {
            from_id: workflow_node_id,
            to_id: target_node_id,
            relation: input.target_node_kind.edge_relation().to_owned(),
        }],
    };

    Ok(ValenceGateReceiptBundle {
        schema: GATE_RECEIPT_BUNDLE_SCHEMA.to_owned(),
        workflow_id: input.workflow_id.trim().to_owned(),
        workflow_revision: normalized_revision,
        attestation_payload_blake3,
        receipt,
        lineage,
    })
}

/// Storage layout selector for [`write_receipt_to_store`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValenceStoreLayout {
    /// Detect automatically: existing directory -> `ShardedDir`; existing file or `.json` extension -> `SingleFile`; otherwise `ShardedDir`.
    Auto,
    /// Single-file `valence.verification-cache.v1` JSON store.
    SingleFile,
    /// O(1) sharded directory (`<dir>/<key[0..2]>/<key_hash>.json` + `<dir>/by-fn/<fn[0..2]>/<fn_hash>.json`).
    ShardedDir,
}

/// Atomically persists a validated [`ValenceVerificationReceipt`] to either a single-file JSON
/// cache (merging with existing entries) or an O(1) sharded store directory (updating both the
/// primary receipt shard and the `by-fn` semantic index).
///
/// Returns `Ok(true)` if the store was created or modified, `Ok(false)` if idempotent.
pub fn write_receipt_to_store(
    store_path: &Path,
    receipt: &ValenceVerificationReceipt,
    layout: ValenceStoreLayout,
) -> Result<bool, String> {
    receipt.validate()?;
    let resolved = resolve_store_layout(store_path, layout);
    match resolved {
        ResolvedStoreLayout::SingleFile => write_receipt_single_file(store_path, receipt),
        ResolvedStoreLayout::ShardedDir => write_receipt_sharded_dir(store_path, receipt),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedStoreLayout {
    SingleFile,
    ShardedDir,
}

fn resolve_store_layout(store_path: &Path, layout: ValenceStoreLayout) -> ResolvedStoreLayout {
    match layout {
        ValenceStoreLayout::SingleFile => ResolvedStoreLayout::SingleFile,
        ValenceStoreLayout::ShardedDir => ResolvedStoreLayout::ShardedDir,
        ValenceStoreLayout::Auto => {
            if store_path.is_dir() {
                ResolvedStoreLayout::ShardedDir
            } else if store_path.is_file()
                || store_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            {
                ResolvedStoreLayout::SingleFile
            } else {
                ResolvedStoreLayout::ShardedDir
            }
        }
    }
}

fn normalize_workflow_revision_hex(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("blake3:")
        .or_else(|| trimmed.strip_prefix("b3:"))
        .unwrap_or(trimmed);
    validate_blake3_hex("workflow_revision", stripped)?;
    Ok(stripped.to_owned())
}

fn hex_shard_prefix<'a>(field: &str, hex: &'a str) -> Result<&'a str, String> {
    validate_blake3_hex(field, hex)?;
    hex.get(..2)
        .ok_or_else(|| format!("digest `{hex}` is shorter than 2 characters"))
}

fn receipt_shard_path(dir: &Path, key_hash: &str) -> Result<PathBuf, String> {
    let prefix = hex_shard_prefix("key_hash", key_hash)?;
    Ok(dir.join(prefix).join(format!("{key_hash}.json")))
}

fn fn_index_shard_path(dir: &Path, fn_hash: &str) -> Result<PathBuf, String> {
    let prefix = hex_shard_prefix("canonical_fn_blake3", fn_hash)?;
    Ok(dir.join(BY_FN_DIR).join(prefix).join(format!("{fn_hash}.json")))
}

fn read_optional_file(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("failed reading `{}`: {error}", path.display())),
    }
}

fn read_single_file_store(path: &Path) -> Result<ValenceVerificationCache, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("failed reading valence cache `{}`: {error}", path.display()))?;
    let store: ValenceVerificationCache = serde_json::from_str(&text)
        .map_err(|error| format!("invalid valence cache JSON `{}`: {error}", path.display()))?;
    store.validate()?;
    Ok(store)
}

fn lookup_exact_in_single_file(
    path: &Path,
    key_hash: &str,
) -> Result<Option<ValenceVerificationReceipt>, String> {
    let store = read_single_file_store(path)?;
    Ok(store.entries.get(key_hash).cloned())
}

fn parse_validated_sharded_receipt(
    json: &str,
    expected_key_hash: &str,
    path: &Path,
) -> Result<ValenceVerificationReceipt, String> {
    let receipt: ValenceVerificationReceipt = serde_json::from_str(json)
        .map_err(|error| format!("invalid sharded receipt JSON `{}`: {error}", path.display()))?;
    receipt.validate()?;
    if receipt.key_hash != expected_key_hash {
        return Err(format!(
            "sharded receipt `{}` key_hash `{}` does not match expected `{expected_key_hash}`",
            path.display(),
            receipt.key_hash
        ));
    }
    Ok(receipt)
}

fn lookup_exact_in_sharded_dir(
    dir: &Path,
    key_hash: &str,
    canonical_fn_blake3: &str,
) -> Result<Option<ValenceVerificationReceipt>, String> {
    let shard_path = receipt_shard_path(dir, key_hash)?;
    if let Some(json) = read_optional_file(&shard_path)? {
        let receipt = parse_validated_sharded_receipt(&json, key_hash, &shard_path)?;
        return Ok(Some(receipt));
    }

    // Cross-check the `by-fn` index so a dangling index entry fails closed instead of
    // silently treating a corrupted sharded store as a benign cache miss.
    let index_path = fn_index_shard_path(dir, canonical_fn_blake3)?;
    if let Some(index_text) = read_optional_file(&index_path)? {
        let keys: BTreeSet<String> = serde_json::from_str(&index_text).map_err(|error| {
            format!(
                "invalid sharded by-fn index `{}`: {error}",
                index_path.display()
            )
        })?;
        if keys.contains(key_hash) {
            return Err(format!(
                "sharded store inconsistency: by-fn index `{}` references `{key_hash}` but shard `{}` is missing",
                index_path.display(),
                shard_path.display()
            ));
        }
    }

    Ok(None)
}

fn write_receipt_single_file(
    store_path: &Path,
    receipt: &ValenceVerificationReceipt,
) -> Result<bool, String> {
    let mut store = match read_optional_file(store_path)? {
        Some(text) => {
            let parsed: ValenceVerificationCache = serde_json::from_str(&text).map_err(|error| {
                format!(
                    "invalid existing valence cache JSON `{}`: {error}",
                    store_path.display()
                )
            })?;
            parsed.validate()?;
            parsed
        }
        None => ValenceVerificationCache::new(),
    };

    let changed = store.insert_or_merge(receipt.clone())?;
    if changed || !store_path.exists() {
        let mut bytes = serde_json::to_vec_pretty(&store)
            .map_err(|error| format!("failed serializing valence cache: {error}"))?;
        bytes.push(b'\n');
        write_bytes_atomic(store_path, &bytes)?;
    }
    Ok(changed)
}

fn write_receipt_sharded_dir(
    dir: &Path,
    receipt: &ValenceVerificationReceipt,
) -> Result<bool, String> {
    let key_hash = &receipt.key_hash;
    let fn_hash = &receipt.canonical_fn_blake3;
    let shard_path = receipt_shard_path(dir, key_hash)?;

    let mut mini_store = ValenceVerificationCache::new();
    if let Some(existing_text) = read_optional_file(&shard_path)? {
        let existing = parse_validated_sharded_receipt(&existing_text, key_hash, &shard_path)?;
        let _ = mini_store.insert_or_merge(existing)?;
    }

    let changed = mini_store.insert_or_merge(receipt.clone())?;
    let merged = mini_store
        .entries
        .get(key_hash)
        .ok_or_else(|| format!("merged receipt `{key_hash}` unexpectedly absent"))?;

    if changed || !shard_path.exists() {
        let mut receipt_bytes = serde_json::to_vec_pretty(merged)
            .map_err(|error| format!("failed serializing sharded receipt: {error}"))?;
        receipt_bytes.push(b'\n');
        write_bytes_atomic(&shard_path, &receipt_bytes)?;
    }

    let index_path = fn_index_shard_path(dir, fn_hash)?;
    let mut keys: BTreeSet<String> = match read_optional_file(&index_path)? {
        Some(index_text) => serde_json::from_str(&index_text).map_err(|error| {
            format!(
                "invalid sharded by-fn index `{}`: {error}",
                index_path.display()
            )
        })?,
        None => BTreeSet::new(),
    };
    if keys.insert(key_hash.clone()) || !index_path.exists() {
        let mut index_bytes = serde_json::to_vec_pretty(&keys)
            .map_err(|error| format!("failed serializing sharded by-fn index: {error}"))?;
        index_bytes.push(b'\n');
        write_bytes_atomic(&index_path, &index_bytes)?;
    }

    Ok(changed)
}
