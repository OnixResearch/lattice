//! Integration tests for Track B (`src/pre_commit_mesh.rs`):
//! - Native Ed25519 + Aspen signed zero-trust proof attestations
//! - Pure-Rust 16 KiB Bao-tree chunked BLAKE3 outboards & verified byte-range slicing
//! - Failure Bao evidence capture (`0600` manifests + optional Mantle CA ingest)
//! - Live `aspen mantle-coord lease-pin` & `cas-share` / `cas-pull` verified roundtrip

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use lattice::pre_commit::compute_proof_attest_blake3;
use lattice::pre_commit_mesh::AspenOptions;
use lattice::pre_commit_mesh::BAO_CHUNK_BYTES;
use lattice::pre_commit_mesh::BAO_MANIFEST_SCHEMA;
use lattice::pre_commit_mesh::BaoChunkManifest;
use lattice::pre_commit_mesh::FAILURE_BAO_EVIDENCE_SCHEMA;
use lattice::pre_commit_mesh::LATTICE_MANTLE_FAILURE_INGEST_ENV;
use lattice::pre_commit_mesh::PRE_COMMIT_CAS_PULL_SCHEMA;
use lattice::pre_commit_mesh::PRE_COMMIT_CAS_SHARE_SCHEMA;
use lattice::pre_commit_mesh::PRE_COMMIT_SIGNATURE_ALG;
use lattice::pre_commit_mesh::PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA;
use lattice::pre_commit_mesh::PRE_COMMIT_SIGNED_PROOF_SCHEMA;
use lattice::pre_commit_mesh::PreCommitCasPullArgs;
use lattice::pre_commit_mesh::PreCommitCasShareArgs;
use lattice::pre_commit_mesh::compute_bao_manifest;
use lattice::pre_commit_mesh::load_existing_host_signing_pubkey;
use lattice::pre_commit_mesh::load_or_create_host_signing_key;
use lattice::pre_commit_mesh::pin_mantle_store_lease;
use lattice::pre_commit_mesh::pull_cas_bundle;
use lattice::pre_commit_mesh::run_cas_share_with_bundle;
use lattice::pre_commit_mesh::run_command_with_timeout;
use lattice::pre_commit_mesh::share_cas_bundle;
use lattice::pre_commit_mesh::sidecar_path_for;
use lattice::pre_commit_mesh::sign_proof_payload;
use lattice::pre_commit_mesh::sign_proof_payload_with_options;
use lattice::pre_commit_mesh::verify_bao_slice;
use lattice::pre_commit_mesh::verify_signed_proof_envelope;
use lattice::pre_commit_mesh::verify_signed_proof_envelope_with_options;
use lattice::pre_commit_mesh::write_bao_evidence_for_file;
use lattice::pre_commit_mesh::write_bao_evidence_for_file_with_env;
use tempfile::TempDir;

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn ed25519_sign_verify_roundtrip_tamper_and_trust_rejection() {
    let tmp = TempDir::new().expect("tempdir");
    let key_dir = tmp.path().join("keys");
    let key_path = key_dir.join("host.ed25519");

    // Atomic create + reload yields identical public key with 0700 dir / 0600 file.
    let (created_path, key1) = load_or_create_host_signing_key(Some(&key_path)).expect("create key");
    assert_eq!(created_path, key_path);
    #[cfg(unix)]
    {
        assert_eq!(file_mode(&key_dir), 0o700);
        assert_eq!(file_mode(&key_path), 0o600);
    }
    let (_, key2) = load_or_create_host_signing_key(Some(&key_path)).expect("reload key");
    assert_eq!(key1.public_key_hex(), key2.public_key_hex());

    let tree_oid = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let workflow_path = "workflows/pre-commit.ncl";
    let workflow_revision = "rev-v5-mesh-001";
    let passed_nodes = vec!["classify".to_owned(), "hygiene".to_owned(), "nickel_check".to_owned()];
    let proof_blake3 = compute_proof_attest_blake3(tree_oid, workflow_path, workflow_revision, &passed_nodes);

    let env = sign_proof_payload(
        tree_oid,
        workflow_path,
        workflow_revision,
        &passed_nodes,
        &proof_blake3,
        Some(&key_path),
        false,
        None,
    )
    .expect("sign proof");

    assert_eq!(env.schema, PRE_COMMIT_SIGNED_PROOF_SCHEMA);
    assert_eq!(env.signature_alg, PRE_COMMIT_SIGNATURE_ALG);
    assert_eq!(env.signer_pubkey_hex, key1.public_key_hex());
    assert_eq!(env.bao_root_blake3.len(), 64);
    assert_eq!(env.ed25519_signature_hex.len(), 128);
    assert!(env.aspen_signed_path.is_none());

    // Valid verification without allowlist and with matching allowlist.
    assert!(verify_signed_proof_envelope(&env, &[], false).expect("verify empty trust list"));
    assert!(
        verify_signed_proof_envelope(&env, std::slice::from_ref(&env.signer_pubkey_hex), false)
            .expect("verify trusted")
    );

    // Untrusted signer rejection (fail closed).
    let other_key_path = tmp.path().join("other.ed25519");
    let (_, other_key) = load_or_create_host_signing_key(Some(&other_key_path)).expect("other key");
    assert!(
        !verify_signed_proof_envelope(&env, &[other_key.public_key_hex()], false)
            .expect("untrusted signer returns false")
    );

    // Single-byte tamper in signature must fail closed.
    let mut tampered_sig = env.clone();
    let mut sig_bytes = hex::decode(&tampered_sig.ed25519_signature_hex).expect("hex decode");
    sig_bytes[0] ^= 0x01;
    tampered_sig.ed25519_signature_hex = hex::encode(sig_bytes);
    assert!(!verify_signed_proof_envelope(&tampered_sig, &[], false).expect("tampered sig"));

    // Single-byte tamper in tree_oid must fail closed.
    let mut tampered_tree = env.clone();
    tampered_tree.tree_oid = "4b825dc642cb6eb9a060e54bf8d69288fbee4905".to_owned();
    assert!(!verify_signed_proof_envelope(&tampered_tree, &[], false).expect("tampered tree_oid"));

    // Single-byte tamper in passed_nodes must fail closed.
    let mut tampered_nodes = env.clone();
    tampered_nodes.passed_nodes.push("forged_gate".to_owned());
    assert!(!verify_signed_proof_envelope(&tampered_nodes, &[], false).expect("tampered passed_nodes"));

    // Single-byte tamper in bao_root_blake3 must fail closed.
    let mut tampered_bao = env.clone();
    let mut bao_bytes = hex::decode(&tampered_bao.bao_root_blake3).expect("hex decode");
    bao_bytes[31] ^= 0x80;
    tampered_bao.bao_root_blake3 = hex::encode(bao_bytes);
    assert!(!verify_signed_proof_envelope(&tampered_bao, &[], false).expect("tampered bao root"));

    // Single-byte tamper in signed_at_epoch_secs must fail closed.
    let mut tampered_ts = env.clone();
    tampered_ts.signed_at_epoch_secs = tampered_ts.signed_at_epoch_secs.wrapping_add(1);
    assert!(!verify_signed_proof_envelope(&tampered_ts, &[], false).expect("tampered timestamp"));

    // Requesting Aspen verification when no Aspen receipt exists must fail closed.
    assert!(!verify_signed_proof_envelope(&env, &[], true).expect("missing aspen receipt fails closed"));
}

