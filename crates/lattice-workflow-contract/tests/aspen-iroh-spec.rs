use lattice_workflow_contract::AspenIrohExecutorSpec;
use lattice_workflow_contract::AspenIrohSpecError;
use lattice_workflow_contract::MAX_ASPEN_IROH_RAM_MIB;
use lattice_workflow_contract::MAX_ASPEN_IROH_TTL_SECS;
use lattice_workflow_contract::MIN_ASPEN_IROH_RAM_MIB;
use lattice_workflow_contract::MIN_ASPEN_IROH_TTL_SECS;
use lattice_workflow_contract::aspen_iroh_plan_digest;
use lattice_workflow_contract::validate_aspen_iroh_spec;

const VALID_PEER_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const VALID_PEER_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn valid_spec() -> AspenIrohExecutorSpec {
    AspenIrohExecutorSpec {
        target_host: "aspen3.tailnet.internal".to_owned(),
        iroh_peer: Some(VALID_PEER_A.to_owned()),
        compute_view: "onix-rust-builder-v1".to_owned(),
        ram_mib: 8_192,
        ttl_secs: 1_800,
        workspace_cas_root: "/var/lib/kiln2/cas".to_owned(),
        fallback_local: false,
    }
}

#[test]
fn valid_spec_validates_and_produces_deterministic_plan_digest() {
    let spec = valid_spec();
    assert_eq!(spec.validate(), Ok(()));
    assert_eq!(validate_aspen_iroh_spec(&spec), Ok(()));

    let digest_a = spec.plan_digest();
    let digest_b = aspen_iroh_plan_digest(&spec);
    assert!(digest_a.is_ok());
    assert_eq!(digest_a, digest_b);

    let hex = spec.plan_digest_hex();
    assert!(hex.is_ok());
    if let (Ok(id), Ok(hex_str)) = (digest_a, hex) {
        assert_eq!(hex_str.len(), 64);
        assert_eq!(id.as_str(), format!("b3:{hex_str}"));
    }
}

#[test]
fn plan_digest_changes_when_any_field_changes() {
    let base = valid_spec();
    let Ok(base_digest) = base.plan_digest() else {
        assert!(false, "base spec must produce a valid plan digest");
        return;
    };

    let mut diff_host = valid_spec();
    diff_host.target_host = "aspen4.tailnet.internal".to_owned();
    assert_ne!(diff_host.plan_digest().ok(), Some(base_digest.clone()));

    let mut diff_peer = valid_spec();
    diff_peer.iroh_peer = Some(VALID_PEER_B.to_owned());
    assert_ne!(diff_peer.plan_digest().ok(), Some(base_digest.clone()));

    let mut no_peer = valid_spec();
    no_peer.iroh_peer = None;
    assert_eq!(no_peer.validate(), Ok(()));
    assert_ne!(no_peer.plan_digest().ok(), Some(base_digest.clone()));

    let mut diff_view = valid_spec();
    diff_view.compute_view = "onix-rust-builder-v2".to_owned();
    assert_ne!(diff_view.plan_digest().ok(), Some(base_digest.clone()));

    let mut diff_ram = valid_spec();
    diff_ram.ram_mib = 16_384;
    assert_ne!(diff_ram.plan_digest().ok(), Some(base_digest.clone()));

    let mut diff_ttl = valid_spec();
    diff_ttl.ttl_secs = 900;
    assert_ne!(diff_ttl.plan_digest().ok(), Some(base_digest.clone()));

    let mut diff_cas = valid_spec();
    diff_cas.workspace_cas_root = "/var/lib/kiln2/cas-alt".to_owned();
    assert_ne!(diff_cas.plan_digest().ok(), Some(base_digest.clone()));

    let mut diff_fallback = valid_spec();
    diff_fallback.fallback_local = true;
    assert_ne!(diff_fallback.plan_digest().ok(), Some(base_digest));
}

#[test]
fn rejects_home_paths_and_traversal() {
    let mut home_cas = valid_spec();
    home_cas.workspace_cas_root = format!("/{}/alice/cas", "home");
    assert_eq!(
        home_cas.validate(),
        Err(AspenIrohSpecError::ForbiddenHomePath {
            field: "workspace_cas_root"
        })
    );
    assert!(home_cas.plan_digest().is_err());

    let mut tilde_cas = valid_spec();
    tilde_cas.workspace_cas_root = "~/cas".to_owned();
    assert_eq!(
        tilde_cas.validate(),
        Err(AspenIrohSpecError::ForbiddenHomePath {
            field: "workspace_cas_root"
        })
    );

    let mut upper_home = valid_spec();
    upper_home.compute_view = format!("/{}/alice/view", "HOME");
    assert_eq!(upper_home.validate(), Err(AspenIrohSpecError::ForbiddenHomePath { field: "compute_view" }));

    let mut traversal = valid_spec();
    traversal.workspace_cas_root = "/var/lib/../etc/passwd".to_owned();
    assert_eq!(
        traversal.validate(),
        Err(AspenIrohSpecError::PathTraversal {
            field: "workspace_cas_root"
        })
    );
}

