//! End-to-end client↔server and negative security tests for the live
//! `AspenComputeAllocationPort` (`observe`, `reserve`, `renew`, `release`).

use std::io::Read;
use std::io::Write;

use lattice::execution_binding::AllocationLifecycleReply;
use lattice::execution_binding::AllocationQuery;
use lattice::execution_binding::AllocationReply;
use lattice::execution_binding::AspenComputeAllocationPort;
use lattice::execution_binding::AspenEndpoint;
use lattice::execution_binding::AspenPortConfig;
use lattice::execution_binding::ComputeAllocationLifecyclePort;
use lattice::execution_binding::ComputeAllocationPort;
use lattice::execution_binding::PortIssueKind;
use lattice::execution_binding::aspen::AspenComputeServer;
use lattice::execution_binding::aspen::AspenHostOffer;
use lattice::execution_binding::aspen::AspenLedger;
use lattice::execution_binding::aspen::AspenPoolCapacity;
use lattice::execution_binding::core::lifecycle::MutationRejection;
use lattice::execution_binding::core::lifecycle::ReleaseAllocationRequest;
use lattice::execution_binding::core::lifecycle::RenewAllocationRequest;
use lattice::execution_binding::core::lifecycle::ReserveAllocationRequest;
use lattice::execution_binding::core::model::AllocationKind;
use lattice::execution_binding::core::model::Claim;
use lattice::execution_binding::core::model::Enforcement;
use lattice::execution_binding::core::model::Granularity;
use lattice::execution_binding::core::model::Health;
use lattice::execution_binding::core::model::LabelAuthority;
use lattice::execution_binding::core::model::OFFER_SCHEMA;
use lattice::execution_binding::core::model::OfferCompatibility;
use lattice::execution_binding::core::model::PoolKind;
use lattice::execution_binding::core::model::RESERVATION_SCHEMA;
use lattice::execution_binding::core::model::ReservationStatus;

fn digest(ch: char) -> String {
    format!("blake3:{}", ch.to_string().repeat(64))
}

fn sample_ledger() -> AspenLedger {
    let mut ledger = AspenLedger::new("aspen-live-port".into(), digest('1'), 100);
    ledger.register_offer(AspenHostOffer {
        host_id: "aspen3".into(),
        host_incarnation: "inc-aspen3-01".into(),
        device_incarnation: "dev-gpu-01".into(),
        revision: 7,
        topology_generation: 3,
        health: Health::Healthy,
        label_authority: LabelAuthority::Authoritative,
        compatibility: OfferCompatibility {
            backend: Some("rocm".into()),
            runtime: Some("vllm".into()),
            architecture: Some("gfx1100".into()),
            topology: Some("single-card".into()),
            qualification_refs: vec![digest('2')],
        },
        qualification_refs: vec![digest('2')],
        pools: vec![AspenPoolCapacity {
            pool_id: "pool-vram-0".into(),
            kind: PoolKind::DedicatedMemoryBytes,
            authority_id: "auth-aspen3".into(),
            total_quantity: 24_000,
            reserved_quantity: 0,
        }],
    });
    ledger
}

fn reserve_req(allocation_id: &str, quantity: u64, lease_ticks: u64) -> ReserveAllocationRequest {
    ReserveAllocationRequest {
        schema: RESERVATION_SCHEMA.into(),
        offer_schema: OFFER_SCHEMA.into(),
        allocation_id: allocation_id.into(),
        host_id: "aspen3".into(),
        consumer_id: "worker-l1b".into(),
        operation_id: allocation_id.into(),
        attempt_id: "attempt-1".into(),
        view_id: "view-aspen3".into(),
        grant_ref: digest('3'),
        offer_revision: 7,
        topology_generation: 3,
        owner_generation: 1,
        granularity: Granularity::Chip,
        kind: AllocationKind::Execution,
        enforcement: Enforcement::BackendFenced,
        lease_ticks,
        claims: vec![Claim {
            pool_id: "pool-vram-0".into(),
            quantity,
        }],
        authority_ids: vec!["auth-aspen3".into()],
        serving_allocation_id: None,
    }
}