#[cfg(unix)]
#[test]
fn host_signing_key_refuses_symlinks_and_permissive_modes() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("tempdir");
    let real_key = tmp.path().join("real.ed25519");
    let _ = load_or_create_host_signing_key(Some(&real_key)).expect("create real key");
    let link_key = tmp.path().join("link.ed25519");
    symlink(&real_key, &link_key).expect("symlink");

    assert!(load_or_create_host_signing_key(Some(&link_key)).is_err());
    assert!(load_existing_host_signing_pubkey(Some(&link_key), None).is_err());

    // M2: 0644 key file must be rejected fail-closed!
    fs::set_permissions(&real_key, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    assert!(load_or_create_host_signing_key(Some(&real_key)).is_err(), "0644 signing key must fail closed");
    assert!(
        load_existing_host_signing_pubkey(Some(&real_key), None).is_err(),
        "read-only pubkey load must reject 0644 key"
    );

    // C1: read-only pubkey load must NEVER create a missing key!
    let missing_key = tmp.path().join("nonexistent-dir").join("host.ed25519");
    assert_eq!(
        load_existing_host_signing_pubkey(Some(&missing_key), None).expect("missing key returns Ok(None)"),
        None
    );
    assert!(!missing_key.exists(), "read-only pubkey lookup must not create key file");
}

