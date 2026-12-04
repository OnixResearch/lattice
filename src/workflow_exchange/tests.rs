use lattice_workflow_contract::*;
use lattice_workflow_transport::*;

const TEST_MAXIMUM_NODES: u32 = 8;
const TEST_MAXIMUM_EDGES: u32 = 16;
const TEST_MAXIMUM_LOG_REFERENCES: u32 = 8;
const TEST_MAXIMUM_LOG_READ_BYTES: u64 = 4_096;
const TEST_MAXIMUM_TOTAL_LOG_BYTES: u64 = 16_384;
const TEST_FRAME_BYTES: u32 = 1_048_576;
const TEST_LOG_BYTES: u32 = 65_536;
const TEST_CONNECTIONS: u32 = 8;
const TEST_ACTIVE_EXECUTIONS: u32 = 2;
const TEST_DEADLINE_MILLISECONDS: u64 = 5_000;
const TEST_USER_ID: u32 = 1_000;
const TEST_IDENTITY_DIGITS: usize = 64;
const TEST_WORKFLOW: &str = "exchange-test";
const TEST_COMMAND: &str = "printf exchange";
const TEST_SOCKET: &str = "/tmp/lattice-workflow-exchange-test.sock";
/// Upper bound for server startup under heavily loaded hosts; the loop exits as
/// soon as the socket exists or the server thread has already returned.
const SOCKET_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const SOCKET_READY_DELAY_MILLISECONDS: u64 = 10;
const RUNNING_OBSERVATION_ATTEMPTS: usize = 100;
const RUNNING_OBSERVATION_DELAY_MILLISECONDS: u64 = 10;

fn identity(digit: char) -> Identity {
    Identity::new(format!("{BLAKE3_PREFIX}{}", digit.to_string().repeat(TEST_IDENTITY_DIGITS)))
        .expect("test identity is valid")
}

fn label(value: &str) -> Label {
    Label::new(value.to_string()).expect("test label is valid")
}

fn source_value(value: &str) -> SourceValue {
    SourceValue::new(value.to_string()).expect("test source value is valid")
}

fn contract_profile() -> CapabilityProfile {
    CapabilityProfile {
        schema: PROFILE_SCHEMA.to_string(),
        graph_schema: GRAPH_SCHEMA.to_string(),
        platforms: vec![label("linux-x86_64")],
        node_kinds: vec![label("build")],
        effect_classes: vec![EffectClass::Build],
        adapter_kinds: vec![label("local")],
        controls: ControlCapabilities {
            cancel: true,
            pause: true,
            resume: true,
        },
        limits: ContractLimits {
            maximum_nodes: TEST_MAXIMUM_NODES,
            maximum_edges: TEST_MAXIMUM_EDGES,
            maximum_log_references: TEST_MAXIMUM_LOG_REFERENCES,
            maximum_log_read_bytes: TEST_MAXIMUM_LOG_READ_BYTES,
            maximum_total_log_bytes: TEST_MAXIMUM_TOTAL_LOG_BYTES,
        },
        non_claims: lattice_workflow_contract::REQUIRED_NON_CLAIMS.map(str::to_string).to_vec(),
    }
}

fn request(profile: &CapabilityProfile, operation_identity: Identity) -> WorkflowRequest {
    let mut graph = WorkflowGraph {
        schema: GRAPH_SCHEMA.to_string(),
        identity: identity('0'),
        nodes: vec![WorkflowNode {
            id: label("build"),
            kind: label("build"),
            effect_class: EffectClass::Build,
            adapter_kind: label("local"),
            operation_identity,
        }],
        edges: Vec::new(),
    };
    graph.identity = graph_identity(&graph);
    let mut request = WorkflowRequest {
        schema: REQUEST_SCHEMA.to_string(),
        identity: identity('0'),
        idempotency_key: identity('2'),
        profile_identity: profile_identity(profile),
        platform: label("linux-x86_64"),
        kiln: Some(KilnLinkage {
            effect_identity: identity('3'),
            attempt_identity: identity('4'),
            candidate_identity: identity('5'),
            pipeline_revision_identity: identity('6'),
            workflow_policy_identity: identity('7'),
        }),
        consumer_ref: None,
        source: None,
        graph,
        controls: RequestedControls {
            cancel: true,
            pause: true,
            resume: true,
        },
        observation: ObservationPolicy {
            maximum_log_references: TEST_MAXIMUM_LOG_REFERENCES,
            maximum_log_read_bytes: TEST_MAXIMUM_LOG_READ_BYTES,
            maximum_total_log_bytes: TEST_MAXIMUM_TOTAL_LOG_BYTES,
        },
    };
    request.identity = lattice_workflow_contract::request_identity(&request);
    request
}

fn transport_profile() -> TransportProfile {
    TransportProfile {
        schema: TRANSPORT_PROFILE_SCHEMA.to_string(),
        limits: TransportLimits {
            maximum_frame_bytes: TEST_FRAME_BYTES,
            maximum_log_bytes: TEST_LOG_BYTES,
            maximum_connections: TEST_CONNECTIONS,
            read_deadline_milliseconds: TEST_DEADLINE_MILLISECONDS,
            write_deadline_milliseconds: TEST_DEADLINE_MILLISECONDS,
        },
        peers: PeerPolicy {
            allowed_user_ids: vec![TEST_USER_ID],
        },
        non_claims: lattice_workflow_transport::REQUIRED_NON_CLAIMS.map(str::to_string).to_vec(),
    }
}

pub(super) fn fixture(
    command: &str,
) -> (
    tempfile::TempDir,
    crate::store::Store,
    crate::engine::workflow::Workflow,
    CapabilityProfile,
    WorkflowRequest,
    super::HandlerProfile,
) {
    let directory = tempfile::tempdir().expect("temporary directory exists");
    let store = crate::store::Store::new(directory.path().join("lattice.redb")).expect("fixture store opens");
    let mut workflow =
        crate::engine::workflow::Workflow::new(TEST_WORKFLOW, crate::engine::workflow::WorkflowTimestamp::epoch());
    let workflow_node = workflow.add_shell_node("build", command);
    store.save_workflow(&workflow).expect("fixture workflow saves");
    let contract = contract_profile();
    let operation_identity = identity('1');
    let request = request(&contract, operation_identity.clone());
    let facts = super::application::workflow_facts(&workflow).expect("workflow facts are valid");
    let profile = super::HandlerProfile {
        schema: super::HANDLER_PROFILE_SCHEMA.to_string(),
        socket_path: std::path::PathBuf::from(TEST_SOCKET),
        transport: transport_profile(),
        maximum_active_executions: TEST_ACTIVE_EXECUTIONS,
        controls: super::HandlerControls::default(),
        routes: vec![super::WorkflowRoute {
            profile_identity: request.profile_identity.clone(),
            graph_identity: request.graph.identity.clone(),
            workflow_name: TEST_WORKFLOW.to_string(),
            workflow_revision: facts.revision,
            effect_authority: super::EffectAuthorityMode::RouteExact,
            source_binding: super::SourceBindingMode::Unavailable,
            nodes: vec![super::RouteNode {
                request_node_id: request.graph.nodes[0].id.clone(),
                operation_identity,
                workflow_node_id: workflow_node.0,
            }],
        }],
        non_claims: super::REQUIRED_NON_CLAIMS.map(str::to_string).to_vec(),
    };
    (directory, store, workflow, contract, request, profile)
}

