//! Wave 48 Trust Bridge integration tests:
//! - Pillar #5a: Valence proof-cache short-circuit (single-file JSON + O(1) sharded dir),
//!   signed receipt + lineage bundle emission, fail-closed handling, and live `valence` CLI interop.
//! - Pillar #5b: Noble `.nssa`/`.npkg` gate adapter with strict TCB non-fabrication and live
//!   `noble` CLI (or mock binary fallback) tests.
//! - Pillar #6: Closed-loop failed-run incident exporter (`mneme` + `sim`), real redb `Store`
//!   persistence extraction, and live `kiln-fleet mneme-record-incident --from-chaoscontrol` check.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use lattice::engine::RunId;
use lattice::engine::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::store::RunDetailRecord;
use lattice::store::RunNodeDetail;
use lattice::store::RunNodeDetailStatus;
use lattice::store::RunOwner;
use lattice::store::RunRecord;
use lattice::store::Store;
use lattice::trust_bridge::FailedRunFacts;
use lattice::trust_bridge::GATE_RECEIPT_BUNDLE_SCHEMA;
use lattice::trust_bridge::GateReceiptInput;
use lattice::trust_bridge::LINEAGE_GRAPH_SCHEMA;
use lattice::trust_bridge::LineageTargetKind;
use lattice::trust_bridge::MacSigningKey;
use lattice::trust_bridge::NOBLE_GATE_SCHEMA;
use lattice::trust_bridge::NobleGateRequest;
use lattice::trust_bridge::RUN_INCIDENT_SCHEMA;
use lattice::trust_bridge::SimRegressionFixture;
use lattice::trust_bridge::VALENCE_GATE_SCHEMA;
use lattice::trust_bridge::ValenceGateQuery;
use lattice::trust_bridge::ValenceShortCircuitDecision;
use lattice::trust_bridge::ValenceStoreLayout;
use lattice::trust_bridge::ValenceVerdict;
use lattice::trust_bridge::ValenceVerificationCache;
use lattice::trust_bridge::ValenceVerificationReceipt;
use lattice::trust_bridge::build_run_incident_export;
use lattice::trust_bridge::check_valence_short_circuit;
use lattice::trust_bridge::compute_valence_key_hash;
use lattice::trust_bridge::emit_gate_receipt_bundle;
use lattice::trust_bridge::evaluate_noble_gate;
use lattice::trust_bridge::export_incident_from_store_run;
use lattice::trust_bridge::is_canonical_blake3_hex;
use lattice::trust_bridge::lookup_valence_receipts_by_fn;
use lattice::trust_bridge::write_receipt_to_store;