#[test]
fn live_aspen_receipts_sign_and_verify_roundtrip() {
    if which::which("aspen").is_err() {
        eprintln!("skipping live_aspen_receipts_sign_and_verify_roundtrip: `aspen` not in PATH");
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    let key_path = tmp.path().join("aspen-host.ed25519");
    let aspen_out_dir = tmp.path().join("aspen-receipts");
    let explicit_aspen_opts = AspenOptions {
        key: Some("lattice-v5-explicit-test-key-01".to_owned()),
        ..AspenOptions::default()
    };

    let tree_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let workflow_path = "workflows/pre-commit.ncl";
    let workflow_revision = "rev-aspen-live-1";
    let passed_nodes = vec!["classify".to_owned(), "hygiene".to_owned()];
    let proof_blake3 = compute_proof_attest_blake3(tree_oid, workflow_path, workflow_revision, &passed_nodes);

    let env = sign_proof_payload_with_options(
        tree_oid,
        workflow_path,
        workflow_revision,
        &passed_nodes,
        &proof_blake3,
        Some(&key_path),
        true,
        Some(&aspen_out_dir),
        &explicit_aspen_opts,
        None,
    )
    .expect("sign with live aspen");

    let aspen_path = env.aspen_signed_path.as_deref().expect("aspen_signed_path populated when aspen is in PATH");
    assert!(Path::new(aspen_path).is_file());
    #[cfg(unix)]
    assert_eq!(file_mode(Path::new(aspen_path)), 0o600);

    // C4: Default AspenOptions (no explicit key/ledger and no LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY) MUST
    // fail closed!
    assert!(
        verify_signed_proof_envelope_with_options(
            &env,
            std::slice::from_ref(&env.signer_pubkey_hex),
            true,
            &AspenOptions::default(),
            None,
        )
        .is_err(),
        "default local-dev-key must be rejected unless explicitly configured or opted in"
    );

    // Full Ed25519 + Aspen verification with explicit key passes via --subject-ref!
    assert!(
        verify_signed_proof_envelope_with_options(
            &env,
            std::slice::from_ref(&env.signer_pubkey_hex),
            true,
            &explicit_aspen_opts,
            None,
        )
        .expect("live aspen verify")
    );

    // Wrong Aspen key must fail closed!
    let wrong_key_opts = AspenOptions {
        key: Some("wrong-aspen-key".to_owned()),
        ..AspenOptions::default()
    };
    assert!(
        !verify_signed_proof_envelope_with_options(
            &env,
            std::slice::from_ref(&env.signer_pubkey_hex),
            true,
            &wrong_key_opts,
            None,
        )
        .expect("wrong aspen key returns false")
    );

    // Substituting a valid Aspen receipt from a different proof must fail closed via --subject-ref.
    let other_tree = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let other_proof = compute_proof_attest_blake3(other_tree, workflow_path, workflow_revision, &passed_nodes);
    let other_env = sign_proof_payload_with_options(
        other_tree,
        workflow_path,
        workflow_revision,
        &passed_nodes,
        &other_proof,
        Some(&key_path),
        true,
        Some(&aspen_out_dir),
        &explicit_aspen_opts,
        None,
    )
    .expect("sign second proof with live aspen");
    let mut substituted = env.clone();
    substituted.aspen_signed_path = other_env.aspen_signed_path.clone();
    assert!(
        !verify_signed_proof_envelope_with_options(&substituted, &[], true, &explicit_aspen_opts, None)
            .expect("substituted aspen receipt must fail closed")
    );

    // Tampering a single byte inside the Aspen signed receipt file must fail closed.
    let mut raw_signed = fs::read(aspen_path).expect("read aspen signed file");
    let last = raw_signed.len().saturating_sub(2);
    raw_signed[last] ^= 0x01;
    fs::write(aspen_path, &raw_signed).expect("write tampered aspen file");
    assert!(
        !verify_signed_proof_envelope_with_options(&env, &[], true, &explicit_aspen_opts, None)
            .expect("tampered aspen file fails closed")
    );
}

#[test]
fn live_aspen_mantle_coord_lease_pin_in_tempdir() {
    if which::which("aspen").is_err() {
        eprintln!("skipping live_aspen_mantle_coord_lease_pin_in_tempdir: `aspen` not in PATH");
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("aspen-state");
    let store_path = "/mantle/store/z28bd6098y6yk9fxr1xsdqpfbv898xma-lattice-cas-bundle.json";
    let now_ms = 1_750_000_000_000u64;
    let ttl_ms = 86_400_000u64;

    let pinned = pin_mantle_store_lease(&state_root, "lattice-v5-test-lease", "test-host", store_path, now_ms, ttl_ms)
        .expect("live aspen lease-pin");

    assert_eq!(pinned.lease_id, "lattice-v5-test-lease");
    assert_eq!(pinned.store_path, store_path);
    assert_eq!(pinned.created_at_ms, now_ms);
    assert_eq!(pinned.expires_at_ms, now_ms + ttl_ms);
    assert!(Path::new(&pinned.lease_file_path).is_file());

    let lease_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&pinned.lease_file_path).expect("read lease json"))
            .expect("parse lease json");
    assert_eq!(lease_json["lease_id"], "lattice-v5-test-lease");
    assert_eq!(lease_json["pinned_store_paths"][0], store_path);
}

