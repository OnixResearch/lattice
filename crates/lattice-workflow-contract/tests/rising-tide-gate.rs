// Rising-Tide gate conformance tests: positive and fail-closed negative-control invariants.
#![allow(
    unknown_lints,
    clippy::expect_used,
    non_trait_imports,
    no_unwrap,
    reason = "integration tests assert exact pass/fail verdicts and JSON rejection behavior"
)]

use lattice_workflow_contract::EvidenceProvenanceClass;
use lattice_workflow_contract::HostEndpointObservation;
use lattice_workflow_contract::RISING_TIDE_GATE_SCHEMA;
use lattice_workflow_contract::RisingTideGateVerdict;
use lattice_workflow_contract::RisingTidePromotionGate;
use lattice_workflow_contract::RisingTideViolation;
use lattice_workflow_contract::RisingTideViolationCode;
use lattice_workflow_contract::StageEvidenceObservation;
use lattice_workflow_contract::StageExecutionStatus;
use lattice_workflow_contract::evaluate_rising_tide_promotion_gate;
use lattice_workflow_contract::is_forbidden_shell_glue_executable;

fn endpoint(physical_host_id: &str, routable_address: &str) -> HostEndpointObservation {
    HostEndpointObservation {
        physical_host_id: physical_host_id.to_owned(),
        routable_address: routable_address.to_owned(),
    }
}

fn stage_mut(observations: &mut [StageEvidenceObservation], index: usize) -> &mut StageEvidenceObservation {
    observations.get_mut(index).expect("test observation index is in bounds")
}

fn sole_violation(verdict: &RisingTideGateVerdict) -> &RisingTideViolation {
    assert_eq!(verdict.violations.len(), 1);
    verdict.violations.first().expect("sole violation exists")
}

fn valid_three_host_observations() -> Vec<StageEvidenceObservation> {
    vec![
        StageEvidenceObservation {
            stage_id: "fabric-probe-alpha".to_owned(),
            status: StageExecutionStatus::Passed,
            provenance: EvidenceProvenanceClass::FreshPhysicalHost,
            executable: "/nix/store/aaaa-aspen-fabric-probe/bin/aspen-fabric-probe".to_owned(),
            host_endpoints: vec![endpoint("britton-desktop", "100.64.0.10:9100")],
            non_claims: vec!["fresh multi-host probe does not prove ECC memory health".to_owned()],
        },
        StageEvidenceObservation {
            stage_id: "fabric-probe-beta".to_owned(),
            status: StageExecutionStatus::Passed,
            provenance: EvidenceProvenanceClass::FreshPhysicalHost,
            executable: "/nix/store/bbbb-aspen-fabric-probe/bin/aspen-fabric-probe".to_owned(),
            host_endpoints: vec![endpoint("nix-build-01", "100.64.0.11:9100")],
            non_claims: vec!["fresh multi-host probe does not prove long-soak thermal stability".to_owned()],
        },
        StageEvidenceObservation {
            stage_id: "fabric-probe-gamma".to_owned(),
            status: StageExecutionStatus::Passed,
            provenance: EvidenceProvenanceClass::FreshPhysicalHost,
            executable: "/nix/store/cccc-lattice/bin/lattice".to_owned(),
            host_endpoints: vec![endpoint("gpu-node-02", "100.64.0.12:9100")],
            non_claims: vec!["workflow admission does not establish release readiness".to_owned()],
        },
    ]
}

#[test]
fn provenance_satisfies_is_strictly_non_substitutable_across_full_matrix() {
    let classes = [
        EvidenceProvenanceClass::FreshPhysicalHost,
        EvidenceProvenanceClass::DeterministicChaosControlVm,
        EvidenceProvenanceClass::HermeticLocalVm,
        EvidenceProvenanceClass::CassetteReplay,
    ];

    for observed in classes {
        for required in classes {
            assert_eq!(
                observed.satisfies(required),
                observed == required,
                "observed `{observed}` vs required `{required}` must satisfy iff identical",
            );
        }
    }
}

#[test]
fn valid_three_host_fresh_physical_host_run_passes() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);
    let observations = valid_three_host_observations();

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

    assert_eq!(RISING_TIDE_GATE_SCHEMA, "lattice.rising-tide-promotion-gate.v1");
    assert!(verdict.is_promoted());
    assert_eq!(verdict.as_result(), Ok(()));
    assert_eq!(verdict.required_provenance, EvidenceProvenanceClass::FreshPhysicalHost);
    assert_eq!(verdict.observed_stage_count, 3);
    assert_eq!(verdict.distinct_physical_host_count, 3);
    assert_eq!(verdict.distinct_routable_address_count, 3);
    assert!(verdict.violations.is_empty());
}