fn hex64(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn find_tool_bin(name: &str) -> Option<PathBuf> {
    if let Ok(home) = std::env::var("HOME") {
        let local = PathBuf::from(home).join(".local/bin").join(name);
        if local.is_file() {
            return Some(local);
        }
    }
    which::which(name).ok()
}

const VALID_NSSA_SOURCE: &str = "\
@pre readable_const 0 8
fn renamed_fill(buf.u8 %a, buf.u8 %b, %n: i64, %v: i64) -> i64 {
  %m = const 255
  %masked = i64.and %v, %m
  for %k in 0..%n {
    buf.store.u8 %b, %k, %masked
  }
  ret %n
}
";

#[test]
fn valence_key_hash_and_single_plus_sharded_store_compat() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fn_hash = hex64('a');
    let contract_hash = hex64('b');
    let policy_hash = hex64('c');
    let proof_hash = hex64('d');

    let expected_key =
        compute_valence_key_hash(&fn_hash, &contract_hash, &policy_hash, "lean4_proof")
            .expect("compute key hash");
    assert_eq!(
        expected_key,
        "9e018c64cc47309a82b5a8c93921cca1e412c7a076be9d909270abdd4ae21c13"
    );

    let query = ValenceGateQuery {
        canonical_fn_blake3: fn_hash.clone(),
        contract_hash: contract_hash.clone(),
        policy_hash: policy_hash.clone(),
        verifier_kind: "lean4_proof".to_owned(),
    };

    if let Some(valence_bin) = find_tool_bin("valence") {
        // 1. Record into single-file JSON via real `valence proof-cache record`
        let single_path = tmp.path().join("single-cache.json");
        let out = Command::new(&valence_bin)
            .args([
                "proof-cache",
                "record",
                "--store",
                single_path.to_str().expect("utf8 path"),
                "--fn-hash",
                &fn_hash,
                "--contract-hash",
                &contract_hash,
                "--policy-hash",
                &policy_hash,
                "--kind",
                "lean4_proof",
                "--verdict",
                "verified",
                "--verifier-version",
                "4.12.0",
                "--proof-hash",
                &proof_hash,
                "--repo",
                "OnixResearch/lattice",
                "--json",
            ])
            .output()
            .expect("invoke valence proof-cache record");
        assert!(
            out.status.success(),
            "valence record single failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let recorded: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("parse valence JSON");
        assert_eq!(recorded["key_hash"], expected_key);

        let single_outcome =
            check_valence_short_circuit(&single_path, &query).expect("check single-file store");
        assert_eq!(single_outcome.schema, VALENCE_GATE_SCHEMA);
        assert!(single_outcome.is_hit());
        assert!(!single_outcome.is_refuted());
        assert_eq!(single_outcome.key_hash, expected_key);
        match single_outcome.decision {
            ValenceShortCircuitDecision::Hit {
                key_hash,
                verdict,
                provenance_badge,
                observed_repos,
            } => {
                assert_eq!(key_hash, expected_key);
                assert_eq!(verdict, "verified");
                assert_eq!(provenance_badge, "✓ Lean 4 proved");
                assert!(observed_repos.contains("OnixResearch/lattice"));
            }
            ValenceShortCircuitDecision::Miss { .. } => panic!("expected Hit on single-file store"),
        }

        // 2. Record into O(1) sharded store via real `valence proof-cache record --sharded`
        let sharded_dir = tmp.path().join("sharded-cache");
        let out_sharded = Command::new(&valence_bin)
            .args([
                "proof-cache",
                "record",
                "--store",
                sharded_dir.to_str().expect("utf8 path"),
                "--sharded",
                "--fn-hash",
                &fn_hash,
                "--contract-hash",
                &contract_hash,
                "--policy-hash",
                &policy_hash,
                "--kind",
                "lean4_proof",
                "--verdict",
                "verified",
                "--verifier-version",
                "4.12.0",
                "--proof-hash",
                &proof_hash,
                "--repo",
                "OnixResearch/lattice",
                "--json",
            ])
            .output()
            .expect("invoke valence proof-cache record --sharded");
        assert!(
            out_sharded.status.success(),
            "valence record sharded failed: {}",
            String::from_utf8_lossy(&out_sharded.stderr)
        );

        // Verify shard files exist in Valence's exact O(1) layout
        let key_shard = sharded_dir
            .join(&expected_key[..2])
            .join(format!("{expected_key}.json"));
        let by_fn_shard = sharded_dir
            .join("by-fn")
            .join(&fn_hash[..2])
            .join(format!("{fn_hash}.json"));
        assert!(key_shard.is_file(), "expected key shard at {}", key_shard.display());
        assert!(by_fn_shard.is_file(), "expected by-fn shard at {}", by_fn_shard.display());

        let sharded_outcome =
            check_valence_short_circuit(&sharded_dir, &query).expect("check sharded store");
        assert!(sharded_outcome.is_hit());
        assert_eq!(sharded_outcome.key_hash, expected_key);

        let by_fn = lookup_valence_receipts_by_fn(&sharded_dir, &fn_hash).expect("by-fn lookup");
        assert_eq!(by_fn.len(), 1);
        assert_eq!(by_fn[0].key_hash, expected_key);

        // 3. Reverse direction: write a receipt from Lattice into a fresh sharded store and
        //    verify `valence proof-cache lookup --sharded` reads it back as a hit!
        let lattice_sharded = tmp.path().join("lattice-written-sharded");
        let bundle = emit_gate_receipt_bundle(&GateReceiptInput {
            workflow_id: "fleet-verify".to_owned(),
            workflow_revision: hex64('7'),
            canonical_fn_blake3: fn_hash.clone(),
            contract_hash: contract_hash.clone(),
            policy_hash: policy_hash.clone(),
            verifier_kind: "lean4_proof".to_owned(),
            verifier_version: "4.12.0".to_owned(),
            verdict: ValenceVerdict::Verified,
            proof_artifact_hash: Some(proof_hash.clone()),
            provenance_badge: None,
            observed_repos: BTreeSet::from(["OnixResearch/lattice".to_owned()]),
            target_node_kind: LineageTargetKind::FormalProof,
            target_node_id: None,
            source_path: None,
            mac_signing_key: None,
        })
        .expect("emit bundle");
        let changed =
            write_receipt_to_store(&lattice_sharded, &bundle.receipt, ValenceStoreLayout::ShardedDir)
                .expect("write sharded");
        assert!(changed);

        let lookup_out = Command::new(&valence_bin)
            .args([
                "proof-cache",
                "lookup",
                "--store",
                lattice_sharded.to_str().expect("utf8 path"),
                "--sharded",
                "--fn-hash",
                &fn_hash,
                "--contract-hash",
                &contract_hash,
                "--policy-hash",
                &policy_hash,
                "--kind",
                "lean4_proof",
                "--json",
            ])
            .output()
            .expect("invoke valence proof-cache lookup --sharded");
        assert!(
            lookup_out.status.success(),
            "valence lookup of Lattice-written sharded store failed: {}",
            String::from_utf8_lossy(&lookup_out.stderr)
        );
        let lookup_json: serde_json::Value =
            serde_json::from_slice(&lookup_out.stdout).expect("parse lookup JSON");
        assert_eq!(lookup_json["hit"], true);
        assert_eq!(lookup_json["key_hash"], expected_key);
    } else {
        // Fallback when `valence` binary is absent: verify single-file + sharded round-trip directly.
        let bundle = emit_gate_receipt_bundle(&GateReceiptInput {
            workflow_id: "fleet-verify".to_owned(),
            workflow_revision: hex64('7'),
            canonical_fn_blake3: fn_hash.clone(),
            contract_hash,
            policy_hash,
            verifier_kind: "lean4_proof".to_owned(),
            verifier_version: "4.12.0".to_owned(),
            verdict: ValenceVerdict::Verified,
            proof_artifact_hash: Some(proof_hash),
            provenance_badge: None,
            observed_repos: BTreeSet::from(["OnixResearch/lattice".to_owned()]),
            target_node_kind: LineageTargetKind::FormalProof,
            target_node_id: None,
            source_path: None,
            mac_signing_key: None,
        })
        .expect("emit bundle");

        let single_path = tmp.path().join("single.json");
        assert!(write_receipt_to_store(&single_path, &bundle.receipt, ValenceStoreLayout::SingleFile).expect("write single"));
        assert!(check_valence_short_circuit(&single_path, &query).expect("check single").is_hit());

        let sharded_dir = tmp.path().join("sharded");
        assert!(write_receipt_to_store(&sharded_dir, &bundle.receipt, ValenceStoreLayout::ShardedDir).expect("write sharded"));
        assert!(check_valence_short_circuit(&sharded_dir, &query).expect("check sharded").is_hit());
    }
}

#[test]
fn valence_short_circuit_fails_closed_on_refuted_unknown_malformed_and_tampered() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fn_hash = hex64('1');
    let contract_hash = hex64('2');
    let policy_hash = hex64('3');

    let query = ValenceGateQuery {
        canonical_fn_blake3: fn_hash.clone(),
        contract_hash: contract_hash.clone(),
        policy_hash: policy_hash.clone(),
        verifier_kind: "kani_harness".to_owned(),
    };

    // Missing store -> benign Miss { refuted: false }
    let missing = check_valence_short_circuit(&tmp.path().join("does-not-exist.json"), &query)
        .expect("missing store returns miss");
    assert!(!missing.is_hit());
    assert!(!missing.is_refuted());

    // Malformed query digest -> Err fail-closed
    let bad_query = ValenceGateQuery {
        canonical_fn_blake3: hex64('A'),
        contract_hash: contract_hash.clone(),
        policy_hash: policy_hash.clone(),
        verifier_kind: "kani_harness".to_owned(),
    };
    assert!(check_valence_short_circuit(&tmp.path().join("any.json"), &bad_query).is_err());

    // Unknown verdict -> Miss { refuted: false }
    let unknown_bundle = emit_gate_receipt_bundle(&GateReceiptInput {
        workflow_id: "wf-kani".to_owned(),
        workflow_revision: hex64('9'),
        canonical_fn_blake3: fn_hash.clone(),
        contract_hash: contract_hash.clone(),
        policy_hash: policy_hash.clone(),
        verifier_kind: "kani_harness".to_owned(),
        verifier_version: "0.56.0".to_owned(),
        verdict: ValenceVerdict::Unknown,
        proof_artifact_hash: None,
        provenance_badge: None,
        observed_repos: BTreeSet::from(["OnixResearch/lattice".to_owned()]),
        target_node_kind: LineageTargetKind::Artifact,
        target_node_id: None,
        source_path: None,
        mac_signing_key: None,
    })
    .expect("emit unknown");

    let store_path = tmp.path().join("cache.json");
    assert!(write_receipt_to_store(&store_path, &unknown_bundle.receipt, ValenceStoreLayout::Auto).expect("write unknown"));
    let unknown_outcome = check_valence_short_circuit(&store_path, &query).expect("check unknown");
    assert!(!unknown_outcome.is_hit());
    assert!(!unknown_outcome.is_refuted());

    // Refuted verdict -> Miss { refuted: true } and dominates Verified under merge!
    let refuted_bundle = emit_gate_receipt_bundle(&GateReceiptInput {
        workflow_id: "wf-kani".to_owned(),
        workflow_revision: hex64('9'),
        canonical_fn_blake3: fn_hash.clone(),
        contract_hash: contract_hash.clone(),
        policy_hash: policy_hash.clone(),
        verifier_kind: "kani_harness".to_owned(),
        verifier_version: "0.56.0".to_owned(),
        verdict: ValenceVerdict::Refuted,
        proof_artifact_hash: None,
        provenance_badge: None,
        observed_repos: BTreeSet::from(["OnixResearch/lattice".to_owned()]),
        target_node_kind: LineageTargetKind::FormalProof,
        target_node_id: None,
        source_path: None,
        mac_signing_key: None,
    })
    .expect("emit refuted");
    assert!(write_receipt_to_store(&store_path, &refuted_bundle.receipt, ValenceStoreLayout::Auto).expect("write refuted"));

    let refuted_outcome = check_valence_short_circuit(&store_path, &query).expect("check refuted");
    assert!(!refuted_outcome.is_hit());
    assert!(refuted_outcome.is_refuted());
    match refuted_outcome.decision {
        ValenceShortCircuitDecision::Miss { refuted, .. } => assert!(refuted),
        ValenceShortCircuitDecision::Hit { .. } => panic!("must never hit on refuted"),
    }

    // Attempting to overwrite a Refuted receipt with Verified must keep Refuted!
    let verified_bundle = emit_gate_receipt_bundle(&GateReceiptInput {
        workflow_id: "wf-kani".to_owned(),
        workflow_revision: hex64('9'),
        canonical_fn_blake3: fn_hash.clone(),
        contract_hash: contract_hash.clone(),
        policy_hash: policy_hash.clone(),
        verifier_kind: "kani_harness".to_owned(),
        verifier_version: "0.56.0".to_owned(),
        verdict: ValenceVerdict::Verified,
        proof_artifact_hash: Some(hex64('e')),
        provenance_badge: None,
        observed_repos: BTreeSet::from(["OnixResearch/vein".to_owned()]),
        target_node_kind: LineageTargetKind::FormalProof,
        target_node_id: None,
        source_path: None,
        mac_signing_key: None,
    })
    .expect("emit verified");
    let _ = write_receipt_to_store(&store_path, &verified_bundle.receipt, ValenceStoreLayout::Auto)
        .expect("merge verified onto refuted");
    let still_refuted = check_valence_short_circuit(&store_path, &query).expect("still refuted");
    assert!(!still_refuted.is_hit());
    assert!(still_refuted.is_refuted());

    // Case-insensitive "Verified" alias in stored JSON is accepted as Hit
    let alias_path = tmp.path().join("alias-cache.json");
    let key_hash = query.compute_key_hash().expect("key hash");
    let alias_json = serde_json::json!({
        "schema": "valence.verification-cache.v1",
        "entries": {
            key_hash.clone(): {
                "schema": "valence.verification-receipt.v1",
                "key_hash": key_hash,
                "canonical_fn_blake3": fn_hash,
                "contract_hash": contract_hash,
                "policy_hash": policy_hash,
                "verifier_kind": "kani_harness",
                "verifier_version": "0.56.0",
                "verdict": "Verified",
                "proof_artifact_hash": hex64('f'),
                "provenance_badge": "✓ Kani panic-free",
                "observed_repos": ["OnixResearch/lattice"]
            }
        }
    });
    std::fs::write(&alias_path, serde_json::to_vec_pretty(&alias_json).expect("json"))
        .expect("write alias cache");
    assert!(check_valence_short_circuit(&alias_path, &query).expect("alias hit").is_hit());

    // Tampered key_hash in store fails closed with Err
    let tampered_path = tmp.path().join("tampered-cache.json");
    let mut tampered_cache: ValenceVerificationCache =
        serde_json::from_value(alias_json).expect("parse cache");
    tampered_cache.entries.get_mut(&key_hash).expect("entry").key_hash = hex64('0');
    std::fs::write(
        &tampered_path,
        serde_json::to_vec_pretty(&tampered_cache).expect("json"),
    )
    .expect("write tampered");
    assert!(check_valence_short_circuit(&tampered_path, &query).is_err());
}