fn query_for(allocation_id: &str) -> AllocationQuery {
    AllocationQuery {
        allocation_id: allocation_id.into(),
        host_id: "aspen3".into(),
        consumer_id: "worker-l1b".into(),
        attempt_id: "attempt-1".into(),
    }
}

#[cfg(unix)]
#[test]
fn aspen_unix_socket_reserve_observe_renew_release_lifecycle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("aspen.sock");
    let server = AspenComputeServer::spawn_unix(sock.clone(), sample_ledger()).expect("spawn aspen unix server");

    let cfg = AspenPortConfig::with_defaults(server.endpoint()).expect("config");
    let mut port = AspenComputeAllocationPort::new(cfg).expect("port");

    // Not found before reservation.
    assert_eq!(port.observe_allocation(&query_for("alloc-1")).expect("observe"), AllocationReply::NotFound);

    // Reserve 16_000 of 24_000.
    let reserved = match port.reserve_allocation(&reserve_req("alloc-1", 16_000, 50)).expect("reserve") {
        AllocationLifecycleReply::Active(obs) => obs,
        other => panic!("expected Active observation, got {other:?}"),
    };
    assert_eq!(reserved.allocation.status, ReservationStatus::Active);
    assert_eq!(reserved.allocation.valid_until, 150);
    assert_eq!(reserved.allocation.owner_generation, 1);
    assert_eq!(reserved.producer.reservation_schema, RESERVATION_SCHEMA);
    assert_eq!(reserved.producer.offer_schema, OFFER_SCHEMA);

    // Observe returns the active reservation.
    let observed = match port.observe_allocation(&query_for("alloc-1")).expect("observe") {
        AllocationReply::Observed(obs) => obs,
        other => panic!("expected Observed, got {other:?}"),
    };
    assert_eq!(observed.allocation.id, "alloc-1");
    assert_eq!(observed.allocation.valid_until, 150);

    // Renew extends lease and bumps owner_generation 1 -> 2.
    let renewed = match port
        .renew_allocation(&RenewAllocationRequest {
            schema: RESERVATION_SCHEMA.into(),
            allocation_id: "alloc-1".into(),
            host_id: "aspen3".into(),
            consumer_id: "worker-l1b".into(),
            attempt_id: "attempt-1".into(),
            expected_owner_generation: 1,
            additional_lease_ticks: 75,
        })
        .expect("renew")
    {
        AllocationLifecycleReply::Active(obs) => obs,
        other => panic!("expected renewed Active, got {other:?}"),
    };
    assert_eq!(renewed.allocation.valid_until, 225);
    assert_eq!(renewed.allocation.owner_generation, 2);

    // Release frees capacity and marks allocation Released (unfenced).
    let released = match port
        .release_allocation(&ReleaseAllocationRequest {
            schema: RESERVATION_SCHEMA.into(),
            allocation_id: "alloc-1".into(),
            host_id: "aspen3".into(),
            consumer_id: "worker-l1b".into(),
            attempt_id: "attempt-1".into(),
            expected_owner_generation: 2,
            reason: "attempt-complete".into(),
        })
        .expect("release")
    {
        AllocationLifecycleReply::Released(obs) => obs,
        other => panic!("expected Released, got {other:?}"),
    };
    assert_eq!(released.allocation.status, ReservationStatus::Released);
    assert!(!released.readback.row.is_logically_fenced);

    // Freed capacity allows a new 24_000 reservation on the same pool.
    let second = port.reserve_allocation(&reserve_req("alloc-2", 24_000, 40)).expect("second reserve");
    assert!(matches!(second, AllocationLifecycleReply::Active(_)));

    server.shutdown();
}