fn accepted_from_response(response: ExchangeResponse) -> WorkflowAccepted {
    match response.result {
        ExchangeResult::Success(success) => match *success {
            ExchangeSuccess::Accepted(accepted) => accepted,
            _ => panic!("expected accepted response"),
        },
        ExchangeResult::Rejected(rejection) => panic!("dispatch rejected: {rejection:?}"),
    }
}

fn observed(response: ExchangeResponse) -> ExecutionObservation {
    match response.result {
        ExchangeResult::Success(success) => match *success {
            ExchangeSuccess::Observation(observation) => observation,
            _ => panic!("expected observation response"),
        },
        ExchangeResult::Rejected(rejection) => panic!("observation rejected: {rejection:?}"),
    }
}

// r[verify lattice.workflow_interchange.application_profile]
// r[verify lattice.workflow_interchange.application_profile.scenario.admitted]
// r[verify lattice.workflow_interchange.application_profile.scenario.drift]
#[test]
fn handler_profile_and_exact_route_reject_revision_drift() {
    let (_directory, _store, workflow, _contract, request, mut profile) = fixture(TEST_COMMAND);
    assert_eq!(super::validate_handler_profile(&profile), Ok(()));
    let facts = super::application::workflow_facts(&workflow).expect("workflow facts are valid");
    assert_eq!(super::validate_route(&profile.routes[0], &request, &facts), Ok(()));

    profile.routes[0].workflow_revision = identity('f');
    assert_eq!(
        super::validate_route(&profile.routes[0], &request, &facts),
        Err(super::RouteError::WorkflowRevision)
    );
}

// r[verify lattice.workflow_interchange.application_profile]
// r[verify lattice.workflow_interchange.application_profile.scenario.admitted]
#[test]
fn handler_profile_rejects_advertised_pause_or_resume() {
    let (_directory, _store, _workflow, _contract, _request, mut profile) = fixture(TEST_COMMAND);
    profile.controls.pause = true;
    assert_eq!(super::validate_handler_profile(&profile), Err(super::ProfileError::Controls));
    profile.controls.pause = false;
    profile.controls.resume = true;
    assert_eq!(super::validate_handler_profile(&profile), Err(super::ProfileError::Controls));
    profile.controls.resume = false;
    assert_eq!(super::validate_handler_profile(&profile), Ok(()));
}

#[test]
fn serving_rejects_a_profile_that_advertises_pause() {
    let (_directory, store, _workflow, _contract, _request, mut profile) = fixture(TEST_COMMAND);
    profile.controls.pause = true;
    let result = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default());
    assert!(matches!(result, Err(super::ApplicationError::Profile(_))));
}

// r[verify lattice.workflow_interchange.source_binding]
// r[verify lattice.workflow_interchange.source_binding.scenario.admitted]
// r[verify lattice.workflow_interchange.source_binding.scenario.collision]
// r[verify lattice.workflow_interchange.source_authority]
// r[verify lattice.workflow_interchange.source_authority.scenario.drift]
#[test]
fn source_context_instantiates_exact_shell_environment_and_revision() {
    const SOURCE_REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let command = format!("test \"$LATTICE_SOURCE_REVISION\" = {SOURCE_REVISION}");
    let (_directory, store, mut workflow, contract, mut request, mut profile) = fixture(&command);
    request.source = Some(SourceContext {
        provider: label("radicle"),
        repository: source_value("rad:z2wsvXm5S2sJGvuV1k5JHiwi1PbKE"),
        revision: source_value(SOURCE_REVISION),
    });
    request.identity = lattice_workflow_contract::request_identity(&request);
    profile.routes[0].source_binding = super::SourceBindingMode::ShellEnvironment;
    let route = profile.routes[0].clone();
    let (instantiated, instantiated_revision) =
        super::instantiate_workflow(&route, &request, workflow.clone()).expect("source binding is admitted");
    assert_ne!(instantiated_revision, route.workflow_revision);
    let config = instantiated.configs.get(&route.nodes[0].workflow_node_id).expect("mapped node config exists");
    let crate::engine::workflow::NodeConfig::Shell { env, .. } = config else {
        panic!("mapped node must remain a shell node");
    };
    assert_eq!(env.get(super::SOURCE_REPOSITORY_ENV).map(String::as_str), Some("rad:z2wsvXm5S2sJGvuV1k5JHiwi1PbKE"));
    if let Some(crate::engine::workflow::NodeConfig::Shell { env, .. }) =
        workflow.configs.get_mut(&route.nodes[0].workflow_node_id)
    {
        env.insert(super::SOURCE_REVISION_ENV.to_string(), "collision".to_string());
    }
    assert_eq!(
        super::instantiate_workflow(&route, &request, workflow).map(|_| ()),
        Err(super::RouteError::SourceCollision)
    );

    let handler = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default())
        .expect("handler starts");
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("dispatch envelope is valid");
    let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch succeeds"));
    assert_eq!(accepted.workflow_identity, instantiated_revision);
    service.handler_mut().wait_for_workers();
    let observe = new_request(ExchangeCommand::Observe {
        profile: contract,
        request,
        accepted: accepted.clone(),
    })
    .expect("observe envelope is valid");
    let observation = observed(service.exchange(&observe).expect("observe succeeds"));
    assert_eq!(observation.workflow_identity, accepted.workflow_identity);
    assert_eq!(observation.state, ExecutionState::Completed);
}