#[test]
fn signed_receipt_and_lineage_round_trip_single_and_sharded() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let secret = [0x33u8; 32];

    let bundle = emit_gate_receipt_bundle(&GateReceiptInput {
        workflow_id: "proof-carrying-consolidation".to_owned(),
        workflow_revision: hex64('5'),
        canonical_fn_blake3: hex64('1'),
        contract_hash: hex64('2'),
        policy_hash: hex64('3'),
        verifier_kind: "verus_proof".to_owned(),
        verifier_version: "0.2026.1".to_owned(),
        verdict: ValenceVerdict::Verified,
        proof_artifact_hash: Some(hex64('4')),
        provenance_badge: None,
        observed_repos: BTreeSet::from(["OnixResearch/lattice".to_owned()]),
        target_node_kind: LineageTargetKind::FormalProof,
        target_node_id: Some("proof:verus:consolidation".to_owned()),
        source_path: Some("workflows/proof-carrying-consolidation.ncl".to_owned()),
        mac_signing_key: Some(MacSigningKey {
            key_id: "lattice-signing-key-v1".to_owned(),
            key_bytes: secret,
        }),
    })
    .expect("emit signed bundle");

    assert_eq!(bundle.schema, GATE_RECEIPT_BUNDLE_SCHEMA);
    assert_eq!(bundle.lineage.schema, LINEAGE_GRAPH_SCHEMA);
    assert_eq!(bundle.lineage.nodes.len(), 2);
    assert_eq!(bundle.lineage.edges.len(), 1);
    assert_eq!(bundle.lineage.edges[0].to_id, "proof:verus:consolidation");
    assert_eq!(bundle.lineage.edges[0].relation, "verified_by");
    assert!(is_canonical_blake3_hex(&bundle.attestation_payload_blake3));
    assert!(bundle.receipt.verify_blake3_mac(&secret).is_ok());

    // Round-trip via sharded store
    let sharded_dir = tmp.path().join("signed-sharded");
    assert!(
        write_receipt_to_store(&sharded_dir, &bundle.receipt, ValenceStoreLayout::ShardedDir)
            .expect("write sharded")
    );
    // Second identical write is idempotent (`changed == false`)
    assert!(
        !write_receipt_to_store(&sharded_dir, &bundle.receipt, ValenceStoreLayout::ShardedDir)
            .expect("idempotent write")
    );

    let loaded = lookup_valence_receipts_by_fn(&sharded_dir, &hex64('1')).expect("read back");
    assert_eq!(loaded.len(), 1);
    let receipt: &ValenceVerificationReceipt = &loaded[0];
    assert_eq!(receipt, &bundle.receipt);
    assert!(receipt.verify_blake3_mac(&secret).is_ok());
}

