//! End-to-end client↔server and negative security tests for `LiveServingOwnerPort`
//! over `lattice.serving-binding.v1` supporting `mesh-llm`, `vllm`, `llamacpp-rpc`,
//! `lemonade`, `omarchy-mlx`, and `tt-model-owner`.

use std::io::Read;
use std::io::Write;

use lattice::execution_binding::core::admission::Decision as Admission;
use lattice::execution_binding::core::admission::ProviderReading;
use lattice::execution_binding::core::admission::admit;
use lattice::execution_binding::core::admission::bound::Admitted;
use lattice::execution_binding::core::request::AttemptContext;
use lattice::execution_binding::core::request::ComputeDeclaration;
use lattice::execution_binding::core::request::ComputeRequirement;
use lattice::execution_binding::core::request::DECLARATION_SCHEMA as BINDING_SCHEMA;
use lattice::execution_binding::core::request::Declaration as BindingDeclaration;
use lattice::execution_binding::core::request::ModelRequirement;
use lattice::execution_binding::core::request::NamedRoute;
use lattice::execution_binding::core::request::RouteDeclaration;
use lattice::execution_binding::core::request::WorkerRequirement;
use lattice::execution_binding::core::serving::Attribution;
use lattice::execution_binding::core::serving::CapacityRule;
use lattice::execution_binding::core::serving::DECLARATION_SCHEMA;
use lattice::execution_binding::core::serving::Declaration;
use lattice::execution_binding::core::serving::IdentityRule;
use lattice::execution_binding::core::serving::Privacy;
use lattice::execution_binding::core::serving::Profile;
use lattice::execution_binding::core::serving::ReplicaRule;
use lattice::execution_binding::core::serving::Requirements;
use lattice::execution_binding::core::serving::Route;
use lattice::execution_binding::core::serving::live::LiveServingPolicy;
use lattice::execution_binding::core::serving::live::ServingBackend;
use lattice::execution_binding::core::serving::live::TokenEnvelopeLimit;
use lattice::execution_binding::core::serving::live::WireAttestation;
use lattice::execution_binding::core::serving::live::WireCapabilities;
use lattice::execution_binding::core::serving::live::WireCapability;
use lattice::execution_binding::core::serving::live::WireLocality;
use lattice::execution_binding::core::serving::live::WireReadiness;
use lattice::execution_binding::core::serving::record::Evidence;
use lattice::execution_binding::core::serving::record::OutcomeClass;
use lattice::execution_binding::serving::LiveServingConfig;
use lattice::execution_binding::serving::LiveServingOwnerPort;
use lattice::execution_binding::serving::LiveServingOwnerServer;
use lattice::execution_binding::serving::MemorySink;
use lattice::execution_binding::serving::OwnerPort;
use lattice::execution_binding::serving::ServingEndpoint;
use lattice::execution_binding::serving::SnapshotQuery;
use lattice::execution_binding::serving::SnapshotReply;
use lattice::execution_binding::serving::gate::Checks;
use lattice::execution_binding::serving::gate::Decision;
use lattice::execution_binding::serving::gate::ResponseFacts;
use lattice::execution_binding::serving::gate::Session;
use lattice::execution_binding::serving::gate::Upstream;
use lattice::execution_binding::serving::live::LiveRouteEntry;
use lattice::execution_binding::serving::live::LiveServingRouteTable;

const CONFIG_REF: &str = "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ROUTE_REF: &str = "blake3:1111111111111111111111111111111111111111111111111111111111111111";
const MODEL_ID: &str = "qwen3-coder-32b";

const ALL_CAPS: WireCapabilities = WireCapabilities {
    text: WireCapability::Supported,
    tools: WireCapability::Supported,
    streaming: WireCapability::Supported,
    structured_output: WireCapability::Supported,
    developer_role: WireCapability::Supported,
};

const OK_CHECKS: Checks = Checks {
    is_exact_model: true,
    is_within_budget: true,
    is_current: true,
};