// r[verify lattice.workflow_interchange.application_admission]
// r[verify lattice.workflow_interchange.application_admission.scenario.recovery]
// r[verify lattice.workflow_interchange.application_execution]
// r[verify lattice.workflow_interchange.application_execution.scenario.completed]
// r[verify lattice.workflow_interchange.application_recovery]
// r[verify lattice.workflow_interchange.application_logs]
// r[verify lattice.workflow_interchange.application_logs.scenario.linked]
// r[verify lattice.workflow_interchange.application_logs.scenario.absent]
// r[verify lattice.workflow_interchange.application_verification]
// r[verify lattice.workflow_interchange.application_verification.scenario.focused]
#[test]
fn dispatch_executes_once_recovers_acceptance_and_reads_bounded_log() {
    let (_directory, store, _workflow, contract, request, profile) = fixture(TEST_COMMAND);
    let handler = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default())
        .expect("handler starts");
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("dispatch envelope is valid");
    let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch succeeds"));
    service.handler_mut().wait_for_workers();

    let duplicate =
        accepted_from_response(service.exchange(&dispatch).expect("duplicate dispatch returns the durable acceptance"));
    assert_eq!(duplicate, accepted);
    let recovery = new_request(ExchangeCommand::RecoverDispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("recovery envelope is valid");
    assert_eq!(accepted_from_response(service.exchange(&recovery).expect("recovery succeeds")), accepted);

    let observe = new_request(ExchangeCommand::Observe {
        profile: contract.clone(),
        request: request.clone(),
        accepted: accepted.clone(),
    })
    .expect("observe envelope is valid");
    let observation = observed(service.exchange(&observe).expect("observe succeeds"));
    assert_eq!(observation.state, ExecutionState::Completed);
    assert!(observation.successful);
    let log = observation.logs.first().expect("terminal diagnostic log is retained");
    let log_read = LogReadRequest {
        schema: LOG_READ_SCHEMA.to_string(),
        request_identity: request.identity.clone(),
        workflow_identity: accepted.workflow_identity.clone(),
        execution_identity: accepted.execution_identity.clone(),
        node_id: log.node_id.clone(),
        stream: log.stream,
        cursor: log.cursor,
        maximum_bytes: TEST_MAXIMUM_LOG_READ_BYTES,
    };
    let read = new_request(ExchangeCommand::ReadLog {
        profile: contract,
        request,
        accepted,
        log_read,
    })
    .expect("log envelope is valid");
    let response = service.exchange(&read).expect("log read succeeds");
    assert!(matches!(
        response.result,
        ExchangeResult::Success(success) if matches!(success.as_ref(), ExchangeSuccess::Log { bytes, .. } if bytes == b"completed\n")
    ));

    let mut missing = read;
    if let ExchangeCommand::ReadLog { log_read, .. } = &mut missing.command {
        log_read.cursor = log_read.cursor.saturating_add(1);
    }
    missing.identity =
        lattice_workflow_transport::request_identity(&missing.command).expect("changed log request identity is valid");
    let response = service.exchange(&missing).expect("missing log returns a closed response");
    assert!(matches!(response.result, ExchangeResult::Rejected(_)));
}