#[test]
fn bao_16k_chunked_manifest_slice_verification_and_single_bit_rejection() {
    // 5 chunks (4 full 16 KiB chunks + 1 partial 513-byte tail chunk -> tests odd leaf promotion).
    let total_len = BAO_CHUNK_BYTES * 4 + 513;
    let data: Vec<u8> = (0..total_len).map(|i| ((i.wrapping_mul(131) ^ (i >> 7)) & 0xff) as u8).collect();

    let manifest = compute_bao_manifest(&data);
    assert_eq!(manifest.schema, BAO_MANIFEST_SCHEMA);
    assert_eq!(manifest.total_bytes, total_len as u64);
    assert_eq!(manifest.chunk_bytes, BAO_CHUNK_BYTES);
    assert_eq!(manifest.chunk_hashes.len(), 5);
    assert_eq!(manifest.root_blake3.len(), 64);

    // Full payload slice verifies.
    verify_bao_slice(&manifest, 0, &data).expect("full payload verifies");

    // Individual chunk slices verify across every chunk boundary.
    for chunk_idx in 0..5 {
        let offset = chunk_idx * BAO_CHUNK_BYTES;
        let end = (offset + BAO_CHUNK_BYTES).min(data.len());
        verify_bao_slice(&manifest, offset as u64, &data[offset..end]).expect("single chunk verifies");
    }

    // Multi-chunk middle slice verifies.
    verify_bao_slice(&manifest, BAO_CHUNK_BYTES as u64, &data[BAO_CHUNK_BYTES..BAO_CHUNK_BYTES * 3])
        .expect("multi-chunk range verifies");

    // Flipping ANY single bit in a chunk slice must fail closed.
    let mut corrupted_chunk = data[BAO_CHUNK_BYTES * 2..BAO_CHUNK_BYTES * 3].to_vec();
    corrupted_chunk[4096] ^= 0x04;
    assert!(verify_bao_slice(&manifest, (BAO_CHUNK_BYTES * 2) as u64, &corrupted_chunk).is_err());

    // Flipping a single bit in the final partial tail chunk must fail closed.
    let mut corrupted_tail = data[BAO_CHUNK_BYTES * 4..].to_vec();
    corrupted_tail[512] ^= 0x01;
    assert!(verify_bao_slice(&manifest, (BAO_CHUNK_BYTES * 4) as u64, &corrupted_tail).is_err());

    // Tampering one chunk hash in the manifest without matching root must fail closed.
    let mut tampered_manifest = manifest.clone();
    tampered_manifest.chunk_hashes[1] = "f".repeat(64);
    assert!(verify_bao_slice(&tampered_manifest, 0, &data[..BAO_CHUNK_BYTES]).is_err());

    // Non-aligned offset or non-EOF partial slice must fail closed.
    assert!(verify_bao_slice(&manifest, 512, &data[512..512 + BAO_CHUNK_BYTES]).is_err());
    assert!(verify_bao_slice(&manifest, 0, &data[..1024]).is_err());
}