fn bound_attempt(service_id: &str, privacy: Privacy, input_tokens: u32, output_tokens: u32) -> Admitted {
    let serving = Declaration {
        schema: DECLARATION_SCHEMA.into(),
        profile: Profile {
            profile_id: "live-serving-observed-v1".into(),
            identity_rule: IdentityRule::ObservedRequired,
            capacity_rule: CapacityRule::KnownRequired,
            replica_rule: ReplicaRule::SameModelAllowed,
            max_snapshot_age_ticks: 30,
        },
        privacy,
        attribution: Attribution::NotApportioned {},
        routes: vec![Route {
            name: "primary".into(),
            service_id: service_id.into(),
            endpoint_identity: format!("endpoint:{service_id}"),
            model_id: MODEL_ID.into(),
            configuration_ref: CONFIG_REF.into(),
            requirements: Requirements {
                needs_tools: true,
                needs_streaming: true,
                needs_structured_output: false,
                needs_developer_role: false,
                input_tokens,
                output_tokens,
            },
        }],
        stop_on_overrun: false,
    };
    let declaration = BindingDeclaration {
        schema: BINDING_SCHEMA.into(),
        compute: ComputeDeclaration::HostLocal {},
        model_routes: RouteDeclaration::Routes {
            routes: vec![NamedRoute {
                name: "primary".into(),
                route_identity: ROUTE_REF.into(),
            }],
        },
        serving: Some(serving),
    };
    let requirement = WorkerRequirement {
        compute: ComputeRequirement::HostLocal {},
        model: ModelRequirement::Routes {
            names: vec!["primary".into()],
        },
    };
    let attempt = AttemptContext {
        work_id: "work-live-serving",
        attempt_id: "attempt-live-1",
        fence: 4,
        envelope_identity: "env-live-1",
        profile_revision: "rev-live-1",
    };
    match admit(&declaration, &requirement, attempt, ProviderReading::NotRead) {
        Admission::Admitted(admitted) => *admitted,
        other => panic!("expected admitted binding, got {other:?}"),
    }
}

fn route_entry(
    backend: ServingBackend,
    service_id: &str,
    locality: WireLocality,
    max_context_tokens: u32,
    max_output_tokens: u32,
) -> LiveRouteEntry {
    LiveRouteEntry {
        backend,
        service_id: service_id.into(),
        endpoint_identity: format!("endpoint:{service_id}"),
        deployment_id: format!("deploy-{service_id}"),
        deployment_generation: 1,
        locality,
        model_id: MODEL_ID.into(),
        configuration_ref: CONFIG_REF.into(),
        attestation: WireAttestation::Observed,
        readiness: WireReadiness::Ready,
        capabilities: ALL_CAPS,
        max_context_tokens,
        max_output_tokens,
        available_slots: 4,
        replica: Some("replica-0".into()),
        resource_consumer_ref: Some(format!("consumer-{}", backend.as_str())),
        admission_epoch: 1,
        policy_generation: None,
        is_revoked: false,
        observed_tick: 100,
        valid_until_tick: 160,
    }
}

#[cfg(unix)]
#[test]
fn live_serving_owner_admits_all_six_backends_over_real_unix_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("serving.sock");
    let mut table = LiveServingRouteTable::new("live-owner".into(), 1, 105);

    let backends = ServingBackend::all();
    assert_eq!(backends.len(), 6);
    for backend in backends {
        let svc = format!("svc-{}", backend.as_str());
        table.register_route(route_entry(backend, &svc, WireLocality::Local, 8_192, 1_024));
    }
    let server = LiveServingOwnerServer::spawn_unix(sock, table).expect("spawn serving unix server");

    for backend in backends {
        let svc = format!("svc-{}", backend.as_str());
        let policy = LiveServingPolicy::new(
            Privacy::LocalOnly,
            30,
            vec![backend],
            TokenEnvelopeLimit::new(4_096, 1_024, 8_192).expect("envelope"),
        )
        .expect("policy");
        let cfg = LiveServingConfig::with_defaults(server.endpoint(), policy).expect("cfg");
        let mut port = LiveServingOwnerPort::new(cfg).expect("port");
        let admitted = bound_attempt(&svc, Privacy::LocalOnly, 2_000, 512);
        let mut sink = MemorySink::default();
        let mut session = Session::new(&admitted, "worker-inc-1", &mut port, &mut sink).expect("session");
        let ticket = match session.admit("primary", OK_CHECKS).expect("admit") {
            Decision::Dispatch(ticket) => ticket,
            Decision::Refused(record) => {
                panic!("backend {} unexpectedly refused: {:?}", backend.as_str(), record.outcome)
            }
        };
        let record = session
            .settle(
                *ticket,
                Upstream::Responded(ResponseFacts {
                    model: Some(MODEL_ID.into()),
                    input_tokens: Some(150),
                    output_tokens: Some(50),
                    provider_receipt: Some(format!("rcpt-{}", backend.as_str())),
                }),
            )
            .expect("settle");
        assert_eq!(record.outcome.class, OutcomeClass::Completed);
        assert_eq!(record.evidence, Evidence::LiveEndpoint, "live port produces LiveEndpoint evidence");
        assert_eq!(record.service_id, svc);
    }

    server.shutdown();
}