#[test]
fn aspen_oversubscription_expired_stale_generation_and_non_loopback_rejected() {
    // Non-loopback TCP endpoint refused fail-closed.
    let non_loopback: std::net::SocketAddr = "203.0.113.10:9000".parse().expect("addr");
    assert!(AspenPortConfig::with_defaults(AspenEndpoint::LoopbackTcp(non_loopback)).is_err());

    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("loopback");
    let server = AspenComputeServer::spawn_loopback_tcp(bind, sample_ledger()).expect("spawn tcp");
    let cfg = AspenPortConfig::with_defaults(server.endpoint()).expect("config");
    let mut port = AspenComputeAllocationPort::new(cfg).expect("port");

    // Reserve 20_000 of 24_000 succeeds.
    assert!(matches!(
        port.reserve_allocation(&reserve_req("alloc-a", 20_000, 30)).expect("reserve a"),
        AllocationLifecycleReply::Active(_)
    ));

    // Duplicate allocation ID refused.
    assert!(matches!(
        port.reserve_allocation(&reserve_req("alloc-a", 1_000, 30)).expect("dup"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::AlreadyExists,
            ..
        }
    ));

    // Oversubscription (20_000 + 8_000 > 24_000) refused.
    assert!(matches!(
        port.reserve_allocation(&reserve_req("alloc-b", 8_000, 30)).expect("oversub"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::Oversubscribed,
            ..
        }
    ));

    // Stale owner_generation on renew refused.
    assert!(matches!(
        port.renew_allocation(&RenewAllocationRequest {
            schema: RESERVATION_SCHEMA.into(),
            allocation_id: "alloc-a".into(),
            host_id: "aspen3".into(),
            consumer_id: "worker-l1b".into(),
            attempt_id: "attempt-1".into(),
            expected_owner_generation: 99,
            additional_lease_ticks: 20,
        })
        .expect("stale gen"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::StaleOwnerGeneration,
            ..
        }
    ));

    // Advance logical clock past valid_until (130) -> renew refused as Expired!
    server.ledger().lock().advance_logical_now(131);
    assert!(matches!(
        port.renew_allocation(&RenewAllocationRequest {
            schema: RESERVATION_SCHEMA.into(),
            allocation_id: "alloc-a".into(),
            host_id: "aspen3".into(),
            consumer_id: "worker-l1b".into(),
            attempt_id: "attempt-1".into(),
            expected_owner_generation: 1,
            additional_lease_ticks: 20,
        })
        .expect("expired renew"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::Expired,
            ..
        }
    ));

    server.shutdown();
}

#[test]
fn aspen_corrupt_oversized_and_wrong_schema_replies_fail_closed() {
    let cases: &[(&str, Vec<u8>)] = &[
        ("corrupt-json", {
            let body = b"{not valid json!!!";
            let mut f = (body.len() as u32).to_be_bytes().to_vec();
            f.extend_from_slice(body);
            f
        }),
        ("oversized-header", (1_000_000_u32).to_be_bytes().to_vec()),
        ("wrong-schema-reply", {
            let body = br#"{"status":"observed","observation":{"schema":"wrong.v0"}}"#;
            let mut f = (body.len() as u32).to_be_bytes().to_vec();
            f.extend_from_slice(body);
            f
        }),
    ];

    for (label, raw_reply) in cases {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind rogue");
        let addr = listener.local_addr().expect("addr");
        let reply_bytes = raw_reply.clone();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut header = [0_u8; 4];
            if stream.read_exact(&mut header).is_ok() {
                let len = u32::from_be_bytes(header) as usize;
                let mut sink = vec![0_u8; len.min(65_536)];
                let _read = stream.read_exact(&mut sink);
            }
            let _written = stream.write_all(&reply_bytes);
            let _flush = stream.flush();
        });

        let cfg = AspenPortConfig::with_defaults(AspenEndpoint::LoopbackTcp(addr)).expect("cfg");
        let mut port = AspenComputeAllocationPort::new(cfg).expect("port");
        let err = port.observe_allocation(&query_for("alloc-x")).expect_err(&format!("{label} must fail closed"));
        assert_eq!(err.kind, PortIssueKind::MalformedReply, "{label}: {err:?}");
        thread.join().expect("join rogue");
    }
}