#[test]
fn failure_bao_evidence_writes_0600_manifest_and_verifies_preview_slice() {
    let tmp = TempDir::new().expect("tempdir");
    let store_dir = tmp.path().join("store");
    let log_path = tmp.path().join("failed-node.log");
    let log_bytes: Vec<u8> = (0..(BAO_CHUNK_BYTES * 2 + 250)).map(|i| b'a' + (i % 26) as u8).collect();
    fs::write(&log_path, &log_bytes).expect("write log");

    let evidence = write_bao_evidence_for_file(&store_dir, &log_path, BAO_CHUNK_BYTES).expect("write bao evidence");

    assert_eq!(evidence.schema, FAILURE_BAO_EVIDENCE_SCHEMA);
    assert_eq!(evidence.total_bytes, log_bytes.len() as u64);
    assert_eq!(evidence.bao_chunk_count, 3);
    assert_eq!(evidence.preview_slice_range, format!("0:{BAO_CHUNK_BYTES}"));

    let manifest_path = Path::new(&evidence.manifest_path);
    assert!(manifest_path.is_file());
    #[cfg(unix)]
    assert_eq!(file_mode(manifest_path), 0o600);

    let manifest: BaoChunkManifest =
        serde_json::from_str(&fs::read_to_string(manifest_path).expect("read manifest")).expect("parse manifest");
    assert_eq!(manifest.root_blake3, evidence.bao_root_blake3);
    verify_bao_slice(&manifest, 0, &log_bytes[..BAO_CHUNK_BYTES]).expect("preview chunk verifies");

    // H5: Failure evidence Mantle CA ingest is OPT-IN (default OFF so normal local failures never spawn
    // mantle).
    assert!(
        evidence.mantle_store_path.is_none(),
        "default failure Bao evidence must NOT invoke mantle without LATTICE_MANTLE_FAILURE_INGEST=1"
    );
    assert_eq!(evidence.content_blake3, blake3::hash(&log_bytes).to_hex().to_string());

    // Opt-in via LATTICE_MANTLE_FAILURE_INGEST=1 in caller_env populates mantle_store_path when mantle
    // is in PATH.
    if which::which("mantle").is_ok() {
        let mut opt_in_env = BTreeMap::new();
        if let Ok(path) = std::env::var("PATH") {
            opt_in_env.insert("PATH".to_owned(), path);
        }
        opt_in_env.insert(LATTICE_MANTLE_FAILURE_INGEST_ENV.to_owned(), "1".to_owned());
        let opted = write_bao_evidence_for_file_with_env(&store_dir, &log_path, BAO_CHUNK_BYTES, Some(&opt_in_env))
            .expect("opt-in mantle ingest");
        let store_path = opted
            .mantle_store_path
            .as_deref()
            .expect("mantle_store_path populated when LATTICE_MANTLE_FAILURE_INGEST=1");
        assert!(store_path.starts_with("/mantle/store/"));
    }
}