#[test]
fn live_serving_owner_enforces_privacy_band_and_token_envelope_fail_closed() {
    let mut table = LiveServingRouteTable::new("live-owner".into(), 1, 105);
    table.register_route(route_entry(
        ServingBackend::Vllm,
        "svc-remote-vllm",
        WireLocality::HostedRemote,
        8_192,
        1_024,
    ));
    table.register_route(route_entry(ServingBackend::OmarchyMlx, "svc-local-mlx", WireLocality::Local, 8_192, 1_024));

    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("loopback");
    let server = LiveServingOwnerServer::spawn_loopback_tcp(bind, table).expect("spawn tcp");

    // 1. Privacy band LocalOnly refuses HostedRemote route fail-closed!
    let local_policy = LiveServingPolicy::new(
        Privacy::LocalOnly,
        30,
        ServingBackend::all().to_vec(),
        TokenEnvelopeLimit::new(4_096, 1_024, 8_192).expect("env"),
    )
    .expect("policy");
    let mut local_port =
        LiveServingOwnerPort::new(LiveServingConfig::with_defaults(server.endpoint(), local_policy).expect("cfg"))
            .expect("port");
    let admitted_remote = bound_attempt("svc-remote-vllm", Privacy::LocalOnly, 1_000, 256);
    let mut sink = MemorySink::default();
    let mut session = Session::new(&admitted_remote, "inc-1", &mut local_port, &mut sink).expect("session");
    let refused = match session.admit("primary", OK_CHECKS).expect("decision") {
        Decision::Refused(record) => record,
        Decision::Dispatch(_) => panic!("HostedRemote must never dispatch under LocalOnly"),
    };
    drop(session);
    assert_eq!(refused.outcome.class, OutcomeClass::NotDispatched);
    assert_eq!(refused.outcome.detail.as_deref(), Some("privacy-denied"));
    assert!(sink.intents.is_empty());

    // 2. Token-usage envelope ceiling refuses oversized request fail-closed!
    let tight_policy = LiveServingPolicy::new(
        Privacy::LocalOnly,
        30,
        vec![ServingBackend::OmarchyMlx],
        TokenEnvelopeLimit::new(500, 200, 600).expect("tight env"),
    )
    .expect("tight policy");
    let mut tight_port =
        LiveServingOwnerPort::new(LiveServingConfig::with_defaults(server.endpoint(), tight_policy).expect("cfg"))
            .expect("port");
    let admitted_over_envelope = bound_attempt("svc-local-mlx", Privacy::LocalOnly, 1_000, 300);
    let mut sink2 = MemorySink::default();
    let mut session2 = Session::new(&admitted_over_envelope, "inc-2", &mut tight_port, &mut sink2).expect("session2");
    let refused2 = match session2.admit("primary", OK_CHECKS).expect("decision2") {
        Decision::Refused(record) => record,
        Decision::Dispatch(_) => panic!("request exceeding token envelope must be refused"),
    };
    drop(session2);
    assert_eq!(refused2.outcome.class, OutcomeClass::NotDispatched);
    assert_eq!(refused2.outcome.label, "policy-denied");
    assert!(sink2.intents.is_empty());

    server.shutdown();
}

