#![allow(
    unknown_lints,
    clippy::expect_used,
    non_trait_imports,
    no_unwrap,
    reason = "integration tests assert directly on structured DX diagnostics and contract invariants"
)]

use lattice::nickel::SafeFailure;
use lattice::workflow_exchange::ApplicationError;
use lattice::workflow_exchange::ProfileError;
use lattice::workflow_exchange::ProfileLoadFailure;
use lattice::workflow_exchange::load_profile;
use lattice_workflow_contract::CapabilityProfile;
use lattice_workflow_contract::ContractLimits;
use lattice_workflow_contract::ControlCapabilities;
use lattice_workflow_contract::EffectClass;
use lattice_workflow_contract::ErrorCode;
use lattice_workflow_contract::GRAPH_SCHEMA;
use lattice_workflow_contract::Identity;
use lattice_workflow_contract::KilnLinkage;
use lattice_workflow_contract::Label;
use lattice_workflow_contract::ObservationPolicy;
use lattice_workflow_contract::PROFILE_SCHEMA;
use lattice_workflow_contract::REQUEST_SCHEMA;
use lattice_workflow_contract::REQUIRED_NON_CLAIMS;
use lattice_workflow_contract::RequestedControls;
use lattice_workflow_contract::SourceValue;
use lattice_workflow_contract::WorkflowGraph;
use lattice_workflow_contract::WorkflowNode;
use lattice_workflow_contract::WorkflowRequest;
use lattice_workflow_contract::graph_identity;
use lattice_workflow_contract::profile_identity;
use lattice_workflow_contract::request_identity;
use lattice_workflow_contract::validate_request;

fn test_identity(ch: char) -> Identity {
    Identity::new(format!("b3:{}", std::iter::repeat_n(ch, 64).collect::<String>())).expect("valid BLAKE3 identity")
}

fn test_label(value: &str) -> Label {
    Label::new(value.to_string()).expect("valid label")
}

fn capability_profile() -> CapabilityProfile {
    CapabilityProfile {
        schema: PROFILE_SCHEMA.to_string(),
        graph_schema: GRAPH_SCHEMA.to_string(),
        platforms: vec![test_label("linux-x86_64")],
        node_kinds: vec![test_label("shell")],
        effect_classes: vec![EffectClass::Build],
        adapter_kinds: vec![test_label("local")],
        controls: ControlCapabilities {
            cancel: true,
            pause: false,
            resume: false,
        },
        limits: ContractLimits {
            maximum_nodes: 32,
            maximum_edges: 64,
            maximum_log_references: 64,
            maximum_log_read_bytes: 65_536,
            maximum_total_log_bytes: 262_144,
        },
        non_claims: REQUIRED_NON_CLAIMS.iter().map(|value| (*value).to_string()).collect(),
    }
}

fn base_graph() -> WorkflowGraph {
    let mut graph = WorkflowGraph {
        schema: GRAPH_SCHEMA.to_string(),
        identity: test_identity('0'),
        nodes: vec![WorkflowNode {
            id: test_label("train"),
            kind: test_label("shell"),
            effect_class: EffectClass::Build,
            adapter_kind: test_label("local"),
            operation_identity: test_identity('1'),
        }],
        edges: Vec::new(),
    };
    graph.identity = graph_identity(&graph);
    graph
}

#[test]
fn nickel_syntax_and_contract_errors_preserve_non_secret_diagnostics_without_double_wrap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let syntax_path = dir.path().join("broken-workflow.ncl");
    std::fs::write(&syntax_path, "{\n  name = \"demo\",\n  bad = let x = in\n}\n").expect("write syntax fixture");

    let error = lattice::nickel::evaluate_file(&syntax_path).expect_err("syntax error must fail");
    assert_eq!(error, SafeFailure::Evaluation);
    let rendered = error.to_string();
    assert!(error.detail().is_some(), "expected structured detail, got: {rendered}");
    assert!(
        rendered.contains("evaluation error"),
        "expected structured evaluation label, got: {rendered}"
    );
    if let Some(line) = error.line() {
        assert!(line > 0, "line number must be 1-based when reported: {rendered}");
    }
    assert!(
        !rendered.contains(syntax_path.to_string_lossy().as_ref()),
        "host path must not leak: {rendered}"
    );
    assert!(
        !rendered.contains("Nickel evaluation failed"),
        "SafeError must not repeat 'Nickel evaluation failed': {rendered}"
    );

    let contract_err = lattice::nickel::evaluate_source("let x | Number = \"not-a-number\" in { value = x }")
        .expect_err("contract violation must fail");
    assert_eq!(contract_err, SafeFailure::ContractViolation);
    let contract_rendered = contract_err.to_string();
    assert!(
        contract_rendered.contains("contract violation"),
        "expected contract violation label, got: {contract_rendered}"
    );
    assert!(
        contract_rendered.contains("Number") || contract_rendered.contains("blame") || contract_rendered.contains("contract"),
        "expected actionable contract diagnostic, got: {contract_rendered}"
    );
}