// r[verify lattice.workflow_interchange.shell_success]
// r[verify lattice.workflow_interchange.shell_success.scenario.zero]
// r[verify lattice.workflow_interchange.shell_success.scenario.nonzero]
#[test]
fn exchange_shell_exit_controls_durable_results_and_dependent_effects() {
    for (command, successful) in [("printf ready", true), ("exit 23", false)] {
        let (directory, store, mut workflow, contract, mut request, mut profile) = fixture(command);
        let source = crate::engine::workflow::NodeId(profile.routes[0].nodes[0].workflow_node_id);
        let marker = directory.path().join("dependent-effect");
        // This case checks exit-status propagation after complete stdin delivery;
        // the bounded runner separately rejects an early-closed input pipe.
        let dependent = workflow
            .add_shell_node("dependent", format!("cat >/dev/null && printf dependent > '{}'", marker.display()));
        let stdout =
            workflow.graph.node(source).expect("source exists").output_ports.first().expect("stdout exists").id;
        let stdin = workflow
            .graph
            .node(dependent)
            .expect("dependent exists")
            .input_ports
            .first()
            .expect("stdin exists")
            .id;
        workflow.graph.add_edge(stdout, stdin).expect("dependency is valid");
        store.save_workflow(&workflow).expect("dependent workflow saves");
        request.graph.nodes.push(WorkflowNode {
            id: label("dependent"),
            kind: label("build"),
            effect_class: EffectClass::Build,
            adapter_kind: label("local"),
            operation_identity: identity('8'),
        });
        request.graph.edges.push(WorkflowEdge {
            source: label("build"),
            target: label("dependent"),
        });
        request.graph.identity = graph_identity(&request.graph);
        request.identity = lattice_workflow_contract::request_identity(&request);
        let route = &mut profile.routes[0];
        route.graph_identity = request.graph.identity.clone();
        route.workflow_revision = super::application::workflow_facts(&workflow).expect("workflow facts exist").revision;
        route.nodes.push(super::RouteNode {
            request_node_id: label("dependent"),
            operation_identity: identity('8'),
            workflow_node_id: dependent.0,
        });
        let handler =
            super::ApplicationHandler::new(store.clone(), profile, crate::agent_node::RuntimeOptions::default())
                .expect("handler starts");
        let mut service = WorkflowExchangeService::new(handler);
        let dispatch = new_request(ExchangeCommand::Dispatch {
            profile: contract.clone(),
            request: request.clone(),
        })
        .expect("dispatch envelope is valid");
        let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch succeeds"));
        service.handler_mut().wait_for_workers();
        let record = store
            .load_workflow_exchange(&accepted.execution_identity)
            .expect("record loads")
            .expect("record exists");
        let details = store
            .load_run_details(crate::engine::RunId(record.run_id))
            .expect("details load")
            .expect("details exist");
        let node = details.nodes.iter().find(|node| node.node_id == source).expect("source result exists");
        let dependent_node =
            details.nodes.iter().find(|node| node.node_id == dependent).expect("dependent result exists");
        assert_eq!(
            node.status,
            if successful {
                crate::store::RunNodeDetailStatus::Completed
            } else {
                crate::store::RunNodeDetailStatus::Failed
            }
        );
        assert_eq!(
            dependent_node.status,
            if successful {
                crate::store::RunNodeDetailStatus::Completed
            } else {
                crate::store::RunNodeDetailStatus::Skipped
            },
            "dependent result: {dependent_node:?}"
        );
        let observe = new_request(ExchangeCommand::Observe {
            profile: contract,
            request,
            accepted,
        })
        .expect("observe envelope is valid");
        let observation = observed(service.exchange(&observe).expect("observe succeeds"));
        assert_eq!(
            observation.state,
            if successful {
                ExecutionState::Completed
            } else {
                ExecutionState::Failed
            }
        );
        assert!(observation.terminal);
        assert_eq!(observation.successful, successful);
        if successful {
            assert_eq!(std::fs::read(&marker).expect("dependent effect exists"), b"dependent");
        } else {
            assert!(!marker.exists(), "failed dependency must prevent downstream effects");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn active_cancel_stops_started_child_and_prevents_dependent_effect() {
    let (directory, store, mut workflow, contract, mut request, mut profile) = fixture(TEST_COMMAND);
    let pid_path = directory.path().join("started-pid");
    let marker = directory.path().join("dependent-effect");
    let source = crate::engine::workflow::NodeId(profile.routes[0].nodes[0].workflow_node_id);
    if let Some(crate::engine::workflow::NodeConfig::Shell { command, .. }) = workflow.configs.get_mut(&source.0) {
        *command = format!("printf '%s' $$ > '{}'; exec sleep 30", pid_path.display());
    }
    let dependent = workflow.add_shell_node("dependent", format!("printf dependent > '{}'", marker.display()));
    let stdout = workflow.graph.node(source).unwrap().output_ports[0].id;
    let stdin = workflow.graph.node(dependent).unwrap().input_ports[0].id;
    workflow.graph.add_edge(stdout, stdin).expect("dependency is valid");
    store.save_workflow(&workflow).expect("workflow saves");
    request.graph.nodes.push(WorkflowNode {
        id: label("dependent"),
        kind: label("build"),
        effect_class: EffectClass::Build,
        adapter_kind: label("local"),
        operation_identity: identity('8'),
    });
    request.graph.edges.push(WorkflowEdge {
        source: label("build"),
        target: label("dependent"),
    });
    request.graph.identity = graph_identity(&request.graph);
    request.identity = lattice_workflow_contract::request_identity(&request);
    let route = &mut profile.routes[0];
    route.graph_identity = request.graph.identity.clone();
    route.workflow_revision = super::application::workflow_facts(&workflow).unwrap().revision;
    route.nodes.push(super::RouteNode {
        request_node_id: label("dependent"),
        operation_identity: identity('8'),
        workflow_node_id: dependent.0,
    });
    let handler = super::ApplicationHandler::new(store.clone(), profile, crate::agent_node::RuntimeOptions::default())
        .expect("handler starts");
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .unwrap();
    let accepted = accepted_from_response(service.exchange(&dispatch).unwrap());
    let pid = (0..RUNNING_OBSERVATION_ATTEMPTS)
        .find_map(|_| {
            let pid = std::fs::read_to_string(&pid_path).ok().and_then(|value| value.parse::<u32>().ok());
            if pid.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(RUNNING_OBSERVATION_DELAY_MILLISECONDS));
            }
            pid
        })
        .expect("owned child started and published its PID");
    let process_path = std::path::PathBuf::from(format!("/proc/{pid}"));
    assert!(process_path.exists(), "child must be active before cancel");
    let observe = new_request(ExchangeCommand::Observe {
        profile: contract.clone(),
        request: request.clone(),
        accepted: accepted.clone(),
    })
    .unwrap();
    let current = observed(service.exchange(&observe).unwrap());
    assert_eq!(current.state, ExecutionState::Running);
    let control = ControlRequest {
        schema: CONTROL_SCHEMA.to_string(),
        request_identity: request.identity.clone(),
        workflow_identity: accepted.workflow_identity.clone(),
        execution_identity: accepted.execution_identity.clone(),
        expected_sequence: current.sequence,
        action: ControlAction::Cancel,
    };
    let cancel = new_request(ExchangeCommand::Control {
        profile: contract,
        request,
        accepted: accepted.clone(),
        current_sequence: current.sequence,
        control,
    })
    .unwrap();
    let response = service.exchange(&cancel).expect("exact cancel is processed");
    assert!(matches!(response.result, ExchangeResult::Success(_)));
    service.handler_mut().wait_for_workers();
    assert!(!process_path.exists(), "owned child must be stopped and reaped");
    assert!(!marker.exists(), "pending dependent effect must not execute");
    let observation = observed(service.exchange(&observe).unwrap());
    assert_eq!(observation.state, ExecutionState::Cancelled);
    assert!(observation.terminal);
    assert!(!observation.successful);
    assert!(observation.nodes.iter().all(|node| node.state == NodeState::Cancelled));
    let durable = store.load_workflow_exchange(&accepted.execution_identity).unwrap().unwrap();
    assert_eq!(durable.state, super::DurableExecutionState::Cancelled);
    assert!(durable.receipt_identity.is_some());
}

// r[verify lattice.workflow_interchange.application_admission.scenario.conflict]
#[test]
fn reused_idempotency_key_with_changed_request_is_rejected() {
    let (_directory, store, _workflow, contract, request, profile) = fixture(TEST_COMMAND);
    let route = profile.routes[0].clone();
    let profile_identity = super::handler_profile_identity(&profile).expect("handler profile identity exists");
    let first = store
        .admit_workflow_exchange(request.clone(), &route, route.workflow_revision.clone(), profile_identity.clone())
        .expect("first request is admitted");
    assert!(matches!(first, super::AdmissionResolution::Inserted(_)));

    let mut changed = request;
    changed.kiln.as_mut().expect("fixture request has kiln linkage").attempt_identity = identity('a');
    changed.identity = lattice_workflow_contract::request_identity(&changed);
    let error = store
        .admit_workflow_exchange(changed, &route, route.workflow_revision.clone(), profile_identity)
        .expect_err("changed request cannot reuse idempotency");
    assert!(matches!(error, crate::store::StoreError::Conflict(_)));
    assert_eq!(validate_profile(&contract), Ok(()));
}

// r[verify lattice.workflow_interchange.application_lifecycle]
// r[verify lattice.workflow_interchange.application_lifecycle.scenario.cancel]
// r[verify lattice.workflow_interchange.application_lifecycle.scenario.stale]
#[test]
fn stale_cancel_and_unsupported_pause_fail_closed() {
    let (_directory, store, _workflow, contract, request, mut profile) = fixture("sleep 2");
    profile.maximum_active_executions = 1;
    let handler = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default())
        .expect("handler starts");
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("dispatch envelope is valid");
    let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch succeeds"));
    let observe = new_request(ExchangeCommand::Observe {
        profile: contract.clone(),
        request: request.clone(),
        accepted: accepted.clone(),
    })
    .expect("observe envelope is valid");
    let mut current = observed(service.exchange(&observe).expect("observe succeeds"));
    for _attempt in 0..RUNNING_OBSERVATION_ATTEMPTS {
        if current.state == ExecutionState::Running {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(RUNNING_OBSERVATION_DELAY_MILLISECONDS));
        current = observed(service.exchange(&observe).expect("running observation succeeds"));
    }
    assert_eq!(current.state, ExecutionState::Running);

    let mut concurrent = request.clone();
    concurrent.idempotency_key = identity('e');
    concurrent.identity = lattice_workflow_contract::request_identity(&concurrent);
    let concurrent = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: concurrent,
    })
    .expect("concurrent dispatch envelope is valid");
    let response = service.exchange(&concurrent).expect("active limit returns a closed response");
    assert!(matches!(response.result, ExchangeResult::Rejected(_)));

    let stale_control = ControlRequest {
        schema: CONTROL_SCHEMA.to_string(),
        request_identity: request.identity.clone(),
        workflow_identity: accepted.workflow_identity.clone(),
        execution_identity: accepted.execution_identity.clone(),
        expected_sequence: current.sequence.saturating_add(1),
        action: ControlAction::Cancel,
    };
    let stale = new_request(ExchangeCommand::Control {
        profile: contract.clone(),
        request: request.clone(),
        accepted: accepted.clone(),
        current_sequence: current.sequence,
        control: stale_control,
    })
    .expect("stale control envelope is encodable");
    let response = service.exchange(&stale).expect("stale control returns a closed response");
    assert!(matches!(response.result, ExchangeResult::Rejected(_)));

    let pause = ControlRequest {
        schema: CONTROL_SCHEMA.to_string(),
        request_identity: request.identity.clone(),
        workflow_identity: accepted.workflow_identity.clone(),
        execution_identity: accepted.execution_identity.clone(),
        expected_sequence: current.sequence,
        action: ControlAction::Pause,
    };
    let pause = new_request(ExchangeCommand::Control {
        profile: contract.clone(),
        request: request.clone(),
        accepted: accepted.clone(),
        current_sequence: current.sequence,
        control: pause,
    })
    .expect("pause envelope is valid");
    let response = service.exchange(&pause).expect("pause returns a closed response");
    assert!(matches!(response.result, ExchangeResult::Rejected(_)));

    let cancel = ControlRequest {
        schema: CONTROL_SCHEMA.to_string(),
        request_identity: request.identity.clone(),
        workflow_identity: accepted.workflow_identity.clone(),
        execution_identity: accepted.execution_identity.clone(),
        expected_sequence: current.sequence,
        action: ControlAction::Cancel,
    };
    let cancel = new_request(ExchangeCommand::Control {
        profile: contract,
        request,
        accepted,
        current_sequence: current.sequence,
        control: cancel,
    })
    .expect("cancel envelope is valid");
    let response = service.exchange(&cancel).expect("cancel is admitted");
    assert!(matches!(response.result, ExchangeResult::Success(_)));
    service.handler_mut().wait_for_workers();
}