#[test]
fn cas_share_no_serve_sign_and_cas_pull_require_signed_roundtrip_and_tamper_rejection() {
    let tmp = TempDir::new().expect("tempdir");
    let cas_dir = tmp.path().join("shared-cas");
    let key_path = tmp.path().join("mesh-signer.ed25519");
    let bundle_path = tmp.path().join("exported-cas-bundle.json");

    // Multi-chunk deterministic bundle payload (> 16 KiB to exercise multi-chunk Bao verification).
    let filler = "x".repeat(BAO_CHUNK_BYTES + 2048);
    let bundle_json = serde_json::json!({
        "schema": "lattice.pre-commit-cas-bundle.v1",
        "bundle_blake3": "0".repeat(64),
        "nodes": [{ "key": "a".repeat(64), "filler": filler }],
        "receipts": []
    });
    fs::write(&bundle_path, serde_json::to_vec_pretty(&bundle_json).expect("serialize bundle")).expect("write bundle");

    let has_mantle = which::which("mantle").is_ok();
    let has_aspen = which::which("aspen").is_ok();

    let share_args = PreCommitCasShareArgs {
        bundle: Some(bundle_path.clone()),
        out: None,
        cas_dir: Some(cas_dir.clone()),
        no_serve: true,
        serve_secs: None,
        mantle_store: has_mantle,
        lease_pin: has_mantle && has_aspen,
        ttl_secs: 3600,
        sign: true,
        aspen_sign: false,
        aspen_key: None,
        aspen_trust_root: None,
        aspen_signer: None,
        key: Some(key_path.clone()),
        json: true,
    };

    let report = share_cas_bundle(&share_args, &bundle_path).expect("share_cas_bundle");
    assert_eq!(report.schema, PRE_COMMIT_CAS_SHARE_SCHEMA);
    assert!(report.signed);
    assert!(report.iroh_ticket.is_none());
    assert_eq!(report.bao_chunk_count, 2);
    assert_eq!(report.content_blake3.len(), 64);
    let signer_pubkey = report.signer_pubkey_hex.clone().expect("signer pubkey present");
    if has_mantle {
        assert!(report.mantle_store_path.as_deref().is_some_and(|p| p.starts_with("/mantle/store/")));
    }
    if has_mantle && has_aspen {
        assert!(report.aspen_lease_id.as_deref().is_some_and(|id| id.starts_with("lattice-cas-")));
    }

    // C3: Verify shared bundle is self-contained (`lattice.pre-commit-signed-cas-bundle.v1`).
    let wrapped_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&bundle_path).expect("read signed bundle")).expect("parse wrapper");
    assert_eq!(wrapped_json["schema"], PRE_COMMIT_SIGNED_CAS_BUNDLE_SCHEMA);

    // Copy ONLY the signed bundle file to a fresh path with ZERO sidecars!
    let standalone_copy = tmp.path().join("standalone-no-sidecar.json");
    fs::copy(&bundle_path, &standalone_copy).expect("copy signed bundle");
    let standalone_out = tmp.path().join("standalone-pulled.json");
    let standalone_pull = PreCommitCasPullArgs {
        source: standalone_copy.display().to_string(),
        out: Some(standalone_out.clone()),
        cas_dir: Some(cas_dir.clone()),
        range: None,
        require_signed: true,
        trusted_pubkey: vec![signer_pubkey.clone()],
        // H6: also verify --expected-bao-root accepts standard content_blake3!
        expected_bao_root: Some(report.content_blake3.clone()),
        verify_aspen: false,
        aspen_key: None,
        aspen_key_ledger: None,
        aspen_trust_root: None,
        aspen_signer: None,
        json: true,
    };
    let (standalone_verified_path, standalone_ver) =
        pull_cas_bundle(&standalone_pull).expect("self-contained signed bundle without sidecar passes");
    assert_eq!(standalone_verified_path, standalone_out);
    assert!(standalone_ver.signed);
    assert!(standalone_ver.signature_verified);
    assert!(standalone_ver.bao_verified);
    assert_eq!(standalone_ver.signer_pubkey_hex.as_deref(), Some(signer_pubkey.as_str()));

    // Verify CLI wrapper returns exit code 0 cleanly (idempotent re-sign).
    assert_eq!(run_cas_share_with_bundle(&share_args, &bundle_path).expect("cli wrapper"), 0);
    // Re-read report bao root after idempotent re-sign (signed_at_epoch_secs may tick).
    let report = share_cas_bundle(&share_args, &bundle_path).expect("re-share");

    // Pull locally with --require-signed + --trusted-pubkey + --expected-bao-root (Bao root).
    let pulled_out = tmp.path().join("pulled-bundle.json");
    let pull_args = PreCommitCasPullArgs {
        source: bundle_path.display().to_string(),
        out: Some(pulled_out.clone()),
        cas_dir: Some(cas_dir.clone()),
        range: None,
        require_signed: true,
        trusted_pubkey: vec![signer_pubkey.clone()],
        expected_bao_root: Some(report.bao_root_blake3.clone()),
        verify_aspen: false,
        aspen_key: None,
        aspen_key_ledger: None,
        aspen_trust_root: None,
        aspen_signer: None,
        json: true,
    };
    let (verified_path, verification) = pull_cas_bundle(&pull_args).expect("verified signed cas-pull");
    assert_eq!(verified_path, pulled_out);
    assert_eq!(verification.schema, PRE_COMMIT_CAS_PULL_SCHEMA);
    assert!(!verification.fetched_via_iroh);
    assert!(verification.bao_verified);
    assert!(verification.signed);
    assert!(verification.signature_verified);
    assert_eq!(verification.signer_pubkey_hex.as_deref(), Some(signer_pubkey.as_str()));
    assert_eq!(verification.bao_root_blake3, report.bao_root_blake3);

    // H7: Local --range pull slices cleanly, verifies against .bao.json sidecar, and rejects 0:0!
    let range_out = tmp.path().join("range-slice.bin");
    let range_pull = PreCommitCasPullArgs {
        source: bundle_path.display().to_string(),
        out: Some(range_out.clone()),
        cas_dir: Some(cas_dir.clone()),
        range: Some(format!("0:{BAO_CHUNK_BYTES}")),
        require_signed: false,
        trusted_pubkey: vec![],
        expected_bao_root: Some(report.bao_root_blake3.clone()),
        verify_aspen: false,
        aspen_key: None,
        aspen_key_ledger: None,
        aspen_trust_root: None,
        aspen_signer: None,
        json: true,
    };
    let (slice_path, slice_ver) = pull_cas_bundle(&range_pull).expect("local range pull");
    assert_eq!(slice_path, range_out);
    assert_eq!(slice_ver.total_bytes, BAO_CHUNK_BYTES as u64);
    assert_eq!(fs::read(&range_out).expect("read slice").len(), BAO_CHUNK_BYTES);
    assert!(slice_ver.bao_verified);

    let mut zero_len_pull = range_pull.clone();
    zero_len_pull.range = Some("0:0".to_owned());
    assert!(pull_cas_bundle(&zero_len_pull).is_err(), "0:0 range must be rejected");

    // H7: Honest bao_verified = false for unverified local pull (no sidecar, no expected root, no
    // signature).
    let raw_unsigned = tmp.path().join("raw-unsigned.json");
    fs::write(&raw_unsigned, b"{\"schema\":\"unsigned\"}").expect("write unsigned");
    let unverified_pull = PreCommitCasPullArgs {
        source: raw_unsigned.display().to_string(),
        out: None,
        cas_dir: Some(cas_dir.clone()),
        range: None,
        require_signed: false,
        trusted_pubkey: vec![],
        expected_bao_root: None,
        verify_aspen: false,
        aspen_key: None,
        aspen_key_ledger: None,
        aspen_trust_root: None,
        aspen_signer: None,
        json: false,
    };
    let (_, unverified_meta) = pull_cas_bundle(&unverified_pull).expect("unverified local pull");
    assert!(
        !unverified_meta.bao_verified,
        "bao_verified must be false when no external root/sidecar/signature/Iroh verification occurred"
    );

    // Untrusted pubkey must fail closed.
    let mut untrusted_pull = pull_args.clone();
    untrusted_pull.trusted_pubkey = vec!["1".repeat(64)];
    assert!(pull_cas_bundle(&untrusted_pull).is_err());

    // Wrong expected Bao root must fail closed.
    let mut wrong_root_pull = pull_args.clone();
    wrong_root_pull.expected_bao_root = Some("2".repeat(64));
    assert!(pull_cas_bundle(&wrong_root_pull).is_err());

    // Missing signature with --require-signed must fail closed.
    let unsigned_pull = PreCommitCasPullArgs {
        source: raw_unsigned.display().to_string(),
        out: None,
        cas_dir: Some(cas_dir.clone()),
        range: None,
        require_signed: true,
        trusted_pubkey: vec![],
        expected_bao_root: None,
        verify_aspen: false,
        aspen_key: None,
        aspen_key_ledger: None,
        aspen_trust_root: None,
        aspen_signer: None,
        json: false,
    };
    assert!(pull_cas_bundle(&unsigned_pull).is_err());

    // Tampering a single byte of the signed bundle must fail closed!
    let mut raw_bundle = fs::read(&bundle_path).expect("read bundle");
    raw_bundle[5] ^= 0x01;
    fs::write(&bundle_path, &raw_bundle).expect("write tampered bundle");
    let mut tampered_pull = pull_args.clone();
    tampered_pull.expected_bao_root = None;
    tampered_pull.out = None;
    assert!(pull_cas_bundle(&tampered_pull).is_err());

    // Even deleting the Bao sidecar, the embedded Ed25519 signature still catches the tamper!
    let _ = fs::remove_file(sidecar_path_for(&bundle_path, "bao.json"));
    assert!(pull_cas_bundle(&tampered_pull).is_err());
}