#[test]
fn nickel_diagnostics_redact_secret_values_and_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secret_dir = dir.path().join("token=super_secret_value_123");
    std::fs::create_dir_all(&secret_dir).expect("create secret dir");
    let file_path = secret_dir.join("config.ncl");
    std::fs::write(
        &file_path,
        "let x | Number = \"password=hunter2_secret_999\" in { value = x }",
    )
    .expect("write secret fixture");

    let error = lattice::nickel::evaluate_file(&file_path).expect_err("contract error must fail");
    let rendered = error.to_string();
    assert!(!rendered.contains("super_secret_value_123"), "path secret leaked: {rendered}");
    assert!(!rendered.contains("hunter2_secret_999"), "value secret leaked: {rendered}");
}

fn json_to_nickel(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(flag) => flag.to_string(),
        serde_json::Value::Number(num) => num.to_string(),
        serde_json::Value::String(text) => serde_json::to_string(text).expect("json string"),
        serde_json::Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(json_to_nickel).collect();
            format!("[{}]", rendered.join(", "))
        }
        serde_json::Value::Object(map) => {
            let rendered: Vec<String> = map
                .iter()
                .map(|(key, val)| format!("{} = {}", serde_json::to_string(key).expect("json key"), json_to_nickel(val)))
                .collect();
            format!("{{ {} }}", rendered.join(", "))
        }
    }
}

fn write_profile_as_nickel(path: &std::path::Path, profile: &lattice::workflow_exchange::HandlerProfile) {
    let value = serde_json::to_value(profile).expect("profile to json value");
    std::fs::write(path, json_to_nickel(&value)).expect("write nickel profile");
}

#[test]
fn workflow_exchange_load_profile_preserves_stage_and_profile_error_variant() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Nickel syntax error stage
    let broken_ncl = dir.path().join("broken-profile.ncl");
    std::fs::write(&broken_ncl, "let x = in").expect("write broken ncl");
    let ncl_err = load_profile(&broken_ncl).expect_err("broken nickel profile must fail");
    assert!(
        matches!(ncl_err, ApplicationError::Profile(ProfileLoadFailure::Nickel(_))),
        "expected Nickel stage, got: {ncl_err:?}"
    );
    let ncl_display = ncl_err.to_string();
    assert!(ncl_display.contains("nickel evaluation"), "missing stage: {ncl_display}");
    assert!(
        !ncl_display.contains(broken_ncl.to_string_lossy().as_ref()),
        "host path leaked: {ncl_display}"
    );

    // 2. JSON/serde decode stage (missing field)
    let missing_field = dir.path().join("missing-field.ncl");
    std::fs::write(&missing_field, "{ schema = \"lattice.workflow-exchange-handler-profile.v1\" }")
        .expect("write incomplete profile");
    let decode_err = load_profile(&missing_field).expect_err("incomplete profile must fail decode");
    assert!(
        matches!(decode_err, ApplicationError::Profile(ProfileLoadFailure::Decode(_))),
        "expected Decode stage, got: {decode_err:?}"
    );
    let decode_display = decode_err.to_string();
    assert!(decode_display.contains("profile decode"), "missing stage: {decode_display}");
    assert!(
        decode_display.contains("missing field"),
        "expected missing field detail, got: {decode_display}"
    );

    // 3. Validation stage with exact ProfileError variant names
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let valid_path = root.join("tests/fixtures/workflow-exchange-handler/profile-valid.ncl");
    let valid_profile = match load_profile(&valid_path).expect("valid fixture profile loads") {
        lattice::workflow_exchange::VersionedHandlerProfile::V1(profile) => profile,
        lattice::workflow_exchange::VersionedHandlerProfile::V2(_) => panic!("expected v1 fixture profile"),
    };

    let mut zero_active_profile = valid_profile.clone();
    zero_active_profile.maximum_active_executions = 0;
    let zero_active_path = dir.path().join("zero-active.ncl");
    write_profile_as_nickel(&zero_active_path, &zero_active_profile);
    let active_err = load_profile(&zero_active_path).expect_err("zero active profile must fail validation");
    assert_eq!(
        active_err,
        ApplicationError::Profile(ProfileLoadFailure::Validation(ProfileError::ActiveLimit))
    );
    assert!(
        active_err.to_string().contains("ActiveLimit"),
        "expected ActiveLimit in Display: {active_err}"
    );

    let mut empty_routes_profile = valid_profile.clone();
    empty_routes_profile.routes.clear();
    let empty_routes_path = dir.path().join("empty-routes.ncl");
    write_profile_as_nickel(&empty_routes_path, &empty_routes_profile);
    let route_err = load_profile(&empty_routes_path).expect_err("empty routes profile must fail validation");
    assert_eq!(
        route_err,
        ApplicationError::Profile(ProfileLoadFailure::Validation(ProfileError::RouteLimit))
    );
    assert!(
        route_err.to_string().contains("RouteLimit"),
        "expected RouteLimit in Display: {route_err}"
    );

    let mut bad_socket_profile = valid_profile.clone();
    bad_socket_profile.socket_path = std::path::PathBuf::from("relative/workflow.sock");
    let bad_socket_path = dir.path().join("bad-socket.ncl");
    write_profile_as_nickel(&bad_socket_path, &bad_socket_profile);
    let socket_err = load_profile(&bad_socket_path).expect_err("relative socket must fail");
    assert_eq!(
        socket_err,
        ApplicationError::Profile(ProfileLoadFailure::Validation(ProfileError::SocketPath))
    );
    assert!(
        socket_err.to_string().contains("SocketPath"),
        "expected SocketPath in Display: {socket_err}"
    );

    let mut bad_non_claims_profile = valid_profile.clone();
    bad_non_claims_profile.non_claims.pop();
    let bad_non_claims_path = dir.path().join("bad-non-claims.ncl");
    write_profile_as_nickel(&bad_non_claims_path, &bad_non_claims_profile);
    let non_claims_err = load_profile(&bad_non_claims_path).expect_err("missing non-claim must fail");
    assert_eq!(
        non_claims_err,
        ApplicationError::Profile(ProfileLoadFailure::Validation(ProfileError::NonClaims))
    );
    assert!(
        non_claims_err.to_string().contains("NonClaims"),
        "expected NonClaims in Display: {non_claims_err}"
    );

    let mut dup_route_profile = valid_profile;
    let first_route = dup_route_profile.routes[0].clone();
    dup_route_profile.routes.push(first_route);
    let dup_route_path = dir.path().join("dup-route.ncl");
    write_profile_as_nickel(&dup_route_path, &dup_route_profile);
    let route_order_err = load_profile(&dup_route_path).expect_err("duplicate route must fail RouteOrder");
    assert_eq!(
        route_order_err,
        ApplicationError::Profile(ProfileLoadFailure::Validation(ProfileError::RouteOrder))
    );
    assert!(
        route_order_err.to_string().contains("RouteOrder"),
        "expected RouteOrder in Display: {route_order_err}"
    );
}