// r[verify lattice.workflow_interchange.application_recovery.scenario.restart]
#[test]
fn accepted_execution_without_live_worker_becomes_unknown_without_redispatch() {
    let (_directory, store, _workflow, contract, request, profile) = fixture(TEST_COMMAND);
    let route = profile.routes[0].clone();
    let profile_identity = super::handler_profile_identity(&profile).expect("handler profile identity exists");
    let admitted = store
        .admit_workflow_exchange(request.clone(), &route, route.workflow_revision.clone(), profile_identity)
        .expect("request is durably admitted");
    let super::AdmissionResolution::Inserted(record) = admitted else {
        panic!("fixture must insert one execution");
    };
    let handler = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default())
        .expect("replacement handler starts");
    let mut service = WorkflowExchangeService::new(handler);
    let observe = new_request(ExchangeCommand::Observe {
        profile: contract,
        request,
        accepted: record.accepted,
    })
    .expect("observe envelope is valid");
    let observation = observed(service.exchange(&observe).expect("unknown observation succeeds"));
    assert_eq!(observation.state, ExecutionState::Unknown);
    assert!(!observation.terminal);
    assert!(!observation.successful);
}

// r[verify lattice.workflow_interchange.application_execution.scenario.authority]
#[test]
fn unavailable_route_authority_denies_effects_without_fallback() {
    let (_directory, store, _workflow, contract, request, mut profile) = fixture(TEST_COMMAND);
    profile.routes[0].effect_authority = super::EffectAuthorityMode::Unavailable;
    let handler = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default())
        .expect("handler starts");
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("dispatch envelope is valid");
    let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch is accepted"));
    service.handler_mut().wait_for_workers();
    let observe = new_request(ExchangeCommand::Observe {
        profile: contract,
        request,
        accepted,
    })
    .expect("observe envelope is valid");
    let observation = observed(service.exchange(&observe).expect("denied execution is observed"));
    assert_eq!(observation.state, ExecutionState::Failed);
    assert!(!observation.successful);
}

// r[verify lattice.workflow_interchange.application_command.scenario.invalid]
#[test]
fn typed_handler_profile_loads_and_negative_profiles_fail() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let valid = root.join("tests/fixtures/workflow-exchange-handler/profile-valid.ncl");
    let zero_active = root.join("tests/fixtures/workflow-exchange-handler/negative/profile-zero-active.ncl");
    let empty_routes = root.join("tests/fixtures/workflow-exchange-handler/negative/profile-empty-routes.ncl");
    assert!(super::load_profile(&valid).is_ok());
    assert!(matches!(super::load_profile(&zero_active), Err(super::ApplicationError::Profile(_))));
    assert!(matches!(super::load_profile(&empty_routes), Err(super::ApplicationError::Profile(_))));
}

// r[verify lattice.workflow_interchange.application_command]
// r[verify lattice.workflow_interchange.application_command.scenario.valid]
#[cfg(target_os = "linux")]
#[test]
fn unix_service_composes_the_application_handler_and_bounded_transport() {
    let (directory, store, _workflow, contract, request, mut profile) = fixture(TEST_COMMAND);
    let socket_path = directory.path().join("workflow.sock");
    profile.socket_path = socket_path.clone();
    profile.transport.limits.maximum_connections = 1;
    profile.maximum_active_executions = 1;
    profile.transport.peers.allowed_user_ids = vec![nix::unistd::getuid().as_raw()];
    let client_profile = profile.transport.clone();
    let server =
        std::thread::spawn(move || super::serve(store, profile, crate::agent_node::RuntimeOptions::default(), None));
    let ready_deadline = std::time::Instant::now() + SOCKET_READY_TIMEOUT;
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract,
        request,
    })
    .expect("dispatch envelope is valid");
    let endpoint = UnixEndpoint {
        socket_path: &socket_path,
        profile: &client_profile,
    };
    let client = UnixClient::new(endpoint);
    let response = loop {
        match client.exchange(&dispatch) {
            Ok(response) => break response,
            Err(ClientFailure::ConnectFailed)
                if !server.is_finished() && std::time::Instant::now() < ready_deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(SOCKET_READY_DELAY_MILLISECONDS));
            }
            Err(error) => {
                let finished = server.is_finished().then(|| server.join().map(|served| served.err()));
                panic!("Unix application exchange failed ({error:?}); finished server outcome: {finished:?}");
            }
        }
    };
    assert!(matches!(
        response.result,
        ExchangeResult::Success(success) if matches!(success.as_ref(), ExchangeSuccess::Accepted(_))
    ));
    let report = server.join().expect("server thread joins").expect("server finishes cleanly");
    assert_eq!(report.accepted_connections, 1);
    assert_eq!(report.completed_exchanges, 1);
}