#[test]
fn live_serving_owner_rejects_missing_revoked_stale_disallowed_and_corrupt_assertions() {
    let mut table = LiveServingRouteTable::new("live-owner".into(), 1, 105);
    table.register_route(route_entry(ServingBackend::TtModelOwner, "svc-tt", WireLocality::Local, 8_192, 1_024));
    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("loopback");
    let server = LiveServingOwnerServer::spawn_loopback_tcp(bind, table).expect("spawn tcp");

    let policy = LiveServingPolicy::new(
        Privacy::LocalOnly,
        30,
        vec![ServingBackend::TtModelOwner],
        TokenEnvelopeLimit::new(4_096, 1_024, 8_192).expect("env"),
    )
    .expect("policy");
    let mut port = LiveServingOwnerPort::new(LiveServingConfig::with_defaults(server.endpoint(), policy).expect("cfg"))
        .expect("port");

    // Missing service -> Unavailable.
    let missing = port.observe_snapshot(&SnapshotQuery {
        attempt_id: "att-1".into(),
        route_name: "primary".into(),
        service_id: "svc-does-not-exist".into(),
    });
    assert_eq!(missing, SnapshotReply::Unavailable);

    // Disallowed backend -> PortIssue.
    let wrong_backend_policy = LiveServingPolicy::new(
        Privacy::LocalOnly,
        30,
        vec![ServingBackend::Lemonade],
        TokenEnvelopeLimit::new(4_096, 1_024, 8_192).expect("env"),
    )
    .expect("policy");
    let mut wrong_backend_port = LiveServingOwnerPort::new(
        LiveServingConfig::with_defaults(server.endpoint(), wrong_backend_policy).expect("cfg"),
    )
    .expect("port");
    assert_eq!(
        wrong_backend_port.observe_snapshot(&SnapshotQuery {
            attempt_id: "att-1".into(),
            route_name: "primary".into(),
            service_id: "svc-tt".into(),
        }),
        SnapshotReply::PortIssue
    );

    // Stale snapshot (now_tick past valid_until_tick=160) -> PortIssue fail-closed.
    server.table().lock().set_now_tick(Some(165));
    assert_eq!(
        port.observe_snapshot(&SnapshotQuery {
            attempt_id: "att-1".into(),
            route_name: "primary".into(),
            service_id: "svc-tt".into(),
        }),
        SnapshotReply::PortIssue
    );

    // Missing freshness tick -> PortIssue fail-closed.
    server.table().lock().set_now_tick(None);
    assert_eq!(
        port.observe_snapshot(&SnapshotQuery {
            attempt_id: "att-1".into(),
            route_name: "primary".into(),
            service_id: "svc-tt".into(),
        }),
        SnapshotReply::PortIssue
    );

    // Fresh again, then revoked -> PortIssue fail-closed!
    server.table().lock().set_now_tick(Some(105));
    server.table().lock().revoke_service("svc-tt");
    assert_eq!(
        port.observe_snapshot(&SnapshotQuery {
            attempt_id: "att-1".into(),
            route_name: "primary".into(),
            service_id: "svc-tt".into(),
        }),
        SnapshotReply::PortIssue
    );

    server.shutdown();

    // Rogue corrupt-JSON server -> PortIssue, zero panics!
    let rogue = std::net::TcpListener::bind("127.0.0.1:0").expect("bind rogue");
    let rogue_addr = rogue.local_addr().expect("addr");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = rogue.accept().expect("accept");
        let mut hdr = [0_u8; 4];
        if stream.read_exact(&mut hdr).is_ok() {
            let len = u32::from_be_bytes(hdr) as usize;
            let mut sink = vec![0_u8; len.min(65_536)];
            let _read = stream.read_exact(&mut sink);
        }
        let garbage = b"not-json";
        let _w1 = stream.write_all(&(garbage.len() as u32).to_be_bytes());
        let _w2 = stream.write_all(garbage);
    });
    let rogue_policy = LiveServingPolicy::new(
        Privacy::RemoteAllowed,
        30,
        ServingBackend::all().to_vec(),
        TokenEnvelopeLimit::new(4_096, 1_024, 8_192).expect("env"),
    )
    .expect("policy");
    let mut rogue_port = LiveServingOwnerPort::new(
        LiveServingConfig::with_defaults(ServingEndpoint::LoopbackTcp(rogue_addr), rogue_policy).expect("cfg"),
    )
    .expect("port");
    assert_eq!(
        rogue_port.observe_snapshot(&SnapshotQuery {
            attempt_id: "att-1".into(),
            route_name: "primary".into(),
            service_id: "svc-tt".into(),
        }),
        SnapshotReply::PortIssue
    );
    handle.join().expect("join rogue");
}

#[cfg(unix)]
#[test]
fn live_serving_owner_refuses_symlink_socket_and_non_loopback_tcp() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("real.sock");
    let link = dir.path().join("link.sock");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let policy = LiveServingPolicy::new(
        Privacy::LocalOnly,
        30,
        ServingBackend::all().to_vec(),
        TokenEnvelopeLimit::new(4_096, 1_024, 8_192).expect("env"),
    )
    .expect("policy");
    assert!(LiveServingConfig::with_defaults(ServingEndpoint::UnixSocket(link), policy.clone()).is_err());

    let public_ip: std::net::SocketAddr = "198.51.100.5:8080".parse().expect("addr");
    assert!(LiveServingConfig::with_defaults(ServingEndpoint::LoopbackTcp(public_ip), policy.clone()).is_err());

    // Symlink two directories up (ancestor walk) refused fail-closed!
    let real_parent = dir.path().join("real-parent");
    let nested_dir = real_parent.join("nested");
    std::fs::create_dir_all(&nested_dir).expect("mkdir nested");
    let link_parent = dir.path().join("link-parent");
    std::os::unix::fs::symlink(&real_parent, &link_parent).expect("symlink parent");
    let deep_sock = link_parent.join("nested").join("serving.sock");
    assert!(LiveServingConfig::with_defaults(ServingEndpoint::UnixSocket(deep_sock), policy).is_err());
}