#[test]
fn workflow_request_supports_non_kiln_consumers_without_forging_kiln_hashes() {
    let profile = capability_profile();
    let mut non_kiln = WorkflowRequest {
        schema: REQUEST_SCHEMA.to_string(),
        identity: test_identity('0'),
        idempotency_key: test_identity('2'),
        profile_identity: profile_identity(&profile),
        platform: test_label("linux-x86_64"),
        kiln: None,
        consumer_ref: Some(SourceValue::new("rsi-lab/nemotron-phase3-fork-rsi/gen-1".to_string()).expect("valid ref")),
        source: None,
        graph: base_graph(),
        controls: RequestedControls {
            cancel: true,
            pause: false,
            resume: false,
        },
        observation: ObservationPolicy {
            maximum_log_references: 16,
            maximum_log_read_bytes: 16_384,
            maximum_total_log_bytes: 65_536,
        },
    };
    non_kiln.identity = request_identity(&non_kiln);

    assert_eq!(validate_request(&profile, &non_kiln), Ok(()));

    // Wire JSON omits "kiln" and preserves "consumer_ref"
    let json = serde_json::to_string(&non_kiln).expect("serialize non-kiln request");
    assert!(!json.contains("\"kiln\""), "kiln should be omitted when None: {json}");
    assert!(
        json.contains("\"consumer_ref\":\"rsi-lab/nemotron-phase3-fork-rsi/gen-1\""),
        "consumer_ref should serialize cleanly: {json}"
    );
    let roundtrip: WorkflowRequest = serde_json::from_str(&json).expect("deserialize non-kiln request");
    assert_eq!(roundtrip, non_kiln);
    assert_eq!(validate_request(&profile, &roundtrip), Ok(()));

    // Changing consumer_ref without recomputing identity fails closed
    let mut tampered = non_kiln.clone();
    tampered.consumer_ref = Some(SourceValue::new("rsi-lab/nemotron-phase3-fork-rsi/gen-2".to_string()).expect("valid ref"));
    let err = validate_request(&profile, &tampered).expect_err("tampered consumer_ref must fail identity check");
    assert_eq!(err.code, ErrorCode::RequestIdentityMismatch);

    // Kiln-less request with no consumer_ref also validates and has distinct identity
    let mut bare = non_kiln.clone();
    bare.consumer_ref = None;
    bare.identity = request_identity(&bare);
    assert_ne!(bare.identity, non_kiln.identity);
    assert_eq!(validate_request(&profile, &bare), Ok(()));

    // Kiln-bound request omits consumer_ref on wire and remains valid
    let mut kiln_bound = bare.clone();
    kiln_bound.kiln = Some(KilnLinkage {
        effect_identity: test_identity('3'),
        attempt_identity: test_identity('4'),
        candidate_identity: test_identity('5'),
        pipeline_revision_identity: test_identity('6'),
        workflow_policy_identity: test_identity('7'),
    });
    kiln_bound.identity = request_identity(&kiln_bound);
    assert_ne!(kiln_bound.identity, bare.identity);
    assert_eq!(validate_request(&profile, &kiln_bound), Ok(()));
    let kiln_json = serde_json::to_string(&kiln_bound).expect("serialize kiln request");
    assert!(!kiln_json.contains("\"consumer_ref\""), "consumer_ref should be omitted when None");
}
