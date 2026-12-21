//! Wave 48 Trust Bridge: Valence Proof-Cache Short-Circuit + Signed Receipt Emitter,
//! Noble `.nssa`/`.npkg` Gate Adapter, and Closed-Loop Failed-Run Incident Exporter.
//!
//! Architecture follows functional-core / imperative-shell separation:
//! - Pure core functions validate canonical lowercase 64-hex BLAKE3 digests, derive
//!   exact `valence-core::proof_cache` content-addressed keys, assemble signed receipts
//!   and `valence.lineage-graph.v1` bundles, enforce strict Noble TCB non-fabrication,
//!   and synthesize deterministic `mneme` + `sim` incident payloads.
//! - Thin imperative adapters read/write single-file and O(1) sharded Valence stores
//!   atomically, invoke `noble` directly without shell interpolation, and load failed
//!   runs from Lattice's redb `Store`.

pub mod incident_export;
pub mod noble_gate;
pub mod valence_cache;

use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

pub use incident_export::FailedRunFacts;
pub use incident_export::LatticeRunIncidentExport;
pub use incident_export::MnemeIncidentPayload;
pub use incident_export::RUN_INCIDENT_SCHEMA;
pub use incident_export::SimRegressionFixture;
pub use incident_export::build_run_incident_export;
pub use incident_export::export_incident_from_store_run;
pub use noble_gate::GUARD_NSSA_SCHEMA;
pub use noble_gate::NOBLE_GATE_SCHEMA;
pub use noble_gate::NobleGateReport;
pub use noble_gate::NobleGateRequest;
pub use noble_gate::NobleGuardDiagnostic;
pub use noble_gate::NobleGuardedFunction;
pub use noble_gate::evaluate_noble_gate;
pub use valence_cache::BLAKE3_HEX_LEN;
pub use valence_cache::GATE_RECEIPT_BUNDLE_SCHEMA;
pub use valence_cache::GateReceiptInput;
pub use valence_cache::LINEAGE_GRAPH_SCHEMA;
pub use valence_cache::LineageTargetKind;
pub use valence_cache::MacSigningKey;
pub use valence_cache::PROOF_CACHE_KEY_DOMAIN;
pub use valence_cache::RECEIPT_ATTESTATION_ALG_BLAKE3_MAC;
pub use valence_cache::RECEIPT_ATTESTATION_DOMAIN;
pub use valence_cache::ReceiptAttestation;
pub use valence_cache::VALENCE_GATE_SCHEMA;
pub use valence_cache::VERIFICATION_CACHE_SCHEMA;
pub use valence_cache::VERIFICATION_RECEIPT_SCHEMA;
pub use valence_cache::ValenceGateQuery;
pub use valence_cache::ValenceGateReceiptBundle;
pub use valence_cache::ValenceLineageEdge;
pub use valence_cache::ValenceLineageGraph;
pub use valence_cache::ValenceLineageNode;
pub use valence_cache::ValenceShortCircuitDecision;
pub use valence_cache::ValenceShortCircuitOutcome;
pub use valence_cache::ValenceStoreLayout;
pub use valence_cache::ValenceVerdict;
pub use valence_cache::ValenceVerificationCache;
pub use valence_cache::ValenceVerificationReceipt;
pub use valence_cache::check_valence_short_circuit;
pub use valence_cache::compute_valence_key_hash;
pub use valence_cache::emit_gate_receipt_bundle;
pub use valence_cache::is_canonical_blake3_hex;
pub use valence_cache::lookup_valence_receipts_by_fn;
pub use valence_cache::validate_blake3_hex;
pub use valence_cache::write_receipt_to_store;

static ATOMIC_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn hash_length_prefixed(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_le_bytes());
    hasher.update(bytes);
}