#[test]
fn live_serving_port_new_enforces_config_and_server_enforces_fresh_grants_and_policy_generation() {
    // 1. Manually constructed invalid config/policy rejected inside LiveServingOwnerPort::new!
    let bad_policy = LiveServingPolicy {
        privacy: Privacy::LocalOnly,
        max_snapshot_age_ticks: 0,
        allowed_backends: vec![],
        token_envelope: TokenEnvelopeLimit {
            max_input_tokens: 10,
            max_output_tokens: 0,
            max_context_tokens: 10,
        },
    };
    let bad_cfg = LiveServingConfig {
        endpoint: ServingEndpoint::LoopbackTcp("127.0.0.1:8080".parse().expect("addr")),
        policy: bad_policy,
        io_timeout_ms: 0,
        max_frame_bytes: 999_999,
    };
    assert!(LiveServingOwnerPort::new(bad_cfg).is_err());

    // 2. Server handle_admit fails closed when now_tick is None or expired WITHOUT decrementing slots,
    //    issues grants from now_tick (never pre-expired), and handle_recheck propagates
    //    policy_generation!
    let mut table = LiveServingRouteTable::new("live-owner".into(), 1, 145);
    let mut entry = route_entry(ServingBackend::MeshLlm, "svc-mesh", WireLocality::Local, 8_192, 1_024);
    entry.available_slots = 1;
    entry.policy_generation = Some(7);
    entry.observed_tick = 100;
    entry.valid_until_tick = 160;
    table.register_route(entry);

    let admit_req = || lattice::execution_binding::core::serving::live::LiveServingRequest::AdmitRequest {
        schema: DECLARATION_SCHEMA.into(),
        request_id: "req-1".into(),
        service_id: "svc-mesh".into(),
        deployment_id: "deploy-svc-mesh".into(),
        deployment_generation: 1,
        model_id: MODEL_ID.into(),
        configuration_ref: CONFIG_REF.into(),
        input_tokens: 200,
        output_tokens: 100,
        replica: Some("replica-0".into()),
        policy_generation: Some(7),
    };

    // Missing now_tick -> rejected without consuming the 1 available slot!
    table.set_now_tick(None);
    assert!(matches!(
        table.handle_request(admit_req()),
        lattice::execution_binding::core::serving::live::LiveServingReply::Admit {
            decision: lattice::execution_binding::core::serving::live::WireAdmitDecision::Rejected { .. },
            ..
        }
    ));

    // Expired now_tick (160 >= valid_until_tick 160) -> rejected without consuming the 1 slot!
    table.set_now_tick(Some(160));
    assert!(matches!(
        table.handle_request(admit_req()),
        lattice::execution_binding::core::serving::live::LiveServingReply::Admit {
            decision: lattice::execution_binding::core::serving::live::WireAdmitDecision::Rejected { .. },
            ..
        }
    ));

    // Fresh now_tick = 145 (> observed_tick + 30!): slot is STILL intact, and grant is issued
    // from issued_tick = 145 with valid_until_tick = min(145 + 30, 160) = 160 (NOT pre-expired 130)!
    table.set_now_tick(Some(145));
    let grant = match table.handle_request(admit_req()) {
        lattice::execution_binding::core::serving::live::LiveServingReply::Admit {
            decision: lattice::execution_binding::core::serving::live::WireAdmitDecision::Granted(grant),
            ..
        } => grant,
        other => panic!("expected fresh Granted, got {other:?}"),
    };
    assert_eq!(grant.issued_tick, 145);
    assert_eq!(grant.valid_until_tick, 160);
    assert_eq!(grant.policy_generation, Some(7));

    // handle_recheck propagates policy_generation = Some(7) instead of hardcoding None!
    let recheck = table.handle_request(lattice::execution_binding::core::serving::live::LiveServingRequest::Recheck {
        schema: DECLARATION_SCHEMA.into(),
        request_id: "req-1".into(),
        service_id: "svc-mesh".into(),
        deployment_id: "deploy-svc-mesh".into(),
        deployment_generation: 1,
        model_id: MODEL_ID.into(),
        configuration_ref: CONFIG_REF.into(),
        policy_generation: Some(7),
    });
    match recheck {
        lattice::execution_binding::core::serving::live::LiveServingReply::Recheck { current, .. } => {
            assert_eq!(current.policy_generation, Some(7));
        }
        other => panic!("expected Recheck, got {other:?}"),
    }
}