#[test]
fn valid_deterministic_chaos_control_vm_run_passes() {
    let gate = RisingTidePromotionGate::chaos_control_vm();
    let observations = vec![StageEvidenceObservation {
        stage_id: "chaos-control-fault-injection".to_owned(),
        status: StageExecutionStatus::Passed,
        provenance: EvidenceProvenanceClass::DeterministicChaosControlVm,
        executable: "/nix/store/dddd-chaoscontrol-runner/bin/chaoscontrol-runner".to_owned(),
        host_endpoints: Vec::new(),
        non_claims: vec!["deterministic VM fault injection does not prove bare-metal NIC driver behavior".to_owned()],
    }];

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

    assert!(verdict.is_promoted());
    assert_eq!(verdict.as_result(), Ok(()));
    assert_eq!(verdict.required_provenance, EvidenceProvenanceClass::DeterministicChaosControlVm);
    assert_eq!(verdict.observed_stage_count, 1);
    assert!(verdict.violations.is_empty());
}

#[test]
fn negative_cassette_replay_offered_for_fresh_physical_host_fails_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);
    let mut observations = valid_three_host_observations();
    stage_mut(&mut observations, 1).provenance = EvidenceProvenanceClass::CassetteReplay;

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

    assert!(!verdict.is_promoted());
    assert!(verdict.has_violation(RisingTideViolationCode::CassetteReplayNotFresh));
    let violation = sole_violation(&verdict);
    assert_eq!(violation.code, RisingTideViolationCode::CassetteReplayNotFresh);
    assert_eq!(violation.code.as_code(), "E_RT_CASSETTE_REPLAY_NOT_FRESH");
    assert_eq!(violation.stage_id.as_deref(), Some("fabric-probe-beta"));
}

#[test]
fn negative_cassette_replay_offered_for_vm_qualification_fails_closed() {
    for gate in [
        RisingTidePromotionGate::chaos_control_vm(),
        RisingTidePromotionGate::hermetic_local_vm(),
    ] {
        let observations = vec![StageEvidenceObservation {
            stage_id: "replayed-vm-stage".to_owned(),
            status: StageExecutionStatus::Passed,
            provenance: EvidenceProvenanceClass::CassetteReplay,
            executable: "/usr/bin/chaoscontrol-runner".to_owned(),
            host_endpoints: Vec::new(),
            non_claims: vec!["cassette replay is not fresh execution".to_owned()],
        }];

        let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);
        assert!(!verdict.is_promoted());
        let violation = sole_violation(&verdict);
        assert_eq!(violation.code, RisingTideViolationCode::CassetteReplayNotFresh);
    }
}

#[test]
fn negative_hermetic_local_vm_offered_for_fresh_physical_host_fails_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);
    let mut observations = valid_three_host_observations();
    stage_mut(&mut observations, 0).provenance = EvidenceProvenanceClass::HermeticLocalVm;

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

    assert!(!verdict.is_promoted());
    let violation = sole_violation(&verdict);
    assert_eq!(violation.code, RisingTideViolationCode::ProvenanceSubstitution);
    assert_eq!(violation.code.as_code(), "E_RT_PROVENANCE_SUBSTITUTION");
    assert_eq!(violation.stage_id.as_deref(), Some("fabric-probe-alpha"));
}

#[test]
fn negative_fresh_physical_host_offered_for_vm_rows_fails_closed() {
    for gate in [
        RisingTidePromotionGate::hermetic_local_vm(),
        RisingTidePromotionGate::chaos_control_vm(),
    ] {
        let observations = vec![StageEvidenceObservation {
            stage_id: "bare-metal-attempt".to_owned(),
            status: StageExecutionStatus::Passed,
            provenance: EvidenceProvenanceClass::FreshPhysicalHost,
            executable: "/nix/store/eeee-aspen-probe/bin/aspen-probe".to_owned(),
            host_endpoints: vec![endpoint("britton-desktop", "100.64.0.10:9100")],
            non_claims: vec!["bare metal does not substitute for VM qualification".to_owned()],
        }];

        let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

        assert!(!verdict.is_promoted());
        let violation = sole_violation(&verdict);
        assert_eq!(violation.code, RisingTideViolationCode::ProvenanceSubstitution);
        assert_eq!(violation.code.as_code(), "E_RT_PROVENANCE_SUBSTITUTION");
    }
}