#[cfg(unix)]
#[test]
fn aspen_symlink_refusal_and_store_file_readback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/execution-binding/observations/positive/agent-a-1-active.json");
    let store_file = dir.path().join("observation.json");
    std::fs::copy(&fixture_path, &store_file).expect("copy fixture");

    // Valid store file readback succeeds.
    let cfg = AspenPortConfig::with_defaults(AspenEndpoint::StoreFile(store_file.clone())).expect("cfg");
    let mut port = AspenComputeAllocationPort::new(cfg).expect("port");
    let reply = port
        .observe_allocation(&AllocationQuery {
            allocation_id: "agent-a-1".into(),
            host_id: "host-a".into(),
            consumer_id: "agent-1".into(),
            attempt_id: "attempt-agent-a-1".into(),
        })
        .expect("observe file");
    assert!(matches!(reply, AllocationReply::Observed(_)));

    // Mutations against read-only store file fail closed.
    let err = port
        .reserve_allocation(&reserve_req("alloc-ro", 1_000, 10))
        .expect_err("store file mutation must fail closed");
    assert_eq!(err.kind, PortIssueKind::Transport);

    // Symlink to store file refused fail-closed.
    let link_path = dir.path().join("symlink-obs.json");
    std::os::unix::fs::symlink(&store_file, &link_path).expect("symlink");
    assert!(AspenPortConfig::with_defaults(AspenEndpoint::StoreFile(link_path)).is_err());

    // Symlink to unix socket refused fail-closed.
    let sock_target = dir.path().join("real.sock");
    let sock_link = dir.path().join("link.sock");
    std::os::unix::fs::symlink(&sock_target, &sock_link).expect("symlink sock");
    assert!(AspenPortConfig::with_defaults(AspenEndpoint::UnixSocket(sock_link)).is_err());

    // Symlink two directories up (ancestor walk) refused fail-closed for both socket and store file!
    let real_parent = dir.path().join("real-parent");
    let nested_dir = real_parent.join("nested");
    std::fs::create_dir_all(&nested_dir).expect("mkdir nested");
    let link_parent = dir.path().join("link-parent");
    std::os::unix::fs::symlink(&real_parent, &link_parent).expect("symlink parent");
    let deep_sock = link_parent.join("nested").join("aspen.sock");
    let deep_file = link_parent.join("nested").join("obs.json");
    assert!(AspenPortConfig::with_defaults(AspenEndpoint::UnixSocket(deep_sock)).is_err());
    assert!(AspenPortConfig::with_defaults(AspenEndpoint::StoreFile(deep_file)).is_err());
}