#[test]
fn rejects_shell_metacharacters_in_string_fields() {
    for bad in [
        "aspen3;rm -rf /",
        "aspen3|cat",
        "aspen3$(id)",
        "aspen3`id`",
        "aspen3 && true",
        "aspen3\necho hi",
    ] {
        let mut spec = valid_spec();
        spec.target_host = bad.to_owned();
        assert!(
            matches!(
                spec.validate(),
                Err(AspenIrohSpecError::ForbiddenShellMetacharacter {
                    field: "target_host",
                    ..
                })
            ),
            "expected shell metacharacter rejection for `{bad}`"
        );
    }
}

#[test]
fn rejects_invalid_iroh_peer_when_set() {
    for bad_peer in [
        "",
        "short",
        "0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef00",
    ] {
        let mut spec = valid_spec();
        spec.iroh_peer = Some(bad_peer.to_owned());
        assert_eq!(spec.validate(), Err(AspenIrohSpecError::InvalidIrohPeer));
    }
}

#[test]
fn rejects_out_of_bounds_ram_and_ttl_and_empty_fields() {
    let mut low_ram = valid_spec();
    low_ram.ram_mib = MIN_ASPEN_IROH_RAM_MIB - 1;
    assert_eq!(
        low_ram.validate(),
        Err(AspenIrohSpecError::RamOutOfBounds {
            ram_mib: MIN_ASPEN_IROH_RAM_MIB - 1,
            min: MIN_ASPEN_IROH_RAM_MIB,
            max: MAX_ASPEN_IROH_RAM_MIB,
        })
    );

    let mut high_ram = valid_spec();
    high_ram.ram_mib = MAX_ASPEN_IROH_RAM_MIB + 1;
    assert_eq!(
        high_ram.validate(),
        Err(AspenIrohSpecError::RamOutOfBounds {
            ram_mib: MAX_ASPEN_IROH_RAM_MIB + 1,
            min: MIN_ASPEN_IROH_RAM_MIB,
            max: MAX_ASPEN_IROH_RAM_MIB,
        })
    );

    let mut zero_ttl = valid_spec();
    zero_ttl.ttl_secs = 0;
    assert_eq!(
        zero_ttl.validate(),
        Err(AspenIrohSpecError::TtlOutOfBounds {
            ttl_secs: 0,
            min: MIN_ASPEN_IROH_TTL_SECS,
            max: MAX_ASPEN_IROH_TTL_SECS,
        })
    );

    let mut high_ttl = valid_spec();
    high_ttl.ttl_secs = MAX_ASPEN_IROH_TTL_SECS + 1;
    assert_eq!(
        high_ttl.validate(),
        Err(AspenIrohSpecError::TtlOutOfBounds {
            ttl_secs: MAX_ASPEN_IROH_TTL_SECS + 1,
            min: MIN_ASPEN_IROH_TTL_SECS,
            max: MAX_ASPEN_IROH_TTL_SECS,
        })
    );

    let mut empty_host = valid_spec();
    empty_host.target_host.clear();
    assert_eq!(empty_host.validate(), Err(AspenIrohSpecError::EmptyField { field: "target_host" }));
}

#[test]
fn serde_round_trip_and_deny_unknown_fields() {
    let spec = valid_spec();
    let encoded = serde_json::to_string(&spec);
    assert!(encoded.is_ok());
    if let Ok(json) = encoded {
        let decoded: Result<AspenIrohExecutorSpec, _> = serde_json::from_str(&json);
        assert_eq!(decoded.ok(), Some(spec));
    }

    let with_unknown = r#"{
        "target_host": "aspen3",
        "compute_view": "v1",
        "ram_mib": 1024,
        "ttl_secs": 60,
        "workspace_cas_root": "/var/lib/kiln2/cas",
        "fallback_local": false,
        "unexpected": true
    }"#;
    let rejected: Result<AspenIrohExecutorSpec, _> = serde_json::from_str(with_unknown);
    assert!(rejected.is_err());
}