fn vsock_transport() -> VsockTransportProfile {
    VsockTransportProfile {
        schema: VSOCK_TRANSPORT_PROFILE_SCHEMA.to_string(),
        port: 10_300,
        limits: transport_profile().limits,
        peers: VsockPeerPolicy { allowed_cids: vec![2] },
        non_claims: lattice_workflow_transport::REQUIRED_NON_CLAIMS.map(str::to_string).to_vec(),
    }
}

fn v2_profile(v1: &super::HandlerProfile) -> super::HandlerProfileV2 {
    super::HandlerProfileV2 {
        schema: super::HANDLER_PROFILE_V2_SCHEMA.to_string(),
        listener: super::HandlerListener::Vsock {
            transport: vsock_transport(),
        },
        maximum_active_executions: v1.maximum_active_executions,
        controls: v1.controls,
        routes: v1.routes.clone(),
        non_claims: v1.non_claims.clone(),
    }
}

// r[verify lattice.workflow_interchange.handler_profile_v2]
// r[verify lattice.workflow_interchange.handler_profile_v2.scenario.controls]
#[test]
fn handler_profile_v2_keeps_workflow_pause_and_resume_refused() {
    let (_directory, store, _workflow, _contract, _request, v1) = fixture(TEST_COMMAND);
    let mut profile = v2_profile(&v1);
    assert_eq!(super::validate_handler_profile_v2(&profile), Ok(()));
    profile.controls.pause = true;
    assert_eq!(super::validate_handler_profile_v2(&profile), Err(super::ProfileError::Controls));
    profile.controls.pause = false;
    profile.controls.resume = true;
    assert_eq!(super::validate_handler_profile_v2(&profile), Err(super::ProfileError::Controls));
    let result = super::ApplicationHandler::new(store, profile, crate::agent_node::RuntimeOptions::default());
    assert!(matches!(result, Err(super::ApplicationError::Profile(_))));
}

// r[verify lattice.workflow_interchange.handler_profile_v2]
// r[verify lattice.workflow_interchange.handler_profile_v2.scenario.listener]
#[test]
fn handler_profile_v2_validates_the_selected_listener() {
    let (_directory, _store, _workflow, _contract, _request, v1) = fixture(TEST_COMMAND);
    let mut profile = v2_profile(&v1);
    let super::HandlerListener::Vsock { transport } = &mut profile.listener else {
        panic!("fixture selects vsock");
    };
    transport.peers.allowed_cids = vec![3, 2];
    assert_eq!(super::validate_handler_profile_v2(&profile), Err(super::ProfileError::Transport));

    profile.listener = super::HandlerListener::Unix {
        socket_path: std::path::PathBuf::from("relative.sock"),
        transport: v1.transport.clone(),
    };
    assert_eq!(super::validate_handler_profile_v2(&profile), Err(super::ProfileError::SocketPath));
    profile.listener = super::HandlerListener::Unix {
        socket_path: v1.socket_path.clone(),
        transport: v1.transport.clone(),
    };
    assert_eq!(super::validate_handler_profile_v2(&profile), Ok(()));
    profile.maximum_active_executions = TEST_CONNECTIONS.saturating_add(1);
    assert_eq!(super::validate_handler_profile_v2(&profile), Err(super::ProfileError::ActiveLimit));

    let mut v1_schema = v2_profile(&v1);
    v1_schema.schema = super::HANDLER_PROFILE_SCHEMA.to_string();
    assert_eq!(super::validate_handler_profile_v2(&v1_schema), Err(super::ProfileError::Schema));

    let encoded = serde_json::to_value(v2_profile(&v1)).expect("v2 profile encodes");
    assert_eq!(encoded["listener"]["kind"], "vsock");
    let mut unknown_field = encoded.clone();
    unknown_field["listener"]["socket_path"] = serde_json::json!("/run/lattice/workflow-exchange.sock");
    assert!(serde_json::from_value::<super::HandlerProfileV2>(unknown_field).is_err());
    let mut unknown_kind = encoded;
    unknown_kind["listener"]["kind"] = serde_json::json!("tcp");
    assert!(serde_json::from_value::<super::HandlerProfileV2>(unknown_kind).is_err());
}

/// Identity of `tests/fixtures/workflow-exchange-handler/profile-valid.ncl` under the
/// unchanged version-one domain.
const V1_PROFILE_IDENTITY: &str = "b3:103bcda647f39116f2e51c751c8fc1150b7930a15db5405b168a9b3445a10a93";

// r[verify lattice.workflow_interchange.handler_profile_v2.scenario.identity]
#[test]
fn handler_profile_versions_keep_separate_identity_domains() {
    let (_directory, _store, _workflow, _contract, _request, v1) = fixture(TEST_COMMAND);
    let v1_identity = super::handler_profile_identity(&v1).expect("v1 identity exists");
    let versioned = super::VersionedHandlerProfile::from(v1.clone());
    assert_eq!(versioned.identity(), Ok(v1_identity.clone()));
    let encoded = serde_json::to_value(&v1).expect("v1 profile encodes");
    assert!(encoded.get("listener").is_none(), "version one keeps its wire shape");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let checked_in = super::load_profile(&root.join("tests/fixtures/workflow-exchange-handler/profile-valid.ncl"))
        .expect("v1 profile loads");
    assert_eq!(
        checked_in.identity().map(|identity| identity.as_str().to_string()),
        Ok(V1_PROFILE_IDENTITY.to_string()),
        "the checked-in version-one profile keeps its pinned identity"
    );

    let mut unix = v2_profile(&v1);
    unix.listener = super::HandlerListener::Unix {
        socket_path: v1.socket_path.clone(),
        transport: v1.transport.clone(),
    };
    let unix_identity = super::handler_profile_v2_identity(&unix).expect("v2 identity exists");
    assert_ne!(unix_identity, v1_identity, "the same Unix listener under v2 has a v2 identity");
    let vsock_identity = super::handler_profile_v2_identity(&v2_profile(&v1)).expect("v2 identity exists");
    assert_ne!(vsock_identity, unix_identity);
}