#[test]
fn negative_two_endpoints_on_same_physical_host_fail_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(2);
    let observations = vec![StageEvidenceObservation {
        stage_id: "dual-endpoint-same-box".to_owned(),
        status: StageExecutionStatus::Passed,
        provenance: EvidenceProvenanceClass::FreshPhysicalHost,
        executable: "/nix/store/ffff-aspen-fabric-probe/bin/aspen-fabric-probe".to_owned(),
        host_endpoints: vec![
            endpoint("britton-desktop", "100.64.0.10:9100"),
            endpoint("britton-desktop", "100.64.0.11:9101"),
        ],
        non_claims: vec!["does not prove multi-host isolation".to_owned()],
    }];

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

    assert!(!verdict.is_promoted());
    assert_eq!(verdict.distinct_physical_host_count, 1);
    assert_eq!(verdict.distinct_routable_address_count, 2);
    assert!(verdict.has_violation(RisingTideViolationCode::SameHostSubstitution));
    let violation = sole_violation(&verdict);
    assert_eq!(violation.code.as_code(), "E_RT_SAME_HOST_SUBSTITUTION");
}

#[test]
fn negative_two_host_ids_sharing_same_routable_address_or_loopback_fail_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(2);

    let same_ip = vec![StageEvidenceObservation {
        stage_id: "spoofed-host-id".to_owned(),
        status: StageExecutionStatus::Passed,
        provenance: EvidenceProvenanceClass::FreshPhysicalHost,
        executable: "/usr/local/bin/aspen-fabric-probe".to_owned(),
        host_endpoints: vec![
            endpoint("host-a", "10.42.0.10:9100"),
            endpoint("host-b", "10.42.0.10:9200"),
        ],
        non_claims: vec!["does not prove hardware failover".to_owned()],
    }];
    let same_ip_verdict = evaluate_rising_tide_promotion_gate(&gate, &same_ip);
    assert!(!same_ip_verdict.is_promoted());
    assert!(same_ip_verdict.has_violation(RisingTideViolationCode::SameHostSubstitution));

    let loopback = vec![StageEvidenceObservation {
        stage_id: "loopback-substitution".to_owned(),
        status: StageExecutionStatus::Passed,
        provenance: EvidenceProvenanceClass::FreshPhysicalHost,
        executable: "/usr/local/bin/aspen-fabric-probe".to_owned(),
        host_endpoints: vec![
            endpoint("host-a", "127.0.0.1:9100"),
            endpoint("host-b", "[::1]:9200"),
            endpoint("host-c", "localhost:9300"),
            endpoint("host-d", "[::ffff:127.0.0.1]:9400"),
        ],
        non_claims: vec!["loopback is never multi-host".to_owned()],
    }];
    let loopback_verdict = evaluate_rising_tide_promotion_gate(&gate, &loopback);
    assert!(!loopback_verdict.is_promoted());
    assert_eq!(loopback_verdict.distinct_physical_host_count, 0);
    assert_eq!(loopback_verdict.distinct_routable_address_count, 0);
    assert!(loopback_verdict.has_violation(RisingTideViolationCode::SameHostSubstitution));
}

#[test]
fn negative_malformed_or_scheme_wrapped_loopback_addresses_cannot_bypass_host_validation() {
    let gate = RisingTidePromotionGate::fresh_multi_host(2);
    let invalid_addresses = [
        "http://127.0.0.1:9100",
        "http://localhost:9100",
        "::1:9100",
        "127.0.0.1/a",
        "localhost%eth0",
        "2130706433",
        "0x7f000001",
        "0x7f.0x0.0x0.0x1",
        "127.0x1",
        "127.1",
        "[host-a]:9100",
        "-bad-host",
        "bad..host",
        "user@host-a",
    ];

    for bad_addr in invalid_addresses {
        let observations = vec![StageEvidenceObservation {
            stage_id: "bypass-attempt".to_owned(),
            status: StageExecutionStatus::Passed,
            provenance: EvidenceProvenanceClass::FreshPhysicalHost,
            executable: "/usr/local/bin/aspen-fabric-probe".to_owned(),
            host_endpoints: vec![endpoint("host-a", "10.42.0.10:9100"), endpoint("host-b", bad_addr)],
            non_claims: vec!["malformed address must not count as a routable host".to_owned()],
        }];

        let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);
        assert!(!verdict.is_promoted(), "invalid address `{bad_addr}` must fail closed");
        assert_eq!(verdict.distinct_physical_host_count, 1, "invalid address `{bad_addr}` must not count");
        assert_eq!(verdict.distinct_routable_address_count, 1, "invalid address `{bad_addr}` must not count");
        assert!(verdict.has_violation(RisingTideViolationCode::SameHostSubstitution));
    }

    // Valid RFC 1123 hostnames and routable IPv6 ULA endpoints must remain accepted.
    let valid_dns_and_v6 = vec![StageEvidenceObservation {
        stage_id: "valid-dns-and-v6".to_owned(),
        status: StageExecutionStatus::Passed,
        provenance: EvidenceProvenanceClass::FreshPhysicalHost,
        executable: "/usr/local/bin/aspen-fabric-probe".to_owned(),
        host_endpoints: vec![
            endpoint("host-a", "node-a.tailnet.ts.net:443"),
            endpoint("host-b", "[fd7a:115c:a1e0::1]:9100"),
        ],
        non_claims: vec!["does not prove kernel hardware ECC".to_owned()],
    }];
    let valid_verdict = evaluate_rising_tide_promotion_gate(&gate, &valid_dns_and_v6);
    assert!(valid_verdict.is_promoted());
    assert_eq!(valid_verdict.distinct_physical_host_count, 2);
    assert_eq!(valid_verdict.distinct_routable_address_count, 2);
}