#[test]
fn run_command_with_timeout_kills_hung_subprocess() {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "sleep 30"]);
    let started = std::time::Instant::now();
    let res = run_command_with_timeout(&mut cmd, Duration::from_millis(200));
    assert!(res.is_err(), "hung command must time out and return Err");
    assert!(started.elapsed() < Duration::from_secs(5), "timed-out subprocess must be killed promptly");
}

#[test]
fn v2_receipt_signature_binds_all_security_critical_fields() {
    use lattice::pre_commit_mesh::SignedReceiptInput;
    use lattice::pre_commit_mesh::sign_receipt_ed25519;
    use lattice::pre_commit_mesh::verify_signed_receipt_payload;

    let tmp = TempDir::new().expect("tempdir");
    let key_path = tmp.path().join("v2-receipt.ed25519");
    let tree_oid = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let workflow_path = "workflows/pre-commit.ncl";
    let workflow_revision = "rev-v2-full-fields";
    let passed = vec!["gate_a".to_owned(), "gate_b".to_owned()];
    let skipped = vec!["opt_c".to_owned()];
    let proof_blake3 = compute_proof_attest_blake3(tree_oid, workflow_path, workflow_revision, &passed);
    let ts = 1_750_000_123u64;

    let base = SignedReceiptInput {
        tree_oid,
        workflow_path,
        workflow_revision,
        succeeded: true,
        strict: true,
        run_sim: true,
        worktree_clean: true,
        passed_nodes: &passed,
        skipped_nodes: &skipped,
        timestamp_epoch_secs: ts,
        proof_blake3: &proof_blake3,
        signed_at_epoch_secs: ts,
    };

    // Refuses to sign non-strict / --no-sim / dirty / failed receipts.
    let mut non_strict = base;
    non_strict.strict = false;
    assert!(sign_receipt_ed25519(&non_strict, Some(&key_path), None).is_err());

    let mut no_sim = base;
    no_sim.run_sim = false;
    assert!(sign_receipt_ed25519(&no_sim, Some(&key_path), None).is_err());

    let mut dirty = base;
    dirty.worktree_clean = false;
    assert!(sign_receipt_ed25519(&dirty, Some(&key_path), None).is_err());

    let mut failed = base;
    failed.succeeded = false;
    assert!(sign_receipt_ed25519(&failed, Some(&key_path), None).is_err());

    // Valid signing & verification.
    let (sig, _) = sign_receipt_ed25519(&base, Some(&key_path), None).expect("sign v2 receipt");
    let trust = [sig.signer_pubkey_hex.clone()];
    let aspen_opts = AspenOptions::default();
    assert!(
        verify_signed_receipt_payload(
            &base,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .expect("verify base")
    );

    // Tampering ANY single security-critical field must fail cryptographic verification!
    let mut t_ts = base;
    t_ts.timestamp_epoch_secs = ts + 1;
    assert!(
        !verify_signed_receipt_payload(
            &t_ts,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .unwrap()
    );

    let mut t_strict = base;
    t_strict.strict = false;
    assert!(
        !verify_signed_receipt_payload(
            &t_strict,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .unwrap()
    );

    let mut t_sim = base;
    t_sim.run_sim = false;
    assert!(
        !verify_signed_receipt_payload(
            &t_sim,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .unwrap()
    );

    let mut t_clean = base;
    t_clean.worktree_clean = false;
    assert!(
        !verify_signed_receipt_payload(
            &t_clean,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .unwrap()
    );

    let mut t_succ = base;
    t_succ.succeeded = false;
    assert!(
        !verify_signed_receipt_payload(
            &t_succ,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .unwrap()
    );

    let alt_skipped = vec!["opt_c".to_owned(), "extra_skip".to_owned()];
    let mut t_skip = base;
    t_skip.skipped_nodes = &alt_skipped;
    assert!(
        !verify_signed_receipt_payload(
            &t_skip,
            &sig.signature_alg,
            &sig.signer_pubkey_hex,
            &sig.ed25519_signature_hex,
            &sig.bao_root_blake3,
            None,
            &trust,
            false,
            &aspen_opts,
            None,
        )
        .unwrap()
    );
}