#[test]
fn evaluate_noble_gate_live_or_mock_valid_and_invalid_nssa() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let valid_path = tmp.path().join("valid.nssa");
    let invalid_path = tmp.path().join("invalid.nssa");
    std::fs::write(&valid_path, VALID_NSSA_SOURCE).expect("write valid nssa");
    std::fs::write(&invalid_path, "fn broken( { not valid nssa !!!\n").expect("write invalid nssa");

    let noble_bin = find_tool_bin("noble");
    if let Some(real_noble) = noble_bin {
        // 1. `.nssa`-only guard: passes syntax/fingerprint, MUST return `unknown` (never `verified`).
        let mut req = NobleGateRequest::for_nssa(&valid_path);
        req.noble_bin = Some(real_noble.clone());
        let report = evaluate_noble_gate(&req).expect("evaluate valid nssa");
        assert_eq!(report.schema, NOBLE_GATE_SCHEMA);
        assert!(report.ok);
        assert_eq!(report.verdict, ValenceVerdict::Unknown);
        let fn_hash = report
            .canonical_fn_blake3
            .as_deref()
            .expect("canonical_fn_blake3 present");
        assert!(is_canonical_blake3_hex(fn_hash));
        assert_eq!(report.functions.len(), 1);
        assert_eq!(report.functions[0].name, "renamed_fill");

        // 2. `.nssa` + `valence-export` (no `.npkg`): returns cache entry with `unknown` verdict
        //    and exact key_hash matching `compute_valence_key_hash`.
        let spec_id = hex64('1');
        let contract_id = hex64('2');
        let export_req = NobleGateRequest {
            nssa_path: valid_path.clone(),
            noble_bin: Some(real_noble.clone()),
            spec_id: Some(spec_id.clone()),
            contract_id: Some(contract_id.clone()),
            npkg_path: None,
            evidence_path: None,
            repo: Some("OnixResearch/lattice".to_owned()),
        };
        let export_report = evaluate_noble_gate(&export_req).expect("evaluate with valence-export");
        assert!(export_report.ok);
        assert_eq!(export_report.verdict, ValenceVerdict::Unknown);
        let cache = export_report.valence_cache.expect("valence_cache present");
        let expected_key =
            compute_valence_key_hash(fn_hash, &contract_id, &spec_id, "noble_npkg")
                .expect("expected noble key hash");
        let receipt = cache.entries.get(&expected_key).expect("matching entry");
        assert_eq!(receipt.verdict, ValenceVerdict::Unknown);
        assert_eq!(receipt.canonical_fn_blake3, fn_hash);

        // 3. Invalid `.nssa`: fails closed with `ok == false`, `verdict == Refuted`.
        let mut invalid_req = NobleGateRequest::for_nssa(&invalid_path);
        invalid_req.noble_bin = Some(real_noble);
        let invalid_report = evaluate_noble_gate(&invalid_req).expect("evaluate invalid nssa");
        assert!(!invalid_report.ok);
        assert_eq!(invalid_report.verdict, ValenceVerdict::Refuted);
        assert!(!invalid_report.diagnostics.is_empty());
    } else {
        // Mock binary fallback for environments without `~/.local/bin/noble`.
        let mock_bin = write_mock_noble_script(tmp.path());
        let mut req = NobleGateRequest::for_nssa(&valid_path);
        req.noble_bin = Some(mock_bin.clone());
        let report = evaluate_noble_gate(&req).expect("mock valid nssa");
        assert!(report.ok);
        assert_eq!(report.verdict, ValenceVerdict::Unknown);
        assert_eq!(report.canonical_fn_blake3.as_deref(), Some(hex64('a').as_str()));

        let mut bad_req = NobleGateRequest::for_nssa(&invalid_path);
        bad_req.noble_bin = Some(mock_bin);
        let bad_report = evaluate_noble_gate(&bad_req).expect("mock invalid nssa");
        assert!(!bad_report.ok);
        assert_eq!(bad_report.verdict, ValenceVerdict::Refuted);
    }
}