#[test]
fn negative_ipv4_mapped_ipv6_same_ip_substitution_fails_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(2);
    let observations = vec![StageEvidenceObservation {
        stage_id: "ipv4-mapped-v6-spoof".to_owned(),
        status: StageExecutionStatus::Passed,
        provenance: EvidenceProvenanceClass::FreshPhysicalHost,
        executable: "/usr/local/bin/aspen-fabric-probe".to_owned(),
        host_endpoints: vec![
            endpoint("host-a", "10.42.0.10:9100"),
            endpoint("host-b", "[::ffff:10.42.0.10]:9200"),
        ],
        non_claims: vec!["IPv4-mapped IPv6 of the same host IP is not a second host".to_owned()],
    }];

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

    assert!(!verdict.is_promoted());
    assert_eq!(verdict.distinct_physical_host_count, 2);
    assert_eq!(verdict.distinct_routable_address_count, 1);
    assert!(verdict.has_violation(RisingTideViolationCode::SameHostSubstitution));
}

#[test]
fn negative_shell_and_python_glue_executables_fail_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);
    let forbidden_executables = [
        "/bin/bash",
        "deploy.sh",
        "counter-flow.py",
        "/bin/sh",
        "sh",
        "/usr/bin/python",
        "/usr/bin/python3",
        "python3.12",
        "/usr/bin/env bash",
        "/usr/bin/env -S python3",
        "/usr/bin/env -u FOO bash",
        "/usr/bin/env -C /tmp sh",
        "/usr/bin/env --unset FOO --chdir /tmp BAR=1 /usr/bin/python3",
        "/usr/bin/env -iu FOO bash",
        "/usr/bin/env -f /etc/env sh",
        "/usr/bin/env --block-signal=SIGINT bash",
        "/usr/bin/env --block-signal /bin/bash /usr/local/bin/probe",
        "/usr/bin/env --split-string=bash",
        "/usr/bin/env --split-string=\"-u FOO bash\"",
        "/usr/bin/env --split-string=\"FOO=1 bash\"",
        "/usr/bin/env -Sbash /usr/local/bin/probe",
        "/usr/bin/env -iSbash /usr/local/bin/probe",
        "/usr/bin/env -S \"-u FOO bash\"",
        "   ",
    ];

    for executable in forbidden_executables {
        let mut observations = valid_three_host_observations();
        stage_mut(&mut observations, 0).executable = executable.to_owned();

        let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

        assert!(!verdict.is_promoted(), "executable `{executable}` must be rejected when forbid_shell_glue is true");
        let violation = sole_violation(&verdict);
        assert_eq!(violation.code, RisingTideViolationCode::ShellGlueForbidden);
        assert_eq!(violation.code.as_code(), "E_RT_SHELL_GLUE_FORBIDDEN");
    }

    // Compiled Rust binaries whose names happen to end in `sh` or `py`, or `env`-wrapped compiled
    // binaries, must NOT be falsely rejected.
    for allowed in [
        "/nix/store/abcd-aspen-fabric-probe/bin/aspen-fabric-probe",
        "/usr/bin/env -u FOO /nix/store/abcd-aspen-fabric-probe/bin/aspen-fabric-probe",
        "/usr/bin/env --block-signal /nix/store/abcd-aspen-fabric-probe/bin/aspen-fabric-probe",
        "/usr/local/bin/publish",
        "target/release/flash",
        "target/release/copy",
    ] {
        assert!(
            !is_forbidden_shell_glue_executable(allowed),
            "compiled binary `{allowed}` must not be misclassified as shell glue",
        );
    }
}

