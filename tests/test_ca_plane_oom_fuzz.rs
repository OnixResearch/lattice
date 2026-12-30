//! 100x Shift-Left defenses for the `ca://` Bao data plane (`ca-bao.16k.v1`),
//! `CaStepCache`, and `OperationPack` executor:
//!
//! 1. Memory-budgeted deterministic adversarial fuzz burst (`>= 1,000` mutations, 0 panics, RSS
//!    growth `< 32 MiB` sampled via Linux `/proc/self/statm`, zero `unsafe`).
//! 2. Fault-injecting crash-point & concurrency suite (leftover `.tmp.*`, partial `step_cache/`
//!    writes & concurrent mid-import rollback, `0o2755` setgid parent races, symlink/permissive
//!    `.step_cache.lock`, post-open `chmod 0755` / symlink swaps on `chunks/`, `manifests/`,
//!    `step_cache/`).
//! 3. Static source invariant guardrails over `src/operation_pack/ca_plane.rs` and
//!    `src/engine/executor/operation.rs` so Pass-1/2/3 bug classes can never recur.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Barrier;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use base64::Engine as _;
use lattice::operation_pack::ca_plane::BAO_CHUNK_BYTES;
use lattice::operation_pack::ca_plane::BAO_CHUNK_BYTES_U32;
use lattice::operation_pack::ca_plane::BaoBlobRef;
use lattice::operation_pack::ca_plane::BaoInclusionProof;
use lattice::operation_pack::ca_plane::BaoProofSibling;
use lattice::operation_pack::ca_plane::CA_MANIFEST_SCHEMA;
use lattice::operation_pack::ca_plane::CaBlobManifest;
use lattice::operation_pack::ca_plane::CaPlaneError;
use lattice::operation_pack::ca_plane::CaStepCache;
use lattice::operation_pack::ca_plane::CaStepCacheEntry;
use lattice::operation_pack::ca_plane::CaStepKeyInput;
use lattice::operation_pack::ca_plane::EMPTY_BAO_ROOT_BLAKE3;
use lattice::operation_pack::ca_plane::EMPTY_CONTENT_BLAKE3;
use lattice::operation_pack::ca_plane::LatticeCaBaoStore;
use lattice::operation_pack::ca_plane::MAX_CA_JSON_DEPTH;
use lattice::operation_pack::ca_plane::MAX_INCLUSION_PROOF_SIBLINGS;
use lattice::operation_pack::ca_plane::MAX_MANIFEST_CHUNKS;
use lattice::operation_pack::ca_plane::MAX_STEP_ENTRY_BYTES;
use lattice::operation_pack::ca_plane::VerifiedCacheBundle;
use lattice::operation_pack::ca_plane::build_inclusion_proof_from_bytes;
use lattice::operation_pack::ca_plane::extract_ca_refs;
use lattice::operation_pack::ca_plane::sign_cache_bundle;
use lattice::operation_pack::ca_plane::validate_manifest_structure;
use lattice::operation_pack::ca_plane::verify_cache_bundle_signature;
use lattice::operation_pack::ca_plane::verify_inclusion_proof;
use lattice::operation_pack::ca_plane::verify_json_ca_refs;
use lattice::pre_commit_mesh::HostSigningKey;
use zeroize::Zeroizing;

const MAX_RSS_GROWTH_BYTES: u64 = 32 * 1024 * 1024;
const BUNDLE_SURFACE_MUTATIONS: usize = 160;
const CORE_SURFACE_MUTATIONS: usize = 320;
const STEP_CACHE_LOCK_FILENAME: &str = ".step_cache.lock";

static RSS_SERIALIZATION_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Linux /proc/self/statm RSS sampler (ZERO unsafe)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn linux_page_size_bytes() -> u64 {
    const AT_PAGESZ: usize = 6;
    const WORD_BYTES: usize = std::mem::size_of::<usize>();
    if let Ok(auxv) = fs::read("/proc/self/auxv") {
        let entry_bytes = WORD_BYTES.saturating_mul(2);
        for chunk in auxv.chunks_exact(entry_bytes) {
            let key_bytes: [u8; WORD_BYTES] = chunk[..WORD_BYTES].try_into().unwrap_or([0; WORD_BYTES]);
            let val_bytes: [u8; WORD_BYTES] = chunk[WORD_BYTES..].try_into().unwrap_or([0; WORD_BYTES]);
            let key = usize::from_ne_bytes(key_bytes);
            let val = usize::from_ne_bytes(val_bytes);
            if key == AT_PAGESZ && val >= 4096 && val.is_power_of_two() {
                return u64::try_from(val).unwrap_or(4096);
            }
            if key == 0 {
                break;
            }
        }
    }
    4096
}

/// Sample current process RSS in bytes via `/proc/self/statm` on Linux (zero `unsafe`).
fn sample_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = fs::read_to_string("/proc/self/statm").ok()?;
        let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        resident_pages.checked_mul(linux_page_size_bytes())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[derive(Clone, Copy, Debug)]
struct RssDelta {
    before_bytes: u64,
    after_bytes: u64,
    delta_bytes: u64,
}

fn measure_rss_delta<T>(f: impl FnOnce() -> T) -> (T, Option<RssDelta>) {
    let before = sample_rss_bytes();
    let result = f();
    let after = sample_rss_bytes();
    let delta = match (before, after) {
        (Some(before_bytes), Some(after_bytes)) => Some(RssDelta {
            before_bytes,
            after_bytes,
            delta_bytes: after_bytes.saturating_sub(before_bytes),
        }),
        _ => None,
    };
    (result, delta)
}

// ---------------------------------------------------------------------------
// Fast deterministic seeded PRNG for reproducible fuzzing
// ---------------------------------------------------------------------------

struct FuzzRng {
    state: u64,
}

impl FuzzRng {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_usize(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive == 0 {
            return 0;
        }
        usize::try_from(self.next_u64() % u64::try_from(upper_exclusive).unwrap_or(1)).unwrap_or(0)
    }

    fn random_hex_64(&mut self) -> String {
        let mut bytes = [0u8; 32];
        for chunk in bytes.as_chunks_mut::<8>().0 {
            *chunk = self.next_u64().to_le_bytes();
        }
        hex::encode(bytes)
    }

    fn malformed_hex(&mut self) -> String {
        match self.next_usize(8) {
            0 => String::new(),
            1 => "A".repeat(64),
            2 => "0".repeat(63),
            3 => "0".repeat(65),
            4 => format!("{}g", "f".repeat(63)),
            5 => format!("\0{}", "a".repeat(63)),
            6 => format!(" {}", "b".repeat(63)),
            _ => "not-a-blake3-digest!".to_string(),
        }
    }