pub(crate) fn write_bytes_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing atomic write to symlink destination `{}`",
            target.display()
        ));
    }

    let parent = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed creating parent directory `{}`: {error}",
            parent.display()
        )
    })?;

    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("destination path `{}` must end in a valid UTF-8 filename", target.display()))?;
    let seq = ATOMIC_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    std::fs::write(&tmp_path, bytes).map_err(|error| {
        format!(
            "failed writing temporary file `{}`: {error}",
            tmp_path.display()
        )
    })?;

    std::fs::rename(&tmp_path, target).map_err(|error| {
        let _ = std::fs::remove_file(&tmp_path);
        format!(
            "failed atomically renaming `{}` to `{}`: {error}",
            tmp_path.display(),
            target.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::FailedRunFacts;
    use super::GateReceiptInput;
    use super::LineageTargetKind;
    use super::MacSigningKey;
    use super::SimRegressionFixture;
    use super::ValenceVerdict;
    use super::build_run_incident_export;
    use super::compute_valence_key_hash;
    use super::emit_gate_receipt_bundle;
    use super::is_canonical_blake3_hex;
    use super::noble_gate::evaluate_noble_gate_payloads;

    fn hex64(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    #[test]
    fn key_hash_matches_valence_proof_cache_golden_vectors() {
        let lean_key = compute_valence_key_hash(&hex64('a'), &hex64('b'), &hex64('c'), "lean4_proof")
            .expect("valid lean4 key");
        assert_eq!(
            lean_key,
            "9e018c64cc47309a82b5a8c93921cca1e412c7a076be9d909270abdd4ae21c13"
        );

        let noble_key = compute_valence_key_hash(
            "04c895effcfd7fd6ae28aa92ae1cdea8e60587e40abd25e0c5585196dba70865",
            &hex64('2'),
            &hex64('1'),
            "noble-npkg",
        )
        .expect("valid noble key");
        assert_eq!(
            noble_key,
            "13d2460139fd555db599253dad53fd4aa20b617f881f7f63c41f302d053c2683"
        );
    }

    #[test]
    fn key_hash_rejects_uppercase_prefixed_and_short_digests() {
        assert!(!is_canonical_blake3_hex(&hex64('A')));
        assert!(!is_canonical_blake3_hex(&format!("b3:{}", hex64('a'))));
        assert!(!is_canonical_blake3_hex("abc123"));
        assert!(compute_valence_key_hash(&hex64('A'), &hex64('b'), &hex64('c'), "lean4_proof").is_err());
        assert!(compute_valence_key_hash(&hex64('a'), &hex64('b'), &hex64('c'), "unknown_kind").is_err());
    }

    #[test]
    fn signed_receipt_bundle_validates_mac_and_rejects_tampering() {
        let secret = [0x5Au8; 32];
        let wrong_secret = [0xA5u8; 32];
        let bundle = emit_gate_receipt_bundle(&GateReceiptInput {
            workflow_id: "fleet-seam-audit".to_owned(),
            workflow_revision: format!("blake3:{}", hex64('9')),
            canonical_fn_blake3: hex64('a'),
            contract_hash: hex64('b'),
            policy_hash: hex64('c'),
            verifier_kind: "lean4_proof".to_owned(),
            verifier_version: "4.12.0".to_owned(),
            verdict: ValenceVerdict::Verified,
            proof_artifact_hash: Some(hex64('d')),
            provenance_badge: None,
            observed_repos: BTreeSet::from(["OnixResearch/lattice".to_owned()]),
            target_node_kind: LineageTargetKind::FormalProof,
            target_node_id: None,
            source_path: Some("workflows/fleet-seam-audit.ncl".to_owned()),
            mac_signing_key: Some(MacSigningKey {
                key_id: "lattice-ci-2026".to_owned(),
                key_bytes: secret,
            }),
        })
        .expect("emit signed bundle");

        assert_eq!(bundle.workflow_revision, hex64('9'));
        assert_eq!(bundle.lineage.schema, "valence.lineage-graph.v1");
        assert_eq!(bundle.lineage.edges.len(), 1);
        assert_eq!(bundle.lineage.edges[0].relation, "verified_by");
        assert!(bundle.receipt.verify_blake3_mac(&secret).is_ok());
        assert!(bundle.receipt.verify_blake3_mac(&wrong_secret).is_err());

        let mut tampered = bundle.receipt.clone();
        tampered.verdict = ValenceVerdict::Refuted;
        assert!(tampered.validate().is_err());
        assert!(tampered.verify_blake3_mac(&secret).is_err());
    }

    #[test]
    fn noble_payload_evaluator_refuses_fabricated_verified_without_evidence() {
        let fn_hash = hex64('1');
        let contract_hash = hex64('2');
        let policy_hash = hex64('3');
        let key_hash = compute_valence_key_hash(&fn_hash, &contract_hash, &policy_hash, "noble_npkg")
            .expect("key hash");

        let guard_json = serde_json::json!({
            "schema": "noble.guard-nssa.v1",
            "ok": true,
            "file": "kernel.nssa",
            "functions": [{
                "name": "k",
                "canonical_fn_blake3": fn_hash,
                "has_precondition": true,
                "param_count": 2
            }],
            "diagnostics": []
        })
        .to_string();

        let forged_export_json = serde_json::json!({
            "schema": "valence.verification-cache.v1",
            "entries": {
                key_hash.clone(): {
                    "schema": "valence.verification-receipt.v1",
                    "key_hash": key_hash,
                    "canonical_fn_blake3": fn_hash,
                    "contract_hash": contract_hash,
                    "policy_hash": policy_hash,
                    "verifier_kind": "noble_npkg",
                    "verifier_version": "0.1.0",
                    "verdict": "verified",
                    "proof_artifact_hash": hex64('4'),
                    "provenance_badge": "✓ Noble .npkg v3 proved",
                    "observed_repos": ["OnixResearch/lattice"]
                }
            }
        })
        .to_string();

        // Rejects `verified` when no .npkg / evidence was supplied.
        assert!(
            evaluate_noble_gate_payloads(
                Path::new("kernel.nssa"),
                &guard_json,
                Some(&forged_export_json),
                false,
            )
            .is_err()
        );

        // Accepts `verified` ONLY when real verification evidence was supplied and proof hash present.
        let ok_report = evaluate_noble_gate_payloads(
            Path::new("kernel.nssa"),
            &guard_json,
            Some(&forged_export_json),
            true,
        )
        .expect("verified with evidence");
        assert!(ok_report.ok);
        assert_eq!(ok_report.verdict, ValenceVerdict::Verified);
    }

    #[test]
    fn incident_export_is_deterministic_and_fail_closed() {
        let facts = FailedRunFacts {
            run_id: "42".to_owned(),
            workflow_id: "deploy-verify".to_owned(),
            workflow_revision: hex64('e'),
            failed_node_id: "verify_npkg".to_owned(),
            failed_node_kind: "Shell".to_owned(),
            error_message: "exit code 1: E_NPKG_PROOF_REQUIRED".to_owned(),
            command_or_pattern: Some("noble run artifact.unpkg".to_owned()),
        };

        let first = build_run_incident_export(&facts).expect("first export");
        let second = build_run_incident_export(&facts).expect("second export");
        assert_eq!(first, second);
        assert_eq!(first.schema, "lattice.run-incident.v1");
        assert!(is_canonical_blake3_hex(&first.incident_blake3));
        assert_eq!(first.incident_blake3, first.mneme_incident.incident_blake3);
        assert_eq!(
            first.sim_regression,
            SimRegressionFixture::FailAtNode {
                node_id: "verify_npkg".to_owned(),
                workflow_id: "deploy-verify".to_owned(),
                expected_terminal_status: "failed".to_owned(),
            }
        );

        let mut blank = facts;
        blank.error_message = "   ".to_owned();
        assert!(build_run_incident_export(&blank).is_err());
    }
}