#[cfg(unix)]
fn write_mock_noble_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let script_path = dir.join("mock-noble.sh");
    let fn_hash = hex64('a');
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"guard-nssa\" ]; then\n\
           case \"$2\" in\n\
             *invalid*)\n\
               printf '{{\"schema\":\"noble.guard-nssa.v1\",\"ok\":false,\"file\":\"%s\",\"functions\":[],\"diagnostics\":[{{\"code\":\"E_SW_PARSE\",\"severity\":\"error\",\"line\":1,\"message\":\"syntax error\"}}]}}\\n' \"$2\"\n\
               exit 1\n\
               ;;\n\
             *)\n\
               printf '{{\"schema\":\"noble.guard-nssa.v1\",\"ok\":true,\"file\":\"%s\",\"functions\":[{{\"name\":\"mock_fn\",\"canonical_fn_blake3\":\"{fn_hash}\",\"has_precondition\":true,\"param_count\":2}}],\"diagnostics\":[]}}\\n' \"$2\"\n\
               exit 0\n\
               ;;\n\
           esac\n\
         fi\n\
         exit 2\n"
    );
    std::fs::write(&script_path, script).expect("write mock script");
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod mock script");
    script_path
}

#[test]
fn incident_export_wire_compatible_with_kiln_fleet_and_store_round_trip() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Pure build + live `kiln-fleet mneme-record-incident --from-chaoscontrol` verification
    let facts = FailedRunFacts {
        run_id: "17".to_owned(),
        workflow_id: "fleet-seam-audit".to_owned(),
        workflow_revision: hex64('c'),
        failed_node_id: "run_clippy_gate".to_owned(),
        failed_node_kind: "Shell".to_owned(),
        error_message: "command exited with status 101: clippy warning".to_owned(),
        command_or_pattern: Some("cargo clippy --all-targets -- -D warnings".to_owned()),
    };
    let exported = build_run_incident_export(&facts).expect("build incident export");
    assert_eq!(exported.schema, RUN_INCIDENT_SCHEMA);
    assert!(is_canonical_blake3_hex(&exported.incident_blake3));
    assert_eq!(
        exported.sim_regression,
        SimRegressionFixture::FailAtNode {
            node_id: "run_clippy_gate".to_owned(),
            workflow_id: "fleet-seam-audit".to_owned(),
            expected_terminal_status: "failed".to_owned(),
        }
    );

    if let Some(kiln_fleet_bin) = find_tool_bin("kiln-fleet") {
        let incident_path = tmp.path().join("lattice-incident.json");
        let playbook_path = tmp.path().join("playbook.json");
        let compiled_path = tmp.path().join("compiled-guards.json");
        std::fs::write(
            &incident_path,
            serde_json::to_vec_pretty(&exported.mneme_incident).expect("serialize mneme incident"),
        )
        .expect("write incident json");

        let out = Command::new(&kiln_fleet_bin)
            .args([
                "mneme-record-incident",
                "--store",
                playbook_path.to_str().expect("utf8 playbook"),
                "--from-chaoscontrol",
                incident_path.to_str().expect("utf8 incident"),
                "--compile-out",
                compiled_path.to_str().expect("utf8 compiled"),
                "--json",
            ])
            .output()
            .expect("invoke kiln-fleet mneme-record-incident");
        assert!(
            out.status.success(),
            "kiln-fleet mneme-record-incident rejected Lattice incident payload: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let recorded: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("parse kiln-fleet JSON");
        assert_eq!(recorded["schema"], "kiln.mneme-record-incident.v1");
        assert_eq!(recorded["total_store_entries"], 1);
        assert_eq!(recorded["compiled_rule_count"], 1);
        assert_eq!(
            recorded["entry"]["incident_origin"]["seed"],
            exported.mneme_incident.seed
        );
        assert_eq!(
            recorded["entry"]["incident_origin"]["invariant"],
            exported.mneme_incident.invariant
        );
        assert_eq!(
            recorded["entry"]["executable_guard"]["kind"]["match_pattern"],
            exported.mneme_incident.match_pattern
        );
    }

    // 2. Real Lattice redb `Store` round-trip (`export_incident_from_store_run`)
    let db_path = tmp.path().join("lattice-test.redb");
    let store = Store::new(&db_path).expect("open store");

    let mut workflow = Workflow::new("nightly-trust-gate", WorkflowTimestamp::epoch());
    let build_node = workflow.add_shell_node("build_kernel", "noble build --verify kernel.nssa");
    store.save_workflow(&workflow).expect("save workflow");
    let expected_wf_rev = lattice::orchestration::workflow_revision(&workflow)
        .expect("compute workflow revision")
        .content_hash
        .as_str()
        .to_owned();

    // Failed run #1
    let failed_run_id = RunId(1);
    store
        .save_run(&RunRecord {
            run_id: failed_run_id,
            owner: RunOwner::Unscoped,
            workflow_name: "nightly-trust-gate".to_owned(),
            started_epoch_ms: 1_700_000_000_000,
            finished_epoch_ms: Some(1_700_000_005_000),
            node_count: 1,
            cache_hits: 0,
            failures: 1,
        })
        .expect("save failed run");
    store
        .save_run_details(&RunDetailRecord {
            run_id: failed_run_id,
            nodes: vec![RunNodeDetail {
                node_id: build_node,
                node_label: "build_kernel".to_owned(),
                status: RunNodeDetailStatus::Failed,
                cached: false,
                outputs: Vec::new(),
                error: Some("exit code 1: E_NPKG_PROOF_REQUIRED".to_owned()),
                policy_decision: None,
                input_hash: None,
            }],
            observed_completion_order: vec![build_node],
        })
        .expect("save failed run details");

    // Succeeded run #2
    let ok_run_id = RunId(2);
    store
        .save_run(&RunRecord {
            run_id: ok_run_id,
            owner: RunOwner::Unscoped,
            workflow_name: "nightly-trust-gate".to_owned(),
            started_epoch_ms: 1_700_000_010_000,
            finished_epoch_ms: Some(1_700_000_012_000),
            node_count: 1,
            cache_hits: 1,
            failures: 0,
        })
        .expect("save succeeded run");
    store
        .save_run_details(&RunDetailRecord {
            run_id: ok_run_id,
            nodes: vec![RunNodeDetail {
                node_id: build_node,
                node_label: "build_kernel".to_owned(),
                status: RunNodeDetailStatus::Completed,
                cached: true,
                outputs: Vec::new(),
                error: None,
                policy_decision: None,
                input_hash: None,
            }],
            observed_completion_order: vec![build_node],
        })
        .expect("save ok run details");

    let store_export = export_incident_from_store_run(&store, "1").expect("export failed run");
    assert_eq!(store_export.schema, RUN_INCIDENT_SCHEMA);
    assert_eq!(store_export.run_id, "1");
    assert_eq!(store_export.workflow_id, "nightly-trust-gate");
    assert_eq!(store_export.workflow_revision, expected_wf_rev);
    assert_eq!(store_export.failed_node_id, "build_kernel");
    assert_eq!(store_export.failed_node_kind, "Shell");
    assert_eq!(
        store_export.mneme_incident.match_pattern,
        "noble build --verify kernel.nssa"
    );
    assert_eq!(
        store_export.sim_regression,
        SimRegressionFixture::FailAtNode {
            node_id: "build_kernel".to_owned(),
            workflow_id: "nightly-trust-gate".to_owned(),
            expected_terminal_status: "failed".to_owned(),
        }
    );

    // Fail-closed checks: succeeded run, missing run, malformed run id
    assert!(export_incident_from_store_run(&store, "2").is_err());
    assert!(export_incident_from_store_run(&store, "999").is_err());
    assert!(export_incident_from_store_run(&store, "not-a-number").is_err());
}