    fn mutate_json_bytes(&mut self, baseline: &[u8]) -> Vec<u8> {
        let mut out = baseline.to_vec();
        if out.is_empty() {
            return b"{".to_vec();
        }
        match self.next_usize(6) {
            0 => {
                let cut = self.next_usize(out.len());
                out.truncate(cut);
            }
            1 => {
                let pos = self.next_usize(out.len());
                out[pos] ^= (self.next_u64() as u8) | 1;
            }
            2 => {
                if let Some(pos) = out.iter().rposition(|b| *b == b'}') {
                    out.splice(pos..pos, br#","__unknown_fuzz_field":123"#.iter().copied());
                }
            }
            3 => {
                let pos = self.next_usize(out.len());
                out.insert(pos, 0xFF);
            }
            4 => {
                out.extend_from_slice(b"trailing-garbage");
            }
            _ => {
                for _ in 0..4 {
                    let pos = self.next_usize(out.len());
                    out[pos] = b'0'.wrapping_add((self.next_u64() % 10) as u8);
                }
            }
        }
        out
    }
}

fn test_signing_key(seed_byte: u8) -> HostSigningKey {
    HostSigningKey::from_seed(&Zeroizing::new([seed_byte; 32])).expect("test Ed25519 signing key")
}

fn flip_first_hex_char(hex_str: &str) -> String {
    let mut chars = hex_str.chars();
    let Some(first) = chars.next() else {
        return "0".to_string();
    };
    let replacement = if first == '0' { '1' } else { '0' };
    format!("{replacement}{}", chars.as_str())
}

// ---------------------------------------------------------------------------
// Surface 1: verify_cache_bundle_signature & import_verified_cache_bundle fuzz
// ---------------------------------------------------------------------------

struct BundleFuzzFixtures {
    baseline_bundle: VerifiedCacheBundle,
    baseline_bundle_json: Vec<u8>,
    signing_key: HostSigningKey,
    untrusted_key: HostSigningKey,
    trusted_pubkeys: Vec<String>,
    huge_manifest_hashes: Vec<String>,
    huge_artifact_roots: Vec<String>,
    oversized_chunk_b64: String,
    corrupted_json_blob_manifest: CaBlobManifest,
    corrupted_json_chunk_key: String,
    corrupted_json_chunk_b64: String,
    orphan_chunk_key: String,
    orphan_chunk_b64: String,
}

impl BundleFuzzFixtures {
    fn build(source_store: &LatticeCaBaoStore) -> Self {
        let source_cache = CaStepCache::new(source_store.clone());
        let signing_key = test_signing_key(41);
        let untrusted_key = test_signing_key(99);
        let trusted_pubkeys = vec![signing_key.public_key_hex()];

        let artifact: Vec<u8> = (0..512).map(|i| ((i * 29 + 7) & 0xff) as u8).collect();
        let artifact_ref = source_store.put_bytes(&artifact).expect("put artifact");
        let input_ref = source_store.put_bytes(b"fuzz-input-payload").expect("put input");
        let key_input = CaStepKeyInput {
            pack_identity: "b3:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
            catalog_identity: "b3:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
            type_id: "acme.fuzz".to_string(),
            type_revision: "b3:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
            method: "run".to_string(),
            arguments_identity: "b3:4444444444444444444444444444444444444444444444444444444444444444".to_string(),
            input_bao_roots: vec![input_ref.bao_root_blake3],
        };
        let output_json = serde_json::json!({
            "status": "ok",
            "artifact": artifact_ref,
        });
        let entry = source_cache
            .record_step_output(&key_input, &output_json, vec![artifact_ref.bao_root_blake3], 1_767_000_000)
            .expect("record baseline step");
        let baseline_bundle = source_cache
            .export_cache_bundle(std::slice::from_ref(&entry.step_key), &BTreeSet::new(), &signing_key)
            .expect("export baseline bundle");
        let baseline_bundle_json = serde_json::to_vec(&baseline_bundle).expect("serialize baseline bundle");

        // Pre-build a valid Bao blob whose bytes are NOT valid JSON (to fuzz output_json_bao_root).
        let bad_json_bytes = b"{not valid json!!!";
        let bad_json_ref = source_store.put_bytes(bad_json_bytes).expect("put bad json blob");
        let corrupted_json_blob_manifest =
            source_store.read_manifest(&bad_json_ref.bao_root_blake3).expect("read bad json manifest");
        let corrupted_json_chunk_key = blake3::hash(bad_json_bytes).to_hex().to_string();
        let corrupted_json_chunk_b64 = base64::engine::general_purpose::STANDARD.encode(bad_json_bytes);

        let orphan_bytes = b"orphan-chunk-unreferenced";
        let orphan_chunk_key = blake3::hash(orphan_bytes).to_hex().to_string();
        let orphan_chunk_b64 = base64::engine::general_purpose::STANDARD.encode(orphan_bytes);

        // Pre-allocated oversized vectors reused across iterations so the fuzz harness itself
        // does not churn gigabytes of heap memory during the burst.
        let max_chunk_b64_len = BAO_CHUNK_BYTES.div_ceil(3) * 4;
        let oversized_chunk_b64 = "A".repeat(max_chunk_b64_len + 16);
        let huge_manifest_hashes = vec!["0".repeat(64); MAX_MANIFEST_CHUNKS + 1];
        let huge_artifact_roots = vec!["0".repeat(64); MAX_STEP_ENTRY_BYTES / 64 + 1];

        Self {
            baseline_bundle,
            baseline_bundle_json,
            signing_key,
            untrusted_key,
            trusted_pubkeys,
            huge_manifest_hashes,
            huge_artifact_roots,
            oversized_chunk_b64,
            corrupted_json_blob_manifest,
            corrupted_json_chunk_key,
            corrupted_json_chunk_b64,
            orphan_chunk_key,
            orphan_chunk_b64,
        }
    }
}

fn fuzz_bundle_surface(
    rng: &mut FuzzRng,
    fixtures: &mut BundleFuzzFixtures,
    target_cache: &CaStepCache,
    iterations: usize,
) -> usize {
    let mut panics = 0usize;
    for iter in 0..iterations {
        let variant = iter % 16;
        let outcome = catch_unwind(AssertUnwindSafe(|| match variant {
            // 0: Replayed valid trusted Ed25519 signature + oversized chunk base64 string.
            0 => {
                let mut b = fixtures.baseline_bundle.clone();
                let mut payload = String::new();
                std::mem::swap(&mut payload, &mut fixtures.oversized_chunk_b64);
                let key = rng.random_hex_64();
                b.chunks.insert(key.clone(), payload);
                let res = if (iter / 16).is_multiple_of(2) {
                    verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys)
                } else {
                    target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys).map(|_| ())
                };
                assert!(matches!(res, Err(CaPlaneError::LimitExceeded(_))), "unexpected: {res:?}");
                if let Some(restored) = b.chunks.remove(&key) {
                    fixtures.oversized_chunk_b64 = restored;
                }
            }
            // 1: Replayed valid trusted Ed25519 signature + huge manifest.chunk_hashes (> MAX_MANIFEST_CHUNKS).
            1 => {
                let mut b = fixtures.baseline_bundle.clone();
                let first_root = b.manifests.keys().next().expect("manifest key").clone();
                let manifest = b.manifests.get_mut(&first_root).expect("manifest");
                let mut huge = Vec::new();
                std::mem::swap(&mut huge, &mut fixtures.huge_manifest_hashes);
                let saved = std::mem::replace(&mut manifest.chunk_hashes, huge);
                let res = if (iter / 16).is_multiple_of(2) {
                    verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys)
                } else {
                    target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys).map(|_| ())
                };
                assert!(matches!(res, Err(CaPlaneError::LimitExceeded(_))), "unexpected: {res:?}");
                let restored =
                    std::mem::replace(&mut b.manifests.get_mut(&first_root).expect("manifest").chunk_hashes, saved);
                fixtures.huge_manifest_hashes = restored;
            }
            // 2: Replayed valid trusted Ed25519 signature + huge entry.output_artifact_roots.
            2 => {
                let mut b = fixtures.baseline_bundle.clone();
                let mut huge = Vec::new();
                std::mem::swap(&mut huge, &mut fixtures.huge_artifact_roots);
                let saved = std::mem::replace(&mut b.entries[0].output_artifact_roots, huge);
                let res = if (iter / 16).is_multiple_of(2) {
                    verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys)
                } else {
                    target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys).map(|_| ())
                };
                assert!(matches!(res, Err(CaPlaneError::LimitExceeded(_))), "unexpected: {res:?}");
                let restored = std::mem::replace(&mut b.entries[0].output_artifact_roots, saved);
                fixtures.huge_artifact_roots = restored;
            }
            // 3: Replayed valid trusted Ed25519 signature + oversized manifest.schema (> 64 bytes).
            3 => {
                let mut b = fixtures.baseline_bundle.clone();
                let first_root = b.manifests.keys().next().expect("manifest key").clone();
                b.manifests.get_mut(&first_root).expect("manifest").schema = "x".repeat(65 + rng.next_usize(64));
                let res = verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::LimitExceeded(_))), "unexpected: {res:?}");
            }
            // 4: Replayed valid trusted Ed25519 signature + mutated chunk content (hash mismatch).
            4 => {
                let mut b = fixtures.baseline_bundle.clone();
                if let Some((_, val)) = b.chunks.iter_mut().next() {
                    *val = base64::engine::general_purpose::STANDARD.encode(rng.next_u64().to_le_bytes());
                }
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
            }
            // 5: Replayed valid trusted Ed25519 signature + non-canonical chunk or manifest key.
            5 => {
                let mut b = fixtures.baseline_bundle.clone();
                b.chunks.insert(rng.malformed_hex(), "AAAA".to_string());
                let res = verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::InvalidBundle(_))), "unexpected: {res:?}");
            }
            // 6: Re-signed bundle with orphan chunk (strict reachability closure).
            6 => {
                let mut b = fixtures.baseline_bundle.clone();
                b.chunks.insert(fixtures.orphan_chunk_key.clone(), fixtures.orphan_chunk_b64.clone());
                sign_cache_bundle(&mut b, &fixtures.signing_key).expect("sign orphan chunk bundle");
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::InvalidBundle(_))), "unexpected: {res:?}");
            }
            // 7: Re-signed bundle with orphan manifest (unreferenced by any entry).
            7 => {
                let mut b = fixtures.baseline_bundle.clone();
                let orphan_manifest = CaBlobManifest {
                    schema: CA_MANIFEST_SCHEMA.to_string(),
                    bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
                    content_blake3: EMPTY_CONTENT_BLAKE3.to_string(),
                    total_bytes: 0,
                    chunk_bytes: BAO_CHUNK_BYTES_U32,
                    chunk_hashes: Vec::new(),
                    chunk_content_hashes: Vec::new(),
                };
                b.manifests.insert(EMPTY_BAO_ROOT_BLAKE3.to_string(), orphan_manifest);
                sign_cache_bundle(&mut b, &fixtures.signing_key).expect("sign orphan manifest bundle");
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::InvalidBundle(_))), "unexpected: {res:?}");
            }
            // 8: Re-signed bundle with poisoned chunk (content hash != blake3(decoded)).
            8 => {
                let mut b = fixtures.baseline_bundle.clone();
                if let Some((_, val)) = b.chunks.iter_mut().next() {
                    let mut raw = base64::engine::general_purpose::STANDARD.decode(&*val).expect("decode");
                    if !raw.is_empty() {
                        let idx = rng.next_usize(raw.len());
                        raw[idx] ^= 0x01;
                    }
                    *val = base64::engine::general_purpose::STANDARD.encode(&raw);
                }
                sign_cache_bundle(&mut b, &fixtures.signing_key).expect("sign poisoned bundle");
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
            }
            // 9: Re-signed bundle with invalid base64 in chunk map.
            9 => {
                let mut b = fixtures.baseline_bundle.clone();
                if let Some((_, val)) = b.chunks.iter_mut().next() {
                    *val = "!!!not-valid-base64!!!".to_string();
                }
                sign_cache_bundle(&mut b, &fixtures.signing_key).expect("sign bad b64 bundle");
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::InvalidBundle(_))), "unexpected: {res:?}");
            }
            // 10: Re-signed bundle where entry.output_json_bao_root points to non-JSON bytes.
            10 => {
                let mut b = fixtures.baseline_bundle.clone();
                let bad_root = fixtures.corrupted_json_blob_manifest.bao_root_blake3.clone();
                b.entries[0].output_json_bao_root = bad_root.clone();
                b.entries[0].output_artifact_roots.clear();
                b.manifests = BTreeMap::from([(bad_root, fixtures.corrupted_json_blob_manifest.clone())]);
                b.chunks = BTreeMap::from([(
                    fixtures.corrupted_json_chunk_key.clone(),
                    fixtures.corrupted_json_chunk_b64.clone(),
                )]);
                sign_cache_bundle(&mut b, &fixtures.signing_key).expect("sign corrupted json output bundle");
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::InvalidBundle(_))), "unexpected: {res:?}");
            }
            // 11: Re-signed bundle with duplicate step_key entries.
            11 => {
                let mut b = fixtures.baseline_bundle.clone();
                let dup = b.entries[0].clone();
                b.entries.push(dup);
                sign_cache_bundle(&mut b, &fixtures.signing_key).expect("sign dup entry bundle");
                let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                assert!(matches!(res, Err(CaPlaneError::InvalidBundle(_))), "unexpected: {res:?}");
            }
            // 12: Signed by untrusted key or empty trust anchors.
            12 => {
                let mut b = fixtures.baseline_bundle.clone();
                if iter % 32 == 12 {
                    let res = target_cache.import_verified_cache_bundle(&b, &[]);
                    assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
                } else {
                    sign_cache_bundle(&mut b, &fixtures.untrusted_key).expect("sign untrusted");
                    let res = target_cache.import_verified_cache_bundle(&b, &fixtures.trusted_pubkeys);
                    assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
                }
            }
            // 13: Corrupted signature fields (wrong schema, alg, flipped sig hex, bad bundle_blake3).
            13 => {
                let mut b = fixtures.baseline_bundle.clone();
                match rng.next_usize(4) {
                    0 => b.schema = "evil.schema.v0".to_string(),
                    1 => b.signature.signature_alg = "none".to_string(),
                    2 => b.signature.ed25519_signature_hex = flip_first_hex_char(&b.signature.ed25519_signature_hex),
                    _ => b.signature.bundle_blake3 = rng.malformed_hex(),
                }
                let res = verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys);
                assert!(res.is_err(), "corrupted signature metadata must fail");
            }
            // 14: Replayed valid signature with non-canonical manifest digest inside chunk_hashes.
            14 => {
                let mut b = fixtures.baseline_bundle.clone();
                if let Some(manifest) = b.manifests.values_mut().next()
                    && !manifest.chunk_hashes.is_empty()
                {
                    manifest.chunk_hashes[0] = rng.malformed_hex();
                }
                let res = verify_cache_bundle_signature(&b, &fixtures.trusted_pubkeys);
                assert!(res.is_err(), "malformed chunk_hash must fail before hashing");
            }
            // 15: Corrupted raw JSON deserialized into VerifiedCacheBundle.
            _ => {
                let mutated = rng.mutate_json_bytes(&fixtures.baseline_bundle_json);
                if let Ok(parsed) = serde_json::from_slice::<VerifiedCacheBundle>(&mutated) {
                    let _ = verify_cache_bundle_signature(&parsed, &fixtures.trusted_pubkeys);
                    let _ = target_cache.import_verified_cache_bundle(&parsed, &fixtures.trusted_pubkeys);
                }
            }
        }));
        if outcome.is_err() {
            panics += 1;
        }
    }
    panics
}