#[test]
fn aspen_port_new_enforces_config_bounds_and_ledger_fences_overflow_revisions_and_missing_clock() {
    // 1. Manually constructed out-of-bounds config is rejected in AspenComputeAllocationPort::new!
    let bad_timeout = AspenPortConfig {
        endpoint: AspenEndpoint::LoopbackTcp("127.0.0.1:9000".parse().expect("addr")),
        io_timeout_ms: 0,
        max_frame_bytes: 1_024,
    };
    assert!(AspenComputeAllocationPort::new(bad_timeout).is_err());
    let bad_frame = AspenPortConfig {
        endpoint: AspenEndpoint::LoopbackTcp("127.0.0.1:9000".parse().expect("addr")),
        io_timeout_ms: 1_000,
        max_frame_bytes: 1_000_000,
    };
    assert!(AspenComputeAllocationPort::new(bad_frame).is_err());

    // 2. is_observation_expired fails closed when provider_logical_now is None.
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/execution-binding/observations/positive/agent-a-1-active.json");
    let mut obs = lattice::execution_binding::core::validation::decode_observation(
        &std::fs::read(fixture_path).expect("read fixture"),
    )
    .expect("valid obs");
    obs.port.provider_logical_now = None;
    assert!(lattice::execution_binding::core::lifecycle::is_observation_expired(&obs));

    // 3. Revision mismatch, topology mismatch, lease overflow (without consuming capacity), duplicate
    //    pool_id offer, and owner_generation u64::MAX overflow all fail closed!
    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("loopback");
    let server = AspenComputeServer::spawn_loopback_tcp(bind, sample_ledger()).expect("spawn tcp");
    let mut port =
        AspenComputeAllocationPort::new(AspenPortConfig::with_defaults(server.endpoint()).expect("cfg")).expect("port");

    // Wrong offer_revision rejected.
    let mut wrong_rev = reserve_req("alloc-rev", 10_000, 30);
    wrong_rev.offer_revision = 99;
    assert!(matches!(
        port.reserve_allocation(&wrong_rev).expect("wrong rev"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::InvalidRequest,
            ..
        }
    ));

    // Wrong topology_generation rejected.
    let mut wrong_topo = reserve_req("alloc-topo", 10_000, 30);
    wrong_topo.topology_generation = 99;
    assert!(matches!(
        port.reserve_allocation(&wrong_topo).expect("wrong topo"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::InvalidRequest,
            ..
        }
    ));

    // Lease overflow rejected BEFORE consuming pool capacity!
    let overflow_lease = reserve_req("alloc-ovf", 24_000, u64::MAX);
    assert!(matches!(
        port.reserve_allocation(&overflow_lease).expect("lease ovf"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::InvalidRequest,
            ..
        }
    ));

    // Full 24_000 pool is STILL free after the failed overflow reserve!
    let mut max_gen = reserve_req("alloc-maxgen", 24_000, 50);
    max_gen.owner_generation = u64::MAX;
    assert!(matches!(
        port.reserve_allocation(&max_gen).expect("reserve maxgen"),
        AllocationLifecycleReply::Active(_)
    ));

    // Renewing or releasing at owner_generation == u64::MAX fails closed on overflow!
    assert!(matches!(
        port.renew_allocation(&RenewAllocationRequest {
            schema: RESERVATION_SCHEMA.into(),
            allocation_id: "alloc-maxgen".into(),
            host_id: "aspen3".into(),
            consumer_id: "worker-l1b".into(),
            attempt_id: "attempt-1".into(),
            expected_owner_generation: u64::MAX,
            additional_lease_ticks: 10,
        })
        .expect("renew maxgen"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::InvalidRequest,
            ..
        }
    ));
    assert!(matches!(
        port.release_allocation(&ReleaseAllocationRequest {
            schema: RESERVATION_SCHEMA.into(),
            allocation_id: "alloc-maxgen".into(),
            host_id: "aspen3".into(),
            consumer_id: "worker-l1b".into(),
            attempt_id: "attempt-1".into(),
            expected_owner_generation: u64::MAX,
            reason: "done".into(),
        })
        .expect("release maxgen"),
        AllocationLifecycleReply::Rejected {
            reason: MutationRejection::InvalidRequest,
            ..
        }
    ));

    // Offer with duplicate pool_id fails closed!
    let mut dup_offer = sample_ledger();
    dup_offer.register_offer(AspenHostOffer {
        host_id: "aspen-dup".into(),
        host_incarnation: "inc-dup".into(),
        device_incarnation: "dev-dup".into(),
        revision: 7,
        topology_generation: 3,
        health: Health::Healthy,
        label_authority: LabelAuthority::Authoritative,
        compatibility: OfferCompatibility {
            backend: Some("rocm".into()),
            runtime: None,
            architecture: None,
            topology: None,
            qualification_refs: vec![digest('2')],
        },
        qualification_refs: vec![digest('2')],
        pools: vec![
            AspenPoolCapacity {
                pool_id: "pool-vram-0".into(),
                kind: PoolKind::DedicatedMemoryBytes,
                authority_id: "auth-aspen3".into(),
                total_quantity: 10_000,
                reserved_quantity: 0,
            },
            AspenPoolCapacity {
                pool_id: "pool-vram-0".into(),
                kind: PoolKind::DedicatedMemoryBytes,
                authority_id: "auth-aspen3".into(),
                total_quantity: 10_000,
                reserved_quantity: 0,
            },
        ],
    });
    let mut dup_req = reserve_req("alloc-dup-pool", 1_000, 10);
    dup_req.host_id = "aspen-dup".into();
    let reply =
        dup_offer.handle_request(lattice::execution_binding::core::lifecycle::AspenPortRequest::Reserve(dup_req));
    assert!(matches!(reply, lattice::execution_binding::core::lifecycle::AspenPortReply::Rejected {
        reason: MutationRejection::HostUnavailable,
        ..
    }));

    server.shutdown();
}