#[test]
fn negative_failed_or_skipped_stage_prevents_promotion() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);

    for non_passed in [
        StageExecutionStatus::Failed,
        StageExecutionStatus::Skipped,
        StageExecutionStatus::Cancelled,
        StageExecutionStatus::TimedOut,
        StageExecutionStatus::Pending,
    ] {
        let mut observations = valid_three_host_observations();
        stage_mut(&mut observations, 2).status = non_passed;

        let verdict = evaluate_rising_tide_promotion_gate(&gate, &observations);

        assert!(
            !verdict.is_promoted(),
            "stage status `{non_passed}` must block promotion when fail_closed_on_stage_error is true",
        );
        let violation = sole_violation(&verdict);
        assert_eq!(violation.code, RisingTideViolationCode::StageFailedNoPromotion);
        assert_eq!(violation.code.as_code(), "E_RT_STAGE_FAILED_NO_PROMOTION");
        assert_eq!(violation.stage_id.as_deref(), Some("fabric-probe-gamma"));
    }
}

#[test]
fn negative_empty_or_blank_non_claims_fail_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);

    let mut empty_claims = valid_three_host_observations();
    stage_mut(&mut empty_claims, 1).non_claims.clear();
    let verdict = evaluate_rising_tide_promotion_gate(&gate, &empty_claims);
    assert!(!verdict.is_promoted());
    let violation = sole_violation(&verdict);
    assert_eq!(violation.code, RisingTideViolationCode::MissingNonClaims);
    assert_eq!(violation.code.as_code(), "E_RT_MISSING_NON_CLAIMS");

    let mut blank_claims = valid_three_host_observations();
    stage_mut(&mut blank_claims, 1).non_claims = vec!["   ".to_owned()];
    let blank_verdict = evaluate_rising_tide_promotion_gate(&gate, &blank_claims);
    assert!(!blank_verdict.is_promoted());
    let blank_violation = sole_violation(&blank_verdict);
    assert_eq!(blank_violation.code, RisingTideViolationCode::MissingNonClaims);
}

#[test]
fn negative_empty_stage_set_fails_closed() {
    let gate = RisingTidePromotionGate::fresh_multi_host(3);

    let verdict = evaluate_rising_tide_promotion_gate(&gate, &[]);

    assert!(!verdict.is_promoted());
    assert_eq!(verdict.observed_stage_count, 0);
    let violation = sole_violation(&verdict);
    assert_eq!(violation.code, RisingTideViolationCode::EmptyStageSet);
    assert_eq!(violation.code.as_code(), "E_RT_EMPTY_STAGE_SET");
}

#[test]
fn negative_unknown_json_fields_are_rejected_and_violation_codes_roundtrip() {
    let gate_with_unknown = r#"{
        "required_provenance": "fresh_physical_host",
        "min_distinct_physical_hosts": 3,
        "forbid_shell_glue": true,
        "require_non_claims": true,
        "fail_closed_on_stage_error": true,
        "unexpected_bypass": true
    }"#;
    assert!(serde_json::from_str::<RisingTidePromotionGate>(gate_with_unknown).is_err());

    let observation_with_unknown = r#"{
        "stage_id": "probe",
        "status": "passed",
        "provenance": "fresh_physical_host",
        "executable": "/usr/bin/probe",
        "host_endpoints": [],
        "non_claims": ["non-claim"],
        "extra_field": "nope"
    }"#;
    assert!(serde_json::from_str::<StageEvidenceObservation>(observation_with_unknown).is_err());

    let endpoint_with_unknown = r#"{
        "physical_host_id": "host-a",
        "routable_address": "10.0.0.1:9000",
        "spoofed": true
    }"#;
    assert!(serde_json::from_str::<HostEndpointObservation>(endpoint_with_unknown).is_err());

    let violation_with_unknown = r#"{
        "code": "E_RT_CASSETTE_REPLAY_NOT_FRESH",
        "detail": "replayed",
        "extra": 1
    }"#;
    assert!(serde_json::from_str::<RisingTideViolation>(violation_with_unknown).is_err());

    let verdict = evaluate_rising_tide_promotion_gate(&RisingTidePromotionGate::fresh_multi_host(3), &[]);
    let encoded = serde_json::to_string(&verdict).expect("verdict serializes");
    assert!(encoded.contains("\"E_RT_EMPTY_STAGE_SET\""));
    let decoded: RisingTideGateVerdict = serde_json::from_str(&encoded).expect("verdict deserializes");
    assert_eq!(decoded, verdict);
}