// ---------------------------------------------------------------------------
// Surface 2: validate_manifest_structure & verify_inclusion_proof fuzz
// ---------------------------------------------------------------------------

fn fuzz_manifest_and_proof_surface(
    rng: &mut FuzzRng,
    baseline_manifest: &CaBlobManifest,
    baseline_proof: &BaoInclusionProof,
    baseline_chunk: &[u8],
    huge_manifest_hashes: &mut Vec<String>,
    iterations: usize,
) -> usize {
    let manifest_json = serde_json::to_vec(baseline_manifest).expect("manifest json");
    let proof_json = serde_json::to_vec(baseline_proof).expect("proof json");
    let mut panics = 0usize;

    for iter in 0..iterations {
        let variant = iter % 14;
        let outcome = catch_unwind(AssertUnwindSafe(|| match variant {
            // 0: Manifest with huge total_bytes (u64::MAX, near-max, huge multiples).
            0 => {
                let mut m = baseline_manifest.clone();
                m.total_bytes = match rng.next_usize(4) {
                    0 => u64::MAX,
                    1 => u64::MAX - 1,
                    2 => u64::MAX - u64::from(BAO_CHUNK_BYTES_U32),
                    _ => (1u64 << 52) + (rng.next_u64() & 0xffff),
                };
                let res = validate_manifest_structure(&m, &m.bao_root_blake3);
                assert!(res.is_err(), "huge total_bytes manifest must fail without OOM");
            }
            // 1: Manifest with chunk_hashes.len() > MAX_MANIFEST_CHUNKS.
            1 => {
                let mut m = baseline_manifest.clone();
                let mut huge = Vec::new();
                std::mem::swap(&mut huge, huge_manifest_hashes);
                let saved = std::mem::replace(&mut m.chunk_hashes, huge);
                let res = validate_manifest_structure(&m, &m.bao_root_blake3);
                assert!(matches!(res, Err(CaPlaneError::LimitExceeded(_))), "unexpected: {res:?}");
                *huge_manifest_hashes = std::mem::replace(&mut m.chunk_hashes, saved);
            }
            // 2: Empty-blob manifest with mismatched content_blake3 or bao_root_blake3.
            2 => {
                let m = CaBlobManifest {
                    schema: CA_MANIFEST_SCHEMA.to_string(),
                    bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
                    content_blake3: if iter % 28 == 2 {
                        flip_first_hex_char(EMPTY_CONTENT_BLAKE3)
                    } else {
                        rng.random_hex_64()
                    },
                    total_bytes: 0,
                    chunk_bytes: BAO_CHUNK_BYTES_U32,
                    chunk_hashes: Vec::new(),
                    chunk_content_hashes: Vec::new(),
                };
                let res = validate_manifest_structure(&m, EMPTY_BAO_ROOT_BLAKE3);
                assert!(matches!(res, Err(CaPlaneError::InvalidManifest(_))), "unexpected: {res:?}");
            }
            // 3: Manifest with malformed hex / wrong schema / wrong chunk_bytes / length mismatch.
            3 => {
                let mut m = baseline_manifest.clone();
                match rng.next_usize(6) {
                    0 => m.schema = "bad.schema".to_string(),
                    1 => m.chunk_bytes = if rng.next_usize(2) == 0 { 0 } else { u32::MAX },
                    2 => m.content_blake3 = rng.malformed_hex(),
                    3 => m.bao_root_blake3 = rng.malformed_hex(),
                    4 => {
                        m.chunk_content_hashes.pop();
                    }
                    _ => {
                        if let Some(first) = m.chunk_hashes.first_mut() {
                            *first = rng.malformed_hex();
                        }
                    }
                }
                let res = validate_manifest_structure(&m, &baseline_manifest.bao_root_blake3);
                assert!(res.is_err(), "corrupted manifest must fail");
            }
            // 4: Manifest with 1-bit leaf tamper (valid hex, fails Merkle fold).
            4 => {
                let mut m = baseline_manifest.clone();
                let idx = rng.next_usize(m.chunk_hashes.len());
                m.chunk_hashes[idx] = flip_first_hex_char(&m.chunk_hashes[idx]);
                let res = validate_manifest_structure(&m, &m.bao_root_blake3);
                assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
            }
            // 5: Inclusion proof with huge total_bytes (u64::MAX) and matching/mismatching chunk_count.
            5 => {
                let total_bytes = u64::MAX - (rng.next_u64() % 1024);
                let chunk_count = total_bytes.div_ceil(BAO_CHUNK_BYTES as u64);
                let chunk_index = match rng.next_usize(3) {
                    0 => 0,
                    1 => chunk_count.saturating_sub(1),
                    _ => u64::MAX,
                };
                let proof = BaoInclusionProof {
                    bao_root_blake3: rng.random_hex_64(),
                    total_bytes,
                    chunk_count,
                    chunk_index,
                    siblings: baseline_proof.siblings.clone(),
                };
                let res = verify_inclusion_proof(&proof, baseline_chunk);
                assert!(res.is_err(), "u64::MAX proof must fail cleanly without OOM");
            }
            // 6: Inclusion proof with siblings.len() > MAX_INCLUSION_PROOF_SIBLINGS (64).
            6 => {
                let mut proof = baseline_proof.clone();
                let extra = MAX_INCLUSION_PROOF_SIBLINGS + 1 + rng.next_usize(64);
                proof.siblings = (0..extra)
                    .map(|lvl| BaoProofSibling {
                        tree_level: u32::try_from(lvl).unwrap_or(u32::MAX),
                        pair_index: 0,
                        is_left_sibling: lvl % 2 == 1,
                        sibling_hash_blake3: "0".repeat(64),
                    })
                    .collect();
                let res = verify_inclusion_proof(&proof, baseline_chunk);
                assert!(matches!(res, Err(CaPlaneError::InvalidProof(_))), "unexpected: {res:?}");
            }
            // 7: Inclusion proof bogus geometry (wrong tree_level, pair_index, is_left_sibling).
            7 => {
                let mut proof = baseline_proof.clone();
                if !proof.siblings.is_empty() {
                    let idx = rng.next_usize(proof.siblings.len());
                    match rng.next_usize(3) {
                        0 => proof.siblings[idx].tree_level = proof.siblings[idx].tree_level.wrapping_add(1),
                        1 => proof.siblings[idx].pair_index = proof.siblings[idx].pair_index.wrapping_add(1),
                        _ => proof.siblings[idx].is_left_sibling = !proof.siblings[idx].is_left_sibling,
                    }
                }
                let res = verify_inclusion_proof(&proof, baseline_chunk);
                assert!(matches!(res, Err(CaPlaneError::InvalidProof(_))), "unexpected: {res:?}");
            }
            // 8: Inclusion proof missing or trailing sibling.
            8 => {
                let mut proof = baseline_proof.clone();
                if rng.next_usize(2) == 0 && !proof.siblings.is_empty() {
                    proof.siblings.pop();
                } else {
                    proof.siblings.push(BaoProofSibling {
                        tree_level: 9,
                        pair_index: 0,
                        is_left_sibling: false,
                        sibling_hash_blake3: "0".repeat(64),
                    });
                }
                let res = verify_inclusion_proof(&proof, baseline_chunk);
                assert!(matches!(res, Err(CaPlaneError::InvalidProof(_))), "unexpected: {res:?}");
            }
            // 9: Inclusion proof empty blob / chunk_count mismatch / chunk_index out of bounds.
            9 => {
                let mut proof = baseline_proof.clone();
                match rng.next_usize(3) {
                    0 => {
                        proof.total_bytes = 0;
                        proof.chunk_count = 0;
                    }
                    1 => proof.chunk_count = proof.chunk_count.saturating_add(1),
                    _ => proof.chunk_index = proof.chunk_count,
                }
                let res = verify_inclusion_proof(&proof, baseline_chunk);
                assert!(matches!(res, Err(CaPlaneError::InvalidProof(_))), "unexpected: {res:?}");
            }
            // 10: Inclusion proof malformed hex in root or sibling.
            10 => {
                let mut proof = baseline_proof.clone();
                if rng.next_usize(2) == 0 || proof.siblings.is_empty() {
                    proof.bao_root_blake3 = rng.malformed_hex();
                } else {
                    let idx = rng.next_usize(proof.siblings.len());
                    proof.siblings[idx].sibling_hash_blake3 = rng.malformed_hex();
                }
                let res = verify_inclusion_proof(&proof, baseline_chunk);
                assert!(res.is_err(), "malformed hex in proof must fail");
            }
            // 11: Inclusion proof with wrong chunk_bytes length or 1-bit flip.
            11 => {
                let mut chunk = baseline_chunk.to_vec();
                if rng.next_usize(2) == 0 {
                    chunk.pop();
                } else if !chunk.is_empty() {
                    let idx = rng.next_usize(chunk.len());
                    chunk[idx] ^= 0x80;
                }
                let res = verify_inclusion_proof(baseline_proof, &chunk);
                assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
            }
            // 12: Corrupted JSON deserialized into CaBlobManifest.
            12 => {
                let mutated = rng.mutate_json_bytes(&manifest_json);
                if let Ok(parsed) = serde_json::from_slice::<CaBlobManifest>(&mutated) {
                    let _ = validate_manifest_structure(&parsed, &baseline_manifest.bao_root_blake3);
                }
            }
            // 13: Corrupted JSON deserialized into BaoInclusionProof.
            _ => {
                let mutated = rng.mutate_json_bytes(&proof_json);
                if let Ok(parsed) = serde_json::from_slice::<BaoInclusionProof>(&mutated) {
                    let _ = verify_inclusion_proof(&parsed, baseline_chunk);
                }
            }
        }));
        if outcome.is_err() {
            panics += 1;
        }
    }
    panics
}

// ---------------------------------------------------------------------------
// Surface 3: extract_ca_refs & verify_json_ca_refs fuzz
// ---------------------------------------------------------------------------

const UNICODE_CF_PREFIXES: &[&str] = &[
    "\u{00AD}", "\u{034F}", "\u{061C}", "\u{180E}", "\u{200B}", "\u{200C}", "\u{200D}", "\u{200E}", "\u{200F}",
    "\u{202A}", "\u{202B}", "\u{202C}", "\u{202D}", "\u{202E}", "\u{2060}", "\u{2061}", "\u{2066}", "\u{2067}",
    "\u{2068}", "\u{2069}", "\u{206F}", "\u{FEFF}",
];