// r[verify lattice.workflow_interchange.handler_profile_v2.scenario.typed]
#[test]
fn typed_handler_profile_v2_loads_and_negative_profiles_fail() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workflow-exchange-handler");
    let valid_v1 = super::load_profile(&root.join("profile-valid.ncl")).expect("v1 profile loads");
    assert!(matches!(valid_v1, super::VersionedHandlerProfile::V1(_)));
    let vsock = super::load_profile(&root.join("profile-v2-vsock.ncl")).expect("v2 vsock profile loads");
    assert!(matches!(
        &vsock,
        super::VersionedHandlerProfile::V2(profile) if matches!(profile.listener, super::HandlerListener::Vsock { .. })
    ));
    let unix = super::load_profile(&root.join("profile-v2-unix.ncl")).expect("v2 Unix profile loads");
    assert!(matches!(
        &unix,
        super::VersionedHandlerProfile::V2(profile) if matches!(profile.listener, super::HandlerListener::Unix { .. })
    ));
    for negative in [
        "profile-v2-pause.ncl",
        "profile-v2-unsorted-cids.ncl",
        "profile-v2-wildcard-cid.ncl",
    ] {
        assert!(
            matches!(
                super::load_profile(&root.join("negative").join(negative)),
                Err(super::ApplicationError::Profile(_))
            ),
            "{negative} must be refused"
        );
    }
}

#[test]
fn app_config_handler_resolves_workflow_env_credentials_and_blocks_missing_provider() {
    let env_key = if std::env::var("PATH").is_ok_and(|value| !value.is_empty()) {
        "PATH"
    } else {
        "HOME"
    };
    let (directory, store, mut workflow, contract, request, mut profile) = fixture(TEST_COMMAND);
    let effect_path = directory.path().join("exchange-env-effect.txt");
    let node_id = crate::engine::workflow::NodeId(profile.routes[0].nodes[0].workflow_node_id);
    if let Some(crate::engine::workflow::NodeConfig::Shell { command, .. }) = workflow.configs.get_mut(&node_id.0) {
        *command = format!("[ -n \"$TOKEN\" ] && printf 'exchange-env-ok' > '{}'", effect_path.display());
    }
    workflow.set_node_credentials(node_id, crate::credentials::NodeCredentialRefs {
        env: [("TOKEN".to_string(), crate::credentials::SecretRef::new("env", env_key, None))].into(),
    });
    store.save_workflow(&workflow).expect("credentialed workflow saves");
    profile.routes[0].workflow_revision = super::application::workflow_facts(&workflow).expect("facts").revision;

    let app_config = crate::config::AppConfig {
        data_dir: directory.path().to_path_buf(),
        ..crate::config::AppConfig::default()
    };
    let handler = super::ApplicationHandler::new(store, profile, app_config.effective_agent_runtime())
        .expect("handler starts")
        .with_app_config(app_config);
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("dispatch envelope is valid");
    let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch succeeds"));
    service.handler_mut().wait_for_workers();

    let observe = new_request(ExchangeCommand::Observe {
        profile: contract,
        request,
        accepted,
    })
    .expect("observe envelope is valid");
    let observation = observed(service.exchange(&observe).expect("observe succeeds"));
    assert_eq!(observation.state, ExecutionState::Completed);
    assert!(observation.successful);
    assert_eq!(std::fs::read_to_string(&effect_path).expect("effect file reads"), "exchange-env-ok");

    // Missing provider fails closed without executing the node command.
    let (denied_dir, denied_store, mut denied_workflow, denied_contract, denied_request, mut denied_profile) =
        fixture(TEST_COMMAND);
    let denied_effect = denied_dir.path().join("exchange-denied-effect.txt");
    let denied_node = crate::engine::workflow::NodeId(denied_profile.routes[0].nodes[0].workflow_node_id);
    if let Some(crate::engine::workflow::NodeConfig::Shell { command, .. }) =
        denied_workflow.configs.get_mut(&denied_node.0)
    {
        *command = format!("printf 'should-not-run' > '{}'", denied_effect.display());
    }
    denied_workflow.set_node_credentials(denied_node, crate::credentials::NodeCredentialRefs {
        env: [("TOKEN".to_string(), crate::credentials::SecretRef::new("missing-provider", "token", None))].into(),
    });
    denied_store.save_workflow(&denied_workflow).expect("denied workflow saves");
    denied_profile.routes[0].workflow_revision =
        super::application::workflow_facts(&denied_workflow).expect("denied facts").revision;

    let denied_cfg = crate::config::AppConfig {
        data_dir: denied_dir.path().to_path_buf(),
        ..crate::config::AppConfig::default()
    };
    let denied_handler =
        super::ApplicationHandler::new(denied_store, denied_profile, denied_cfg.effective_agent_runtime())
            .expect("denied handler starts")
            .with_app_config(denied_cfg);
    let mut denied_service = WorkflowExchangeService::new(denied_handler);
    let denied_dispatch = new_request(ExchangeCommand::Dispatch {
        profile: denied_contract.clone(),
        request: denied_request.clone(),
    })
    .expect("denied dispatch envelope is valid");
    let denied_accepted = accepted_from_response(denied_service.exchange(&denied_dispatch).expect("dispatch succeeds"));
    denied_service.handler_mut().wait_for_workers();

    let denied_observe = new_request(ExchangeCommand::Observe {
        profile: denied_contract,
        request: denied_request,
        accepted: denied_accepted,
    })
    .expect("denied observe envelope is valid");
    let denied_observation = observed(denied_service.exchange(&denied_observe).expect("observe succeeds"));
    assert_eq!(denied_observation.state, ExecutionState::Failed);
    assert!(!denied_observation.successful);
    assert!(!denied_effect.exists());
}