const CONTROL_CHAR_PREFIXES: &[char] = &[
    '\u{0000}', '\u{0001}', '\u{0007}', '\u{0008}', '\u{000B}', '\u{000C}', '\u{001B}', '\u{001F}', '\u{007F}',
    '\u{0080}', '\u{0085}', '\u{009B}', '\u{009F}',
];

fn build_deep_json(depth: usize, leaf: serde_json::Value, as_object: bool) -> serde_json::Value {
    let mut current = leaf;
    for _ in 0..depth {
        current = if as_object {
            serde_json::json!({ "n": current })
        } else {
            serde_json::Value::Array(vec![current])
        };
    }
    current
}

fn fuzz_json_ca_refs_surface(
    rng: &mut FuzzRng,
    store: &LatticeCaBaoStore,
    valid_blob: &BaoBlobRef,
    valid_proof: &BaoInclusionProof,
    iterations: usize,
) -> usize {
    let root = &valid_blob.bao_root_blake3;
    let mut panics = 0usize;

    for iter in 0..iterations {
        let variant = iter % 10;
        let outcome = catch_unwind(AssertUnwindSafe(|| match variant {
            // 0: Unicode Cf zero-width / bidi prefixes before ca:// / CA:// / Ca://.
            0 => {
                let p1 = UNICODE_CF_PREFIXES[rng.next_usize(UNICODE_CF_PREFIXES.len())];
                let p2 = UNICODE_CF_PREFIXES[rng.next_usize(UNICODE_CF_PREFIXES.len())];
                let scheme = ["ca://", "CA://", "Ca://", "cA://"][rng.next_usize(4)];
                let uri = format!("{p1}{p2}{scheme}{root}");
                let doc = serde_json::json!({ "uri": uri });
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidCaUri(_))));
                assert!(matches!(verify_json_ca_refs(store, &doc), Err(CaPlaneError::InvalidCaUri(_))));
            }
            // 1: C0 and C1 control character prefixes before ca://.
            1 => {
                let ctrl = CONTROL_CHAR_PREFIXES[rng.next_usize(CONTROL_CHAR_PREFIXES.len())];
                let scheme = ["ca://", "CA://", "Ca://"][rng.next_usize(3)];
                let uri = format!("{ctrl}{scheme}{root}");
                let doc = serde_json::json!({ "ptr": uri });
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidCaUri(_))));
                assert!(matches!(verify_json_ca_refs(store, &doc), Err(CaPlaneError::InvalidCaUri(_))));
            }
            // 2: Uppercase/mixed-case CA:// / Ca:// and malformed ca:// digests.
            2 => {
                let uri = match rng.next_usize(4) {
                    0 => format!("CA://{root}"),
                    1 => format!("Ca://{root}"),
                    2 => format!("ca://{}", root.to_ascii_uppercase()),
                    _ => format!("ca://{}", rng.malformed_hex()),
                };
                let doc = serde_json::json!([uri]);
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidCaUri(_))));
                assert!(matches!(verify_json_ca_refs(store, &doc), Err(CaPlaneError::InvalidCaUri(_))));
            }
            // 3: Deeply nested JSON (depth > MAX_CA_JSON_DEPTH = 32).
            3 => {
                let depth = MAX_CA_JSON_DEPTH + 1 + rng.next_usize(32);
                let as_obj = rng.next_usize(2) == 0;
                let leaf = serde_json::json!(format!("ca://{root}"));
                let doc = build_deep_json(depth, leaf, as_obj);
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::LimitExceeded(_))));
                assert!(matches!(verify_json_ca_refs(store, &doc), Err(CaPlaneError::LimitExceeded(_))));
            }
            // 4: Partial {"bao_root_blake3": ...} objects (missing fields, extra fields, bad types).
            4 => {
                let doc = match rng.next_usize(5) {
                    0 => serde_json::json!({ "bao_root_blake3": root }),
                    1 => serde_json::json!({
                        "bao_root_blake3": root,
                        "content_blake3": valid_blob.content_blake3,
                    }),
                    2 => serde_json::json!({
                        "bao_root_blake3": root,
                        "content_blake3": valid_blob.content_blake3,
                        "total_bytes": valid_blob.total_bytes,
                        "chunk_bytes": 4096,
                    }),
                    3 => serde_json::json!({
                        "bao_root_blake3": root,
                        "content_blake3": valid_blob.content_blake3,
                        "total_bytes": valid_blob.total_bytes,
                        "chunk_bytes": BAO_CHUNK_BYTES_U32,
                        "smuggled_extra": true,
                    }),
                    _ => serde_json::json!({
                        "bao_root_blake3": EMPTY_BAO_ROOT_BLAKE3,
                        "content_blake3": flip_first_hex_char(EMPTY_CONTENT_BLAKE3),
                        "total_bytes": 0,
                        "chunk_bytes": BAO_CHUNK_BYTES_U32,
                    }),
                };
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidBlobRef(_))));
                assert!(matches!(verify_json_ca_refs(store, &doc), Err(CaPlaneError::InvalidBlobRef(_))));
            }
            // 5: BaoBlobRef with invalid iroh_blob_ticket or redaction_proof_blake3.
            5 => {
                let mut bad_ref = valid_blob.clone();
                match rng.next_usize(4) {
                    0 => bad_ref.iroh_blob_ticket = Some("-leading-dash".to_string()),
                    1 => bad_ref.iroh_blob_ticket = Some("a".repeat(2_049)),
                    2 => bad_ref.iroh_blob_ticket = Some("bad\ncontrol".to_string()),
                    _ => bad_ref.redaction_proof_blake3 = Some(rng.malformed_hex()),
                }
                let doc = serde_json::json!({ "blob": bad_ref });
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidBlobRef(_))));
            }
            // 6: Malformed embedded BaoInclusionProof objects (must NOT bypass BaoBlobRef check).
            6 => {
                let mut bad_proof = valid_proof.clone();
                match rng.next_usize(4) {
                    0 => {
                        bad_proof.siblings.push(BaoProofSibling {
                            tree_level: 10,
                            pair_index: 0,
                            is_left_sibling: false,
                            sibling_hash_blake3: "0".repeat(64),
                        });
                    }
                    1 => {
                        bad_proof.chunk_count = bad_proof.chunk_count.saturating_add(5);
                    }
                    2 => {
                        bad_proof.total_bytes = u64::MAX;
                    }
                    _ => {
                        if let Some(first) = bad_proof.siblings.first_mut() {
                            first.tree_level = 99;
                        } else {
                            bad_proof.chunk_index = 99;
                        }
                    }
                }
                let doc = serde_json::json!({ "proof": bad_proof });
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidBlobRef(_))));
            }
            // 7: Malformed embedded CaBlobManifest / EvidenceBaoManifestWire objects.
            7 => {
                let doc = if rng.next_usize(2) == 0 {
                    serde_json::json!({
                        "schema": CA_MANIFEST_SCHEMA,
                        "bao_root_blake3": root,
                        "content_blake3": valid_blob.content_blake3,
                        "total_bytes": u64::MAX,
                        "chunk_bytes": BAO_CHUNK_BYTES_U32,
                        "chunk_hashes": [],
                        "chunk_content_hashes": [],
                    })
                } else {
                    serde_json::json!({
                        "bao_root_blake3": root,
                        "content_blake3": valid_blob.content_blake3,
                        "total_bytes": valid_blob.total_bytes,
                        "chunk_bytes": BAO_CHUNK_BYTES_U32,
                        "chunk_hashes": ["0".repeat(64)],
                    })
                };
                assert!(matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidBlobRef(_))));
            }
            // 8: Duplicate valid refs (verify deduplication and exact ref count).
            8 => {
                let copies = 4 + rng.next_usize(12);
                let mut items = Vec::with_capacity(copies);
                let uri = format!("ca://{root}");
                for i in 0..copies {
                    if i % 2 == 0 {
                        items.push(serde_json::to_value(valid_blob).expect("blob value"));
                    } else {
                        items.push(serde_json::Value::String(uri.clone()));
                    }
                }
                let doc = serde_json::json!({ "dups": items });
                let count = verify_json_ca_refs(store, &doc).expect("valid duplicates must verify");
                assert_eq!(count, copies);
            }
            // 9: Duplicate refs where one copy has tampered metadata (must fail closed!).
            _ => {
                let mut tampered = valid_blob.clone();
                if rng.next_usize(2) == 0 {
                    tampered.total_bytes = tampered.total_bytes.saturating_add(1);
                } else {
                    tampered.content_blake3 = flip_first_hex_char(&tampered.content_blake3);
                }
                let doc = serde_json::json!([valid_blob, format!("ca://{root}"), tampered]);
                assert!(matches!(verify_json_ca_refs(store, &doc), Err(CaPlaneError::VerificationFailed(_))));
            }
        }));
        if outcome.is_err() {
            panics += 1;
        }
    }
    panics
}

// ---------------------------------------------------------------------------
// Surface 4: CaStepCacheEntry deserialization & put_entry conflict/idempotency
// ---------------------------------------------------------------------------