#[cfg(all(unix, feature = "animus-secretspec"))]
#[test]
fn app_config_handler_and_serve_validate_secretspec_credentials_and_redact() {
    use std::os::unix::fs::PermissionsExt;

    use crate::credentials::config::CredentialProviderConfig;
    use crate::credentials::config::DeclarationMapping;
    use crate::credentials::config::HostInputConfig;
    use crate::credentials::config::ProviderScheme;
    use crate::credentials::config::RequestBounds;
    use crate::credentials::config::SecretSpecHostConfig;
    use crate::credentials::config::SecretSpecProviderConfig;

    const SENTINEL: &str = "hostile-secret-provider-value-not-public";

    let (directory, store, mut workflow, contract, request, mut profile) = fixture(TEST_COMMAND);
    let manifest_path = directory.path().join("secretspec.toml");
    let manifest_bytes = b"[project]\nname = 'lattice-exchange-fixture'\nrevision = '1.0'\n";
    std::fs::write(&manifest_path, manifest_bytes).expect("manifest writes");
    let manifest_identity = blake3::hash(manifest_bytes).to_hex().to_string();

    let policy_json = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "resolver_kind": animus_std_secretspec::RESOLVER_IDENTITY,
        "ambient": { "inherit_environment": false, "manifest_discovery": false },
        "audit": { "enabled": false, "authoritative": false },
        "write_operations_allowed": false,
        "non_claims": [
            "caller-authority",
            "credential-correctness",
            "credential-freshness",
            "provider-integrity",
            "audit-completeness",
            "production-readiness",
            "release-eligibility"
        ],
        "secretspec": {
            "version": animus_std_secretspec::SECRETSPEC_VERSION,
            "commit": animus_std_secretspec::SECRETSPEC_COMMIT,
            "crate_checksum": animus_std_secretspec::SECRETSPEC_CRATE_CHECKSUM,
            "license": "Apache-2.0",
            "features": ["sops"]
        },
        "bounded_exec": {
            "commit": animus_std_secretspec::BOUNDED_EXEC_COMMIT,
            "license": "AGPL-3.0-or-later"
        },
        "profiles": [{
            "profile": "service",
            "scope": "workflow",
            "declaration": "API_TOKEN",
            "manifest_identity": manifest_identity,
            "provider": "systemd_credential",
            "provider_selector": "systemd-credential://",
            "purpose": "workflow-authentication",
            "destination": "provider_dispatch",
            "bounds": {
                "value_count_max": 1,
                "input_max_bytes": 4096,
                "value_max_bytes": 1024,
                "stdout_max_bytes": 1056,
                "stderr_max_bytes": 1024,
                "timeout_ms": 5000,
                "poll_interval_ms": 10,
                "teardown_timeout_ms": 1000
            }
        }]
    }))
    .expect("policy json serializes");
    let policy_identity = blake3::hash(&policy_json).to_hex().to_string();
    let policy_path = directory.path().join("policy.json");
    std::fs::write(&policy_path, &policy_json).expect("policy writes");

    let creds_dir = directory.path().join("systemd-creds");
    std::fs::create_dir_all(&creds_dir).expect("systemd creds dir creates");
    std::fs::write(creds_dir.join("API_TOKEN"), SENTINEL).expect("credential file writes");

    let worker_path = directory.path().join("secretspec-worker.sh");
    std::fs::write(
        &worker_path,
        format!(
            "#!/bin/sh\nIFS= read -r _request || true\n[ -f \"$CREDENTIALS_DIRECTORY/API_TOKEN\" ] || exit 4\nprintf 'ANIMUS_SECRET_V1\\0\\050\\0\\0\\0\\0\\0\\0\\0{SENTINEL}'\n"
        ),
    )
    .expect("worker script writes");
    let mut perms = std::fs::metadata(&worker_path).expect("worker metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&worker_path, perms).expect("worker executable");

    let effect_path = directory.path().join("secretspec-exchange-effect.txt");
    let node_id = crate::engine::workflow::NodeId(profile.routes[0].nodes[0].workflow_node_id);
    if let Some(crate::engine::workflow::NodeConfig::Shell { command, .. }) = workflow.configs.get_mut(&node_id.0) {
        *command = format!(
            "printf '%s' \"$API_TOKEN\" && printf '%s' \"$API_TOKEN\" >&2 && printf '%s' \"$API_TOKEN\" > '{}'",
            effect_path.display()
        );
    }
    workflow.set_node_credentials(node_id, crate::credentials::NodeCredentialRefs {
        env: [("API_TOKEN".to_string(), crate::credentials::SecretRef::new("reviewed-secret", "token", None))].into(),
    });
    store.save_workflow(&workflow).expect("secretspec workflow saves");
    profile.routes[0].workflow_revision = super::application::workflow_facts(&workflow).expect("facts").revision;

    let app_config = crate::config::AppConfig {
        data_dir: directory.path().to_path_buf(),
        credential_providers: vec![CredentialProviderConfig::AnimusSecretspec(SecretSpecProviderConfig {
            id: "reviewed-secret".to_string(),
            cohort: "0.17.0".to_string(),
            manifest_identity,
            policy_identity,
            profile: "service".to_string(),
            scope: "workflow".to_string(),
            declarations: vec![DeclarationMapping {
                key: "token".to_string(),
                field: None,
                declaration: "API_TOKEN".to_string(),
                scheme: ProviderScheme::SystemdCredential,
            }],
            allowed_schemes: vec![ProviderScheme::SystemdCredential],
            reason: "workflow-authentication".to_string(),
            bounds: RequestBounds {
                input_max_bytes: 4096,
                value_max_bytes: 1024,
                stdout_max_bytes: 1056,
                stderr_max_bytes: 1024,
                timeout_ms: 5000,
                poll_interval_ms: 10,
                teardown_timeout_ms: 1000,
            },
        })],
        credential_hosts: vec![SecretSpecHostConfig {
            provider_id: "reviewed-secret".to_string(),
            policy_path,
            manifest_path,
            worker_executable: worker_path,
            working_directory: directory.path().to_path_buf(),
            input: HostInputConfig::SystemdCredential { directory: creds_dir },
        }],
        ..crate::config::AppConfig::default()
    };

    let handler = super::ApplicationHandler::new(store.clone(), profile.clone(), app_config.effective_agent_runtime())
        .expect("handler starts")
        .with_app_config(app_config.clone());
    let mut service = WorkflowExchangeService::new(handler);
    let dispatch = new_request(ExchangeCommand::Dispatch {
        profile: contract.clone(),
        request: request.clone(),
    })
    .expect("dispatch envelope is valid");
    let accepted = accepted_from_response(service.exchange(&dispatch).expect("dispatch succeeds"));
    service.handler_mut().wait_for_workers();

    let observe = new_request(ExchangeCommand::Observe {
        profile: contract,
        request,
        accepted: accepted.clone(),
    })
    .expect("observe envelope is valid");
    let observation = observed(service.exchange(&observe).expect("observe succeeds"));
    assert_eq!(observation.state, ExecutionState::Completed);
    assert!(observation.successful);
    assert_eq!(std::fs::read_to_string(&effect_path).expect("effect file reads"), SENTINEL);

    let record = store.load_workflow_exchange(&accepted.execution_identity).expect("load record").expect("record");
    let details = store.load_run_details(crate::engine::RunId(record.run_id)).expect("load details").expect("details");
    let raw_redb = std::fs::read(directory.path().join("lattice.redb")).expect("read redb");
    for surface in [
        format!("{observation:?}"),
        format!("{record:?}"),
        format!("{details:?}"),
        String::from_utf8_lossy(&raw_redb).into_owned(),
    ] {
        assert!(!surface.contains(SENTINEL), "sentinel leaked into workflow_exchange surface");
    }

    // Fail-closed: serve_with_app_config refuses mismatched credential host configuration before
    // binding.
    let mut broken_cfg = app_config;
    broken_cfg.credential_hosts.clear();
    assert_eq!(
        super::serve_with_app_config(store, profile, &broken_cfg, None),
        Err(super::ApplicationError::Runtime)
    );
}