fn fuzz_step_cache_entry_surface(
    rng: &mut FuzzRng,
    store: &LatticeCaBaoStore,
    cache: &CaStepCache,
    huge_artifact_roots: &mut Vec<String>,
    iterations: usize,
) -> usize {
    let valid_out_a = store.put_bytes(br#"{"v":"a"}"#).expect("put out a");
    let valid_out_b = store.put_bytes(br#"{"v":"b"}"#).expect("put out b");
    let artifact_1 = store.put_bytes(b"artifact-1").expect("put artifact 1");
    let artifact_2 = store.put_bytes(b"artifact-2").expect("put artifact 2");
    let non_json_out = store.put_bytes(b"<<<not-json>>>").expect("put non-json");
    let missing_root = "f".repeat(64);
    let broken_ref_json = format!(r#"{{"bad":"ca://{missing_root}"}}"#);
    let broken_ref_out = store.put_bytes(broken_ref_json.as_bytes()).expect("put broken ref json");

    let fixed_key = "1".repeat(64);
    let baseline_entry = CaStepCacheEntry {
        step_key: fixed_key.clone(),
        output_json_bao_root: valid_out_a.bao_root_blake3.clone(),
        output_artifact_roots: vec![artifact_1.bao_root_blake3.clone()],
        recorded_at_unix_secs: 1_767_000_000,
    };
    cache.put_entry(&baseline_entry).expect("seed baseline step cache entry");
    let baseline_entry_json = serde_json::to_vec(&baseline_entry).expect("entry json");

    let mut panics = 0usize;
    for iter in 0..iterations {
        let variant = iter % 10;
        let outcome = catch_unwind(AssertUnwindSafe(|| match variant {
            // 0: Idempotent re-put with same output roots and different timestamp.
            0 => {
                let mut idem = baseline_entry.clone();
                idem.recorded_at_unix_secs = rng.next_u64();
                cache.put_entry(&idem).expect("idempotent put_entry must succeed");
                let loaded = cache.get_verified_entry(&fixed_key).expect("read").expect("present");
                assert_eq!(loaded.output_json_bao_root, baseline_entry.output_json_bao_root);
                assert_eq!(loaded.output_artifact_roots, baseline_entry.output_artifact_roots);
            }
            // 1: Conflicting re-put with different output_json_bao_root.
            1 => {
                let conflict = CaStepCacheEntry {
                    step_key: fixed_key.clone(),
                    output_json_bao_root: valid_out_b.bao_root_blake3.clone(),
                    output_artifact_roots: vec![artifact_1.bao_root_blake3.clone()],
                    recorded_at_unix_secs: rng.next_u64(),
                };
                let res = cache.put_entry(&conflict);
                assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
            }
            // 2: Conflicting re-put with different output_artifact_roots.
            2 => {
                let conflict = CaStepCacheEntry {
                    step_key: fixed_key.clone(),
                    output_json_bao_root: valid_out_a.bao_root_blake3.clone(),
                    output_artifact_roots: if rng.next_usize(2) == 0 {
                        vec![artifact_2.bao_root_blake3.clone()]
                    } else {
                        Vec::new()
                    },
                    recorded_at_unix_secs: rng.next_u64(),
                };
                let res = cache.put_entry(&conflict);
                assert!(matches!(res, Err(CaPlaneError::VerificationFailed(_))), "unexpected: {res:?}");
            }
            // 3: Oversized output_artifact_roots (> MAX_STEP_ENTRY_BYTES / 64).
            3 => {
                let mut huge = Vec::new();
                std::mem::swap(&mut huge, huge_artifact_roots);
                let mut entry = CaStepCacheEntry {
                    step_key: rng.random_hex_64(),
                    output_json_bao_root: valid_out_a.bao_root_blake3.clone(),
                    output_artifact_roots: huge,
                    recorded_at_unix_secs: 1,
                };
                let res = cache.put_entry(&entry);
                assert!(matches!(res, Err(CaPlaneError::LimitExceeded(_))), "unexpected: {res:?}");
                *huge_artifact_roots = std::mem::take(&mut entry.output_artifact_roots);
            }
            // 4: Malformed hex in step_key / output_json_bao_root / output_artifact_roots.
            4 => {
                let mut entry = baseline_entry.clone();
                match rng.next_usize(3) {
                    0 => entry.step_key = rng.malformed_hex(),
                    1 => entry.output_json_bao_root = rng.malformed_hex(),
                    _ => entry.output_artifact_roots = vec![rng.malformed_hex()],
                }
                let res = cache.put_entry(&entry);
                assert!(matches!(res, Err(CaPlaneError::InvalidDigest(_))), "unexpected: {res:?}");
            }
            // 5: Missing output_json_bao_root blob in store.
            5 => {
                let entry = CaStepCacheEntry {
                    step_key: rng.random_hex_64(),
                    output_json_bao_root: missing_root.clone(),
                    output_artifact_roots: Vec::new(),
                    recorded_at_unix_secs: 1,
                };
                let res = cache.put_entry(&entry);
                assert!(matches!(res, Err(CaPlaneError::NotFound(_))), "unexpected: {res:?}");
            }
            // 6: Non-JSON output_json_bao_root blob.
            6 => {
                let entry = CaStepCacheEntry {
                    step_key: rng.random_hex_64(),
                    output_json_bao_root: non_json_out.bao_root_blake3.clone(),
                    output_artifact_roots: Vec::new(),
                    recorded_at_unix_secs: 1,
                };
                let res = cache.put_entry(&entry);
                assert!(matches!(res, Err(CaPlaneError::Encoding(_))), "unexpected: {res:?}");
            }
            // 7: Output JSON referencing a missing embedded ca:// root.
            7 => {
                let entry = CaStepCacheEntry {
                    step_key: rng.random_hex_64(),
                    output_json_bao_root: broken_ref_out.bao_root_blake3.clone(),
                    output_artifact_roots: Vec::new(),
                    recorded_at_unix_secs: 1,
                };
                let res = cache.put_entry(&entry);
                assert!(matches!(res, Err(CaPlaneError::NotFound(_))), "unexpected: {res:?}");
            }
            // 8: Explicit deny_unknown_fields / type-confusion deserialization fuzz.
            8 => {
                let bad_json = match rng.next_usize(4) {
                    0 => format!(
                        r#"{{"step_key":"{fixed_key}","output_json_bao_root":"{}","recorded_at_unix_secs":1,"extra":true}}"#,
                        valid_out_a.bao_root_blake3
                    ),
                    1 => format!(
                        r#"{{"step_key":"{fixed_key}","output_json_bao_root":"{}","recorded_at_unix_secs":-5}}"#,
                        valid_out_a.bao_root_blake3
                    ),
                    2 => format!(r#"{{"step_key":"{fixed_key}","recorded_at_unix_secs":1}}"#),
                    _ => r#"{"step_key":123,"output_json_bao_root":null,"recorded_at_unix_secs":"bad"}"#.to_string(),
                };
                assert!(serde_json::from_str::<CaStepCacheEntry>(&bad_json).is_err());
            }
            // 9: Mutated raw JSON bytes deserialized into CaStepCacheEntry & fed to put_entry.
            _ => {
                let mutated = rng.mutate_json_bytes(&baseline_entry_json);
                if let Ok(parsed) = serde_json::from_slice::<CaStepCacheEntry>(&mutated) {
                    let _ = cache.put_entry(&parsed);
                }
            }
        }));
        if outcome.is_err() {
            panics += 1;
        }
    }
    panics
}

#[test]
fn statm_rss_sampler_reads_nonzero_resident_bytes_on_linux() {
    #[cfg(target_os = "linux")]
    {
        let rss = sample_rss_bytes().expect("Linux /proc/self/statm must be readable without unsafe");
        assert!(rss > 0, "process RSS must be positive, got {rss}");
    }
}

#[test]
fn adversarial_ca_plane_oom_and_panic_fuzz_burst() {
    let _guard = RSS_SERIALIZATION_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

    // Warm up stores, fixtures, and reusable large adversarial vectors BEFORE sampling before_rss
    // so the RSS delta measures growth from the fuzz burst itself rather than one-time test setup.
    let src_dir = tempfile::tempdir().expect("src tempdir");
    let dst_dir = tempfile::tempdir().expect("dst tempdir");
    let src_store = LatticeCaBaoStore::open_or_create(src_dir.path().join("ca")).expect("src store");
    let dst_store = LatticeCaBaoStore::open_or_create(dst_dir.path().join("ca")).expect("dst store");
    let dst_cache = CaStepCache::new(dst_store.clone());

    let mut bundle_fixtures = BundleFuzzFixtures::build(&src_store);
    let multi_chunk: Vec<u8> = (0..(5 * BAO_CHUNK_BYTES - 91)).map(|i| ((i * 53 + 11) & 0xff) as u8).collect();
    let multi_ref = dst_store.put_bytes(&multi_chunk).expect("put multi-chunk");
    let small_json_ref = dst_store.put_bytes(b"small-json-ca-ref-payload").expect("put small ref");
    let baseline_manifest = dst_store.read_manifest(&multi_ref.bao_root_blake3).expect("read manifest");
    let baseline_proof = build_inclusion_proof_from_bytes(&multi_chunk, 2).expect("build proof");
    let baseline_chunk = &multi_chunk[(2 * BAO_CHUNK_BYTES)..(3 * BAO_CHUNK_BYTES)];
    let dst_chunks_before = dst_store.list_chunk_hashes().expect("chunks before").len();

    let mut rng = FuzzRng::new(0x4C41_5454_4943_4531);
    let start = Instant::now();

    let ((p1, p2, p3, p4), rss_delta) = measure_rss_delta(|| {
        let p1 = fuzz_bundle_surface(&mut rng, &mut bundle_fixtures, &dst_cache, BUNDLE_SURFACE_MUTATIONS);
        let p2 = fuzz_manifest_and_proof_surface(
            &mut rng,
            &baseline_manifest,
            &baseline_proof,
            baseline_chunk,
            &mut bundle_fixtures.huge_manifest_hashes,
            CORE_SURFACE_MUTATIONS,
        );
        let p3 =
            fuzz_json_ca_refs_surface(&mut rng, &dst_store, &small_json_ref, &baseline_proof, CORE_SURFACE_MUTATIONS);
        let p4 = fuzz_step_cache_entry_surface(
            &mut rng,
            &dst_store,
            &dst_cache,
            &mut bundle_fixtures.huge_artifact_roots,
            CORE_SURFACE_MUTATIONS,
        );
        (p1, p2, p3, p4)
    });

    let elapsed = start.elapsed();
    let total_mutations = BUNDLE_SURFACE_MUTATIONS + CORE_SURFACE_MUTATIONS * 3;
    let total_panics = p1 + p2 + p3 + p4;

    if let Some(rss) = rss_delta {
        eprintln!(
            "[test_ca_plane_oom_fuzz] mutations={total_mutations} panics={total_panics} elapsed_ms={} rss_before={}B rss_after={}B rss_delta={}B ({:.2} MiB)",
            elapsed.as_millis(),
            rss.before_bytes,
            rss.after_bytes,
            rss.delta_bytes,
            (rss.delta_bytes as f64) / (1024.0 * 1024.0),
        );
        assert!(
            rss.delta_bytes < MAX_RSS_GROWTH_BYTES,
            "RSS grew by {} bytes ({:.2} MiB), exceeding 32 MiB ceiling across {total_mutations} mutations",
            rss.delta_bytes,
            (rss.delta_bytes as f64) / (1024.0 * 1024.0),
        );
    }

    assert!(total_mutations >= 1_000, "fuzz burst must execute >= 1,000 mutations");
    assert_eq!(
        total_panics, 0,
        "fuzz burst must produce 0 panics (bundle={p1}, manifest/proof={p2}, json_refs={p3}, step_cache={p4})"
    );
    assert!(elapsed < Duration::from_secs(10), "deterministic fuzz burst took unexpectedly long: {elapsed:?}");
    // Verify rejected adversarial bundles caused ZERO chunk pollution in dst_store
    // (only the 6 small blobs deliberately seeded by surface 4 were added).
    let dst_chunks_after = dst_store.list_chunk_hashes().expect("chunks after").len();
    assert_eq!(
        dst_chunks_after,
        dst_chunks_before + 6,
        "rejected adversarial bundles must not pollute dst_store chunk pool"
    );
}

// ---------------------------------------------------------------------------
// Fault-Injecting Crash-Point & Concurrency Suite
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn crash_point_leftover_tmp_files_do_not_corrupt_or_block_store_operations() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store_root = temp.path().join("ca");
    let store = LatticeCaBaoStore::open_or_create(&store_root).expect("create store");
    let cache = CaStepCache::new(store.clone());

    let blob_ref = store.put_bytes(b"{\"status\":\"healthy\"}").expect("put blob");
    let step_key = "a".repeat(64);
    let entry = CaStepCacheEntry {
        step_key: step_key.clone(),
        output_json_bao_root: blob_ref.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 100,
    };
    cache.put_entry(&entry).expect("put entry");

    // Inject crash-artifact `.tmp.*` files across all three subdirs + parent staging dir.
    let chunk_tmp = store_root.join("chunks").join(".tmp.deadbeef.0.0000.chunk");
    let manifest_tmp = store_root.join("manifests").join(".tmp.deadbeef.1.0000.json");
    let step_tmp = store_root.join("step_cache").join(".tmp.deadbeef.2.0000.json");
    let root_tmp = temp.path().join(".tmp.ca-root.deadbeef.3");

    fs::write(&chunk_tmp, b"partial-chunk-bytes").expect("write chunk tmp");
    fs::write(&manifest_tmp, b"{truncated-manifest").expect("write manifest tmp");
    fs::write(&step_tmp, b"").expect("write zero-byte step tmp");
    fs::create_dir(&root_tmp).expect("create leftover staging root dir");
    for file in [&chunk_tmp, &manifest_tmp, &step_tmp] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).expect("chmod 0600 tmp");
    }

    // Reopening and exercising every read/write/export/import path must ignore `.tmp.*`.
    let reopened = LatticeCaBaoStore::open_existing(&store_root).expect("reopen with leftover tmp files");
    let reopened_cache = CaStepCache::new(reopened.clone());
    assert_eq!(reopened.list_chunk_hashes().expect("list chunks").len(), 1);
    reopened.verify_root(&blob_ref.bao_root_blake3).expect("verify existing root");
    let loaded = reopened_cache
        .get_verified_output_json(&step_key, 4096)
        .expect("read existing step")
        .expect("step present");
    assert_eq!(loaded.0, entry);

    let second_ref = reopened.put_bytes(b"{\"status\":\"post-crash\"}").expect("write new blob after crash");
    let second_key = "b".repeat(64);
    reopened_cache
        .put_entry(&CaStepCacheEntry {
            step_key: second_key.clone(),
            output_json_bao_root: second_ref.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 200,
        })
        .expect("write new step after crash");

    let signing_key = test_signing_key(77);
    let bundle = reopened_cache
        .export_cache_bundle(&[step_key, second_key], &BTreeSet::new(), &signing_key)
        .expect("export bundle with leftover tmp files");
    let dst_dir = tempfile::tempdir().expect("dst tempdir");
    let dst_cache = CaStepCache::new(LatticeCaBaoStore::open_or_create(dst_dir.path().join("ca")).expect("dst store"));
    let report = dst_cache
        .import_verified_cache_bundle(&bundle, &[signing_key.public_key_hex()])
        .expect("import exported bundle");
    assert_eq!(report.entries_imported, 2);
}

#[cfg(unix)]
#[test]
fn crash_point_partial_step_cache_writes_and_concurrent_mid_import_rollback() {
    let src_dir = tempfile::tempdir().expect("src tempdir");
    let dst_dir = tempfile::tempdir().expect("dst tempdir");
    let src_store = LatticeCaBaoStore::open_or_create(src_dir.path().join("ca")).expect("src store");
    let dst_store = LatticeCaBaoStore::open_or_create(dst_dir.path().join("ca")).expect("dst store");
    let src_cache = CaStepCache::new(src_store.clone());
    let dst_cache = CaStepCache::new(dst_store.clone());
    let signing_key = test_signing_key(61);
    let trusted = vec![signing_key.public_key_hex()];

    // Part A: Partial / truncated step_cache/<key>.json fails closed on read AND put_entry,
    // without disturbing healthy sibling keys.
    let healthy_out = dst_store.put_bytes(br#"{"ok":true}"#).expect("put healthy");
    let healthy_key = "1".repeat(64);
    dst_cache
        .put_entry(&CaStepCacheEntry {
            step_key: healthy_key.clone(),
            output_json_bao_root: healthy_out.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 10,
        })
        .expect("seed healthy entry");

    let torn_key = "2".repeat(64);
    let torn_path = dst_store.root().join("step_cache").join(format!("{torn_key}.json"));
    fs::write(&torn_path, br#"{"step_key":"2222222222"#).expect("write truncated step file");
    fs::set_permissions(&torn_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600 torn");

    assert!(
        matches!(dst_cache.get_verified_entry(&torn_key), Err(CaPlaneError::InvalidBundle(_))),
        "truncated step_cache file must fail closed on read"
    );
    assert!(
        matches!(
            dst_cache.put_entry(&CaStepCacheEntry {
                step_key: torn_key,
                output_json_bao_root: healthy_out.bao_root_blake3.clone(),
                output_artifact_roots: Vec::new(),
                recorded_at_unix_secs: 11,
            }),
            Err(CaPlaneError::InvalidBundle(_))
        ),
        "put_entry must not silently overwrite a corrupted existing step_cache file"
    );
    assert!(dst_cache.get_verified_entry(&healthy_key).expect("healthy read").is_some());

    // Part B: Deterministic mid-import rollback via `.step_cache.lock` synchronization:
    // Bundle contains two sorted entries (key_a < key_b). While we hold `.step_cache.lock`,
    // `import_verified_cache_bundle` passes `verify_bundle_entries_and_closure`, writes manifests,
    // and blocks right before `commit_step_cache_entries_with_rollback`. We inject a conflicting
    // `key_b` on disk and release the lock -> import writes `key_a`, hits conflict on `key_b`,
    // and rolls back `key_a` cleanly.
    let key_a = "3".repeat(64);
    let key_b = "4".repeat(64);
    let out_a = src_store.put_bytes(br#"{"entry":"a"}"#).expect("put a");
    let out_b = src_store.put_bytes(br#"{"entry":"b"}"#).expect("put b");
    let entry_a = CaStepCacheEntry {
        step_key: key_a.clone(),
        output_json_bao_root: out_a.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 100,
    };
    let entry_b = CaStepCacheEntry {
        step_key: key_b.clone(),
        output_json_bao_root: out_b.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 101,
    };
    src_cache.put_entry(&entry_a).expect("seed src a");
    src_cache.put_entry(&entry_b).expect("seed src b");
    let bundle = src_cache
        .export_cache_bundle(&[key_a.clone(), key_b.clone()], &BTreeSet::new(), &signing_key)
        .expect("export 2-entry bundle");

    // Seed conflicting blob for key_b in dst_store (not yet linked into step_cache!).
    let conflict_b_out = dst_store.put_bytes(br#"{"entry":"b-conflict"}"#).expect("put conflict b");
    let conflict_b_entry = CaStepCacheEntry {
        step_key: key_b.clone(),
        output_json_bao_root: conflict_b_out.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 500,
    };
    let conflict_b_bytes = serde_json::to_vec(&conflict_b_entry).expect("ser conflict b");

    let lock_path = dst_store.root().join(STEP_CACHE_LOCK_FILENAME);
    let lock_file = fs::OpenOptions::new().read(true).write(true).open(&lock_path).expect("open lockfile");
    lock_file.lock().expect("acquire exclusive step_cache lock in test");

    let dst_cache_bg = dst_cache.clone();
    let bundle_bg = bundle.clone();
    let trusted_bg = trusted.clone();
    let import_handle = std::thread::spawn(move || dst_cache_bg.import_verified_cache_bundle(&bundle_bg, &trusted_bg));

    // Wait until import has passed pre-commit verification and written manifest `out_a`.
    let manifest_a_path = dst_store.root().join("manifests").join(format!("{}.json", out_a.bao_root_blake3));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !manifest_a_path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for import thread to reach commit lock");
        std::thread::sleep(Duration::from_millis(2));
    }

    // Inject conflicting key_b while holding `.step_cache.lock`, then unlock.
    let key_b_path = dst_store.root().join("step_cache").join(format!("{key_b}.json"));
    fs::write(&key_b_path, &conflict_b_bytes).expect("inject conflicting key_b");
    fs::set_permissions(&key_b_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600 key_b");
    lock_file.unlock().expect("unlock step_cache lock");

    let import_res = import_handle.join().expect("join import thread");
    assert!(
        matches!(import_res, Err(CaPlaneError::VerificationFailed(_))),
        "mid-import conflicting key_b must fail closed with VerificationFailed, got: {import_res:?}"
    );
    assert!(
        dst_cache.get_verified_entry(&key_a).expect("check rollback").is_none(),
        "newly written key_a must be rolled back when key_b fails mid-import"
    );
    let surviving_b = dst_cache.get_verified_entry(&key_b).expect("read key_b").expect("key_b survives");
    assert_eq!(surviving_b.output_json_bao_root, conflict_b_out.bao_root_blake3);

    // Part C: Concurrent race between rolling-back multi-entry import and concurrent `put_entry`
    // for the same key_c across 12 rounds: `put_entry` must ALWAYS succeed and survive!
    for round in 0u8..12 {
        let key_c = format!("{round:02x}{}", "c".repeat(62));
        let key_d = format!("{round:02x}{}", "d".repeat(62));
        let out_c = src_store.put_bytes(format!(r#"{{"c":{round}}}"#).as_bytes()).expect("src c");
        let out_d = src_store.put_bytes(format!(r#"{{"d":{round}}}"#).as_bytes()).expect("src d");
        let _ = dst_store.put_bytes(format!(r#"{{"c":{round}}}"#).as_bytes()).expect("dst c");
        let dst_conflict_d = dst_store.put_bytes(format!(r#"{{"d_conflict":{round}}}"#).as_bytes()).expect("dst d");

        let entry_c = CaStepCacheEntry {
            step_key: key_c.clone(),
            output_json_bao_root: out_c.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 600 + u64::from(round),
        };
        let entry_d = CaStepCacheEntry {
            step_key: key_d.clone(),
            output_json_bao_root: out_d.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 700 + u64::from(round),
        };
        src_cache.put_entry(&entry_c).expect("src put c");
        src_cache.put_entry(&entry_d).expect("src put d");
        let round_bundle = src_cache
            .export_cache_bundle(&[key_c.clone(), key_d.clone()], &BTreeSet::new(), &signing_key)
            .expect("export round bundle");

        let conflict_d_entry = CaStepCacheEntry {
            step_key: key_d.clone(),
            output_json_bao_root: dst_conflict_d.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 900 + u64::from(round),
        };
        let conflict_d_bytes = serde_json::to_vec(&conflict_d_entry).expect("ser conflict d");

        // Hold lock while import thread advances to commit_step_cache_entries_with_rollback.
        lock_file.lock().expect("lock round");
        let c_import = dst_cache.clone();
        let trusted_round = trusted.clone();
        let t_import = std::thread::spawn(move || c_import.import_verified_cache_bundle(&round_bundle, &trusted_round));

        let manifest_d_path = dst_store.root().join("manifests").join(format!("{}.json", out_d.bao_root_blake3));
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !manifest_d_path.exists() {
            assert!(Instant::now() < wait_deadline, "round {round} import timed out before commit");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Inject conflicting key_d, spawn concurrent put_entry(entry_c), then release the lock.
        let key_d_path = dst_store.root().join("step_cache").join(format!("{key_d}.json"));
        fs::write(&key_d_path, &conflict_d_bytes).expect("inject conflict d");
        fs::set_permissions(&key_d_path, fs::Permissions::from_mode(0o600)).expect("chmod conflict d");

        let c_put = dst_cache.clone();
        let entry_c_put = entry_c.clone();
        let t_put = std::thread::spawn(move || c_put.put_entry(&entry_c_put));
        std::thread::sleep(Duration::from_millis(2));
        lock_file.unlock().expect("unlock round");

        let imp_err = t_import.join().expect("join import");
        let put_ok = t_put.join().expect("join put");
        assert!(imp_err.is_err(), "round {round}: conflicting import must fail closed");
        put_ok.expect("round concurrent put_entry must succeed");
        assert!(
            dst_cache.get_verified_entry(&key_c).expect("verify key_c").is_some(),
            "round {round}: rolling-back import must NEVER unlink entry committed by concurrent put_entry"
        );
    }

    // Confirm zero leftover `.tmp.*` files remain in `step_cache/`.
    for entry in fs::read_dir(dst_store.root().join("step_cache")).expect("read step_cache") {
        let name = entry.expect("dir entry").file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".tmp."), "leftover temp file in step_cache/: {name}");
    }
}

#[cfg(unix)]
#[test]
fn concurrency_open_or_create_under_setgid_parent_dir_enforces_exact_0700() {
    let temp = tempfile::tempdir().expect("tempdir");
    let setgid_parent = temp.path().join("setgid-parent");
    fs::create_dir(&setgid_parent).expect("create setgid parent");
    fs::set_permissions(&setgid_parent, fs::Permissions::from_mode(0o2755)).expect("chmod 02755");
    assert_eq!(fs::metadata(&setgid_parent).expect("meta").permissions().mode() & 0o7777, 0o2755);

    for round in 0..6 {
        let root = setgid_parent.join(format!("ca-store-{round}"));
        let barrier = Arc::new(Barrier::new(12));
        let mut handles = Vec::new();
        for tid in 0..12usize {
            let barrier = Arc::clone(&barrier);
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let store = LatticeCaBaoStore::open_or_create(&root)?;
                let payload = format!("thread-{tid}-round-{round}");
                let blob = store.put_bytes(payload.as_bytes())?;
                store.verify_root(&blob.bao_root_blake3)?;
                Ok::<(), CaPlaneError>(())
            }));
        }
        for handle in handles {
            handle
                .join()
                .expect("join thread")
                .expect("concurrent open_or_create + put_bytes under 0o2755 parent must succeed");
        }
        assert_eq!(
            fs::metadata(&root).expect("root meta").permissions().mode() & 0o7777,
            0o700,
            "root dir must have exact 0700 mode without inherited setgid bit"
        );
        for subdir in ["chunks", "manifests", "step_cache"] {
            assert_eq!(
                fs::metadata(root.join(subdir)).expect("sub meta").permissions().mode() & 0o7777,
                0o700,
                "subdir {subdir} must have exact 0700 mode"
            );
        }
    }

    let leftovers: Vec<String> = fs::read_dir(&setgid_parent)
        .expect("read parent")
        .filter_map(|entry| {
            let name = entry.expect("entry").file_name().to_string_lossy().into_owned();
            name.starts_with(".tmp.").then_some(name)
        })
        .collect();
    assert!(leftovers.is_empty(), "zero staging temp dirs may remain: {leftovers:?}");
}

#[cfg(unix)]
#[test]
fn fault_injection_symlink_and_permissive_step_cache_lock_rejected_fail_closed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store_root = temp.path().join("ca");
    let store = LatticeCaBaoStore::open_or_create(&store_root).expect("create store");
    let cache = CaStepCache::new(store.clone());

    let out_ref = store.put_bytes(br#"{"lock":"test"}"#).expect("put blob");
    let entry_1 = CaStepCacheEntry {
        step_key: "1".repeat(64),
        output_json_bao_root: out_ref.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 1,
    };
    cache.put_entry(&entry_1).expect("seed lockfile via put_entry");

    let lock_path = store_root.join(STEP_CACHE_LOCK_FILENAME);
    assert_eq!(fs::metadata(&lock_path).expect("lock meta").permissions().mode() & 0o7777, 0o600);

    let entry_2 = CaStepCacheEntry {
        step_key: "2".repeat(64),
        output_json_bao_root: out_ref.bao_root_blake3,
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 2,
    };

    // 1. Permissive and special-bit modes on `.step_cache.lock` must fail closed.
    for bad_mode in [0o644u32, 0o660, 0o666, 0o604, 0o2600, 0o4600, 0o1600] {
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(bad_mode)).expect("chmod bad lock");
        assert!(
            matches!(cache.put_entry(&entry_2), Err(CaPlaneError::UnsafePath(_))),
            ".step_cache.lock mode {bad_mode:04o} must be rejected with UnsafePath"
        );
    }

    // 2. Symlink pointing to a valid 0600 decoy file must fail closed via O_NOFOLLOW.
    fs::remove_file(&lock_path).expect("remove lockfile");
    let decoy = temp.path().join("decoy.lock");
    fs::write(&decoy, b"").expect("write decoy");
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o600)).expect("chmod decoy 0600");
    std::os::unix::fs::symlink(&decoy, &lock_path).expect("symlink lockfile");
    assert!(
        matches!(cache.put_entry(&entry_2), Err(CaPlaneError::UnsafePath(_))),
        "symlinked .step_cache.lock must fail closed with UnsafePath"
    );

    // 3. Dangling symlink at `.step_cache.lock` must fail closed.
    fs::remove_file(&lock_path).expect("remove symlink");
    std::os::unix::fs::symlink(temp.path().join("nonexistent-target"), &lock_path).expect("dangling symlink");
    assert!(
        matches!(cache.put_entry(&entry_2), Err(CaPlaneError::UnsafePath(_))),
        "dangling symlink .step_cache.lock must fail closed with UnsafePath"
    );

    // 4. Directory at `.step_cache.lock` must fail closed.
    fs::remove_file(&lock_path).expect("remove dangling symlink");
    fs::create_dir(&lock_path).expect("create dir at lock path");
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o700)).expect("chmod dir");
    assert!(
        matches!(cache.put_entry(&entry_2), Err(CaPlaneError::UnsafePath(_))),
        "directory at .step_cache.lock must fail closed with UnsafePath"
    );

    // 5. Removing the hostile lock path allows clean recovery with exact 0600 permissions.
    fs::remove_dir(&lock_path).expect("remove hostile dir");
    cache.put_entry(&entry_2).expect("put_entry recovers after hostile lock removed");
    assert_eq!(fs::metadata(&lock_path).expect("recovered lock meta").permissions().mode() & 0o7777, 0o600);
}

#[cfg(unix)]
#[test]
fn fault_injection_post_open_chmod_0755_and_symlink_swap_on_subdirs_rejected() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store_root = temp.path().join("ca");
    let store = LatticeCaBaoStore::open_or_create(&store_root).expect("open store");
    let cache = CaStepCache::new(store.clone());

    let blob_ref = store.put_bytes(br#"{"subdir":"guard"}"#).expect("seed blob");
    let step_key = "7".repeat(64);
    let entry = CaStepCacheEntry {
        step_key: step_key.clone(),
        output_json_bao_root: blob_ref.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 42,
    };
    cache.put_entry(&entry).expect("seed step entry");

    let decoy_dir = temp.path().join("decoy-dir");
    fs::create_dir(&decoy_dir).expect("create decoy dir");
    fs::set_permissions(&decoy_dir, fs::Permissions::from_mode(0o700)).expect("chmod decoy 0700");

    // 1. Post-open chmod 0755 and symlink swap on `chunks/`.
    let chunks_path = store_root.join("chunks");
    fs::set_permissions(&chunks_path, fs::Permissions::from_mode(0o755)).expect("chmod chunks 0755");
    assert!(matches!(store.verify_root(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(
        store.read_verified_bytes(&blob_ref.bao_root_blake3, 4096),
        Err(CaPlaneError::UnsafePath(_))
    ));
    assert!(matches!(store.read_verified_chunk(&blob_ref.bao_root_blake3, 0), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.list_chunk_hashes(), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.put_bytes(b"new-after-chmod"), Err(CaPlaneError::UnsafePath(_))));
    fs::set_permissions(&chunks_path, fs::Permissions::from_mode(0o700)).expect("restore chunks 0700");

    let chunks_backup = temp.path().join("chunks-backup");
    fs::rename(&chunks_path, &chunks_backup).expect("move chunks");
    std::os::unix::fs::symlink(&decoy_dir, &chunks_path).expect("symlink chunks");
    assert!(matches!(store.verify_root(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.list_chunk_hashes(), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.put_bytes(b"new-after-symlink"), Err(CaPlaneError::UnsafePath(_))));
    fs::remove_file(&chunks_path).expect("remove chunks symlink");
    fs::rename(&chunks_backup, &chunks_path).expect("restore chunks");

    // 2. Post-open chmod 0755 and symlink swap on `manifests/`.
    let manifests_path = store_root.join("manifests");
    fs::set_permissions(&manifests_path, fs::Permissions::from_mode(0o755)).expect("chmod manifests 0755");
    assert!(matches!(store.read_manifest(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.verify_root(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.put_bytes(b"new-manifest-chmod"), Err(CaPlaneError::UnsafePath(_))));
    fs::set_permissions(&manifests_path, fs::Permissions::from_mode(0o700)).expect("restore manifests 0700");

    let manifests_backup = temp.path().join("manifests-backup");
    fs::rename(&manifests_path, &manifests_backup).expect("move manifests");
    std::os::unix::fs::symlink(&decoy_dir, &manifests_path).expect("symlink manifests");
    assert!(matches!(store.read_manifest(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(store.put_bytes(b"new-manifest-symlink"), Err(CaPlaneError::UnsafePath(_))));
    fs::remove_file(&manifests_path).expect("remove manifests symlink");
    fs::rename(&manifests_backup, &manifests_path).expect("restore manifests");

    // 3. Post-open chmod 0755 and symlink swap on `step_cache/`.
    let step_cache_path = store_root.join("step_cache");
    let new_entry = CaStepCacheEntry {
        step_key: "8".repeat(64),
        output_json_bao_root: blob_ref.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 43,
    };
    fs::set_permissions(&step_cache_path, fs::Permissions::from_mode(0o755)).expect("chmod step_cache 0755");
    assert!(matches!(cache.get_verified_entry(&step_key), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(cache.get_verified_output_json(&step_key, 4096), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(cache.put_entry(&new_entry), Err(CaPlaneError::UnsafePath(_))));
    fs::set_permissions(&step_cache_path, fs::Permissions::from_mode(0o700)).expect("restore step_cache 0700");

    let step_cache_backup = temp.path().join("step_cache-backup");
    fs::rename(&step_cache_path, &step_cache_backup).expect("move step_cache");
    std::os::unix::fs::symlink(&decoy_dir, &step_cache_path).expect("symlink step_cache");
    assert!(matches!(cache.get_verified_entry(&step_key), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(cache.put_entry(&new_entry), Err(CaPlaneError::UnsafePath(_))));
    fs::remove_file(&step_cache_path).expect("remove step_cache symlink");
    fs::rename(&step_cache_backup, &step_cache_path).expect("restore step_cache");

    // 4. After restoring exact 0700 real directories, store and cache work cleanly again.
    store.verify_root(&blob_ref.bao_root_blake3).expect("verify after restore");
    assert!(cache.get_verified_entry(&step_key).expect("read after restore").is_some());
}

// ---------------------------------------------------------------------------
// Shift-Left Static Source Invariant Guardrails
// ---------------------------------------------------------------------------

fn production_source_only(source: &str) -> &str {
    source.split("\n#[cfg(test)]").next().unwrap_or(source)
}

/// Strip `//` line comments and `/* ... */` block comments while preserving string literals
/// and line structure so static checks never false-positive on comments or miss real code.
fn strip_rust_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut block_depth: usize = 0;
    let mut in_string = false;
    let mut raw_hashes: Option<usize> = None;

    while i < bytes.len() {
        if block_depth > 0 {
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if let Some(hashes) = raw_hashes {
            if bytes[i] == b'"'
                && bytes[i + 1..].len() >= hashes
                && bytes[i + 1..i + 1 + hashes].iter().all(|b| *b == b'#')
            {
                out.push('"');
                for _ in 0..hashes {
                    out.push('#');
                }
                i += 1 + hashes;
                raw_hashes = None;
            } else {
                out.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }
        if in_string {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i] as char);
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_string = false;
            }
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }

        // Check for raw string literal `r#"..."#` / `br#"..."#`.
        if (bytes[i] == b'r' || (bytes[i] == b'b' && i + 1 < bytes.len() && bytes[i + 1] == b'r'))
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let r_pos = if bytes[i] == b'b' { i + 1 } else { i };
            let mut j = r_pos + 1;
            while j < bytes.len() && bytes[j] == b'#' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let hashes = j - (r_pos + 1);
                out.push_str(&source[i..=j]);
                i = j + 1;
                raw_hashes = Some(hashes);
                continue;
            }
        }

        if bytes[i] == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }

        let ch = source[i..].chars().next().expect("valid utf8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extract the brace-delimited body `{ ... }` starting after the first occurrence of `anchor`.
fn extract_braced_block_after<'a>(code: &'a str, anchor: &str) -> &'a str {
    let start = code.find(anchor).unwrap_or_else(|| panic!("expected anchor '{anchor}' in production source"));
    let after_anchor = &code[start + anchor.len()..];
    let open_rel = after_anchor.find('{').unwrap_or_else(|| panic!("expected opening '{{' after anchor '{anchor}'"));
    let body_start = start + anchor.len() + open_rel;
    let bytes = code.as_bytes();
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut i = body_start;
    while i < bytes.len() {
        if in_string {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &code[body_start..=i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unclosed '{{' block after anchor '{anchor}'");
}

fn contains_3_digit_octal_mask_0o777(code: &str) -> bool {
    let needle = "& 0o777";
    let mut search_from = 0usize;
    while let Some(rel) = code[search_from..].find(needle) {
        let end = search_from + rel + needle.len();
        let next_is_octal = code.as_bytes().get(end).is_some_and(|b| matches!(b, b'0'..=b'7'));
        if !next_is_octal {
            return true;
        }
        search_from = end;
    }
    false
}

#[test]
fn shift_left_static_source_invariants_ca_plane_and_operation_executor() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ca_plane_path = manifest_dir.join("src/operation_pack/ca_plane.rs");
    let operation_path = manifest_dir.join("src/engine/executor/operation.rs");

    let ca_plane_raw = fs::read_to_string(&ca_plane_path).expect("read src/operation_pack/ca_plane.rs");
    let operation_raw = fs::read_to_string(&operation_path).expect("read src/engine/executor/operation.rs");

    let ca_prod = strip_rust_comments(production_source_only(&ca_plane_raw));
    let op_prod = strip_rust_comments(production_source_only(&operation_raw));

    // Invariant 1: ca_plane.rs NEVER uses bare fs::File::open(, fs::rename(, fs::remove_file(,
    // fs::set_permissions( in production code (must use pinned cap_std::fs::Dir / O_NOFOLLOW).
    for forbidden in [
        "fs::File::open(",
        "fs::rename(",
        "fs::remove_file(",
        "fs::set_permissions(",
    ] {
        assert!(
            !ca_prod.contains(forbidden),
            "SHIFT-LEFT REGRESSION: production src/operation_pack/ca_plane.rs must NEVER call bare `{forbidden}`; use pinned cap_std::fs::Dir / OpenOptions with O_NOFOLLOW"
        );
    }

    // Invariant 2: ca_plane.rs NEVER masks private mode checks with `& 0o777` (must use `& 0o7777`).
    assert!(
        !contains_3_digit_octal_mask_0o777(&ca_prod),
        "SHIFT-LEFT REGRESSION: production src/operation_pack/ca_plane.rs must NEVER mask mode checks with `& 0o777`; use `& 0o7777` so setuid/setgid/sticky bits are rejected"
    );
    for mode_fn in [
        "fn check_dir_private_owner(",
        "fn check_cap_dir_private_owner(",
        "fn check_file_private_owner(",
    ] {
        let body = extract_braced_block_after(&ca_prod, mode_fn);
        assert!(
            body.contains("& 0o7777"),
            "SHIFT-LEFT REGRESSION: `{mode_fn}` in ca_plane.rs must mask modes with `& 0o7777`"
        );
    }

    // Invariant 3: ca_plane.rs NEVER calls `try_clone_to_owned` inside `sync_cap_dir`
    // (must use direct `nix::unistd::fsync`).
    let sync_cap_dir_body = extract_braced_block_after(&ca_prod, "fn sync_cap_dir(");
    assert!(
        !sync_cap_dir_body.contains("try_clone_to_owned"),
        "SHIFT-LEFT REGRESSION: sync_cap_dir must NEVER call `try_clone_to_owned` (LAT3-L1)"
    );
    assert!(
        sync_cap_dir_body.contains("nix::unistd::fsync("),
        "SHIFT-LEFT REGRESSION: sync_cap_dir must call direct `nix::unistd::fsync(...)` (LAT3-L1)"
    );

    // Invariant 4: ca_plane.rs `verify_cache_bundle_signature` runs
    // `validate_bundle_pre_hash_bounds` strictly BEFORE `cache_bundle_blake3`.
    let verify_sig_body = extract_braced_block_after(&ca_prod, "pub fn verify_cache_bundle_signature(");
    let bounds_pos = verify_sig_body
        .find("validate_bundle_pre_hash_bounds(")
        .expect("verify_cache_bundle_signature must call validate_bundle_pre_hash_bounds");
    let hash_pos = verify_sig_body
        .find("cache_bundle_blake3(")
        .expect("verify_cache_bundle_signature must call cache_bundle_blake3");
    assert!(
        bounds_pos < hash_pos,
        "SHIFT-LEFT REGRESSION: verify_cache_bundle_signature must run validate_bundle_pre_hash_bounds strictly BEFORE cache_bundle_blake3 (LAT3-M1)"
    );

    // Invariant 5: operation.rs `classify_operation_pack_outcome` NEVER maps
    // `verify_ca_plane_output` errors to `DeterministicFailure` (must unconditionally return
    // `UnknownOutcome`).
    let classify_body = extract_braced_block_after(&op_prod, "fn classify_operation_pack_outcome(");
    let verify_out_match = extract_braced_block_after(classify_body, "match verify_ca_plane_output(");
    assert!(
        !verify_out_match.contains("DeterministicFailure"),
        "SHIFT-LEFT REGRESSION: classify_operation_pack_outcome must NEVER map verify_ca_plane_output errors to DeterministicFailure (LAT2-H2 / LAT-BAO-H3)"
    );
    assert!(
        verify_out_match.contains("OperationPackExecutionOutcome::UnknownOutcome("),
        "SHIFT-LEFT REGRESSION: classify_operation_pack_outcome must map verify_ca_plane_output errors to UnknownOutcome"
    );
    assert!(
        !verify_out_match.contains("side_effect")
            && !verify_out_match.contains("ReadOnly")
            && !verify_out_match.contains("Mutation"),
        "SHIFT-LEFT REGRESSION: verify_ca_plane_output error arm must UNCONDITIONALLY return UnknownOutcome regardless of side_effect class"
    );

    // Invariant 6: operation.rs calls `verify_ca_plane_inputs` inside `admit_and_verify_pack_node`
    // strictly BEFORE `dispatch.authorize(`.
    let admit_body = extract_braced_block_after(&op_prod, "fn admit_and_verify_pack_node(");
    assert!(
        admit_body.contains("verify_ca_plane_inputs("),
        "SHIFT-LEFT REGRESSION: admit_and_verify_pack_node must call verify_ca_plane_inputs (LAT-BAO-H3)"
    );
    assert!(
        !admit_body.contains("dispatch.authorize("),
        "SHIFT-LEFT REGRESSION: admit_and_verify_pack_node must not call dispatch.authorize("
    );

    let dispatch_pack_body = extract_braced_block_after(&op_prod, "async fn dispatch_operation_pack(");
    let admit_call_pos = dispatch_pack_body
        .find("admit_and_verify_pack_node(")
        .expect("dispatch_operation_pack must invoke admit_and_verify_pack_node");
    let mut authorize_positions = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = dispatch_pack_body[cursor..].find("dispatch.authorize(") {
        let abs = cursor + rel;
        authorize_positions.push(abs);
        cursor = abs + "dispatch.authorize(".len();
    }
    assert!(!authorize_positions.is_empty(), "dispatch_operation_pack must contain dispatch.authorize( calls");
    for auth_pos in authorize_positions {
        assert!(
            admit_call_pos < auth_pos,
            "SHIFT-LEFT REGRESSION: admit_and_verify_pack_node (containing verify_ca_plane_inputs) must run strictly BEFORE every dispatch.authorize( call"
        );
    }

    // Sanity check that our own test file obeys the repo hygiene rule (no embedded home paths).
    let this_test_path = manifest_dir.join("tests/test_ca_plane_oom_fuzz.rs");
    let this_test_src = fs::read_to_string(&this_test_path).expect("read test_ca_plane_oom_fuzz.rs");
    let forbidden_prefix = format!("/{}/", "home");
    assert!(
        !this_test_src.contains(&forbidden_prefix),
        "test_ca_plane_oom_fuzz.rs must not embed absolute home directory paths"
    );
    assert!(
        Path::new(&ca_plane_path).is_file() && Path::new(&operation_path).is_file(),
        "expected inspected source files to exist"
    );
}
