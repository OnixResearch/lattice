//! Concurrency regression tests for `NodeConfig::Operation` ready-frontier and exact dispatch.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;

use crate::engine::effect::authority;
use crate::engine::effect::dispatch;
use crate::engine::effect::execution;
use crate::engine::effect::runtime;
use crate::engine::executor::Executor;
use crate::engine::executor::NodeStatus;
use crate::engine::executor::RunId;
use crate::engine::frontier;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::Workflow;
use crate::engine::workflow::WorkflowTimestamp;
use crate::operation;

const PARALLEL_SLOTS: u32 = 2;
const TEST_TIMEOUT_SECONDS: u64 = 5;
const TEST_INPUT_BYTES: usize = 4_096;
const TEST_OUTPUT_BYTES: usize = 16_384;
const TEST_ARTIFACT_BYTES: usize = 1_024;
const TEST_FIELD_BYTES: usize = 128;
const TEST_EXECUTABLE_MODE: u32 = 0o700;
const TEST_GRANT_REF: &str = "blake3:3333333333333333333333333333333333333333333333333333333333333333";
const TEST_RECEIPT_REF: &str = "blake3:4444444444444444444444444444444444444444444444444444444444444444";
const TEST_AUTHORITY_REF: &str = "test-operation-concurrency-authority";
const OPERATION_EFFECT: &str = "lattice/operation";
const PROCESS_CONTRACT: &str = "lattice-process";
const PROCESS_ABILITY: &str = "process/execute";

struct OperationAuthorityFacts;

impl dispatch::AuthorityFactsProvider for OperationAuthorityFacts {
    fn load(&self, binding: &authority::IntentBinding) -> Result<authority::AuthorizationFacts, dispatch::Error> {
        if binding.operation.as_str() != OPERATION_EFFECT {
            return Err(dispatch::Error::AuthorityDenied);
        }
        let resource = binding.resource.as_str().to_owned();
        let ability = binding.ability.as_str().to_owned();
        let request_ref = binding.request.as_str().to_owned();
        Ok(authority::AuthorizationFacts {
            binding: binding.clone(),
            evidence: authority::Evidence::VerifiedUcan(basalt::authority_core::AuthorityInput {
                schema: basalt::authority_core::AUTHORITY_INPUT_SCHEMA.to_owned(),
                request: basalt::authority_core::AuthorityRequest {
                    contract_id: PROCESS_CONTRACT.to_owned(),
                    resource: resource.clone(),
                    ability: ability.clone(),
                    request_ref: request_ref.clone(),
                },
                verified_grants: vec![basalt::authority_core::VerifiedGrantRef {
                    grant_ref: TEST_GRANT_REF.to_owned(),
                    verification_receipt_ref: TEST_RECEIPT_REF.to_owned(),
                    resource,
                    ability,
                    kind: basalt::authority_core::VerifiedGrantKind::Direct,
                }],
                verification_receipts: vec![basalt::authority_core::UcanVerificationReceiptRef {
                    receipt_ref: TEST_RECEIPT_REF.to_owned(),
                    request_ref,
                    verified_grant_refs: vec![TEST_GRANT_REF.to_owned()],
                    disposition: basalt::authority_core::VerificationRefDisposition::Current,
                }],
                policy_refs: vec![dispatch::trusted_policy_ref(PROCESS_CONTRACT)],
                caveat: basalt::authority_core::AuthorityCaveatDisposition::Satisfied,
                replay: basalt::authority_core::AuthorityReplayDisposition::Admitted,
                claims: vec![basalt::authority_core::AuthorityClaim::ExactRequest],
                non_claims: basalt::authority_core::REQUIRED_AUTHORITY_NON_CLAIMS.map(str::to_owned).to_vec(),
            }),
            trusted_policy_ref: dispatch::trusted_policy_ref(PROCESS_CONTRACT),
            scope_requirement: authority::ScopeRequirement::UnscopedPermitted,
            scope_snapshot: None,
            revocation: authority::RevocationDisposition::Current,
        })
    }
}

struct NoScope;

impl dispatch::ScopeSnapshotProvider for NoScope {
    fn load_current(
        &self,
        _binding: &authority::IntentBinding,
    ) -> Result<Option<authority::ScopeSnapshotFacts>, dispatch::Error> {
        Ok(None)
    }
}

fn dispatch_shell(store_path: &Path) -> dispatch::Shell {
    let store = crate::store::Store::new(store_path).expect("operation test store");
    dispatch::Shell::new(
        Box::new(OperationAuthorityFacts),
        Box::new(NoScope),
        Box::new(execution::StoreAttempts::new(store)),
        Box::new(runtime::ConfiguredRoots::new(BTreeMap::new())),
    )
}

fn authorized_context(run_id: RunId, store_path: &Path) -> execution::RunContext {
    let shell = dispatch_shell(store_path);
    execution::RunContext::new(
        authority::RunIdentity::new(format!("test-operation-run/{}", run_id.0)).expect("run identity"),
        authority::AuthorityIdentity::new(TEST_AUTHORITY_REF).expect("authority identity"),
        authority::CollaborationScopeBinding::Unscoped,
        std::sync::Arc::new(shell),
    )
}

fn write_rendezvous_script(path: &Path, own_marker: &Path, peer_marker: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    // Uses only POSIX /bin/sh built-ins because operation processes run with a cleared environment.
    let script = format!(
        "#!/bin/sh\nprintf 'started' > '{}'\nwhile [ ! -f '{}' ]; do\n  :\ndone\nprintf '%s\\n' '{{\"valid\":true}}'\n",
        own_marker.display(),
        peer_marker.display(),
    );
    std::fs::write(path, script).expect("write rendezvous script");
    let mut permissions = std::fs::metadata(path).expect("script metadata").permissions();
    permissions.set_mode(TEST_EXECUTABLE_MODE);
    std::fs::set_permissions(path, permissions).expect("chmod rendezvous script");
}

fn operation_plan(root: &Path, name: &str, own_marker: &Path, peer_marker: &Path) -> operation::InvocationPlan {
    let executable = root.join(format!("op-{name}"));
    write_rendezvous_script(&executable, own_marker, peer_marker);
    let repository_root = root.join(format!("repo-{name}"));
    std::fs::create_dir(&repository_root).expect("repository root");
    let executor_identity = operation::identity::executor_file(&executable).expect("executor identity");

    let bounds = operation::Bounds {
        timeout_seconds: TEST_TIMEOUT_SECONDS,
        input_bytes: TEST_INPUT_BYTES,
        output_bytes: TEST_OUTPUT_BYTES,
        artifact_bytes: TEST_ARTIFACT_BYTES,
    };
    let cairn_method = |method_name: &str| operation::model::Method {
        name: method_name.to_string(),
        description: "Rendezvous concurrency test operation".to_string(),
        arguments: operation::model::RecordContract {
            fields: Vec::new(),
            deny_unknown_fields: true,
        },
        output: operation::model::RecordContract {
            fields: vec![operation::model::FieldContract {
                name: "valid".to_string(),
                value_type: operation::model::ValueType::Boolean,
                required: true,
                max_bytes: TEST_FIELD_BYTES,
            }],
            deny_unknown_fields: false,
        },
        preflight: vec![
            operation::model::PreflightCheck::RuntimeAvailable,
            operation::model::PreflightCheck::ExecutableAvailable,
            operation::model::PreflightCheck::RepositoryRootAdmitted,
            operation::model::PreflightCheck::CredentialReferencesValid,
        ],
        capabilities: vec![operation::CapabilityClass::ProcessRead],
        side_effect: operation::model::SideEffectClass::ReadOnly,
    };
    let mut operation_type = operation::OperationType {
        id: "cairn.repository".to_string(),
        schema_version: operation::model::TYPE_SCHEMA_VERSION,
        revision: operation::model::BLAKE3_PREFIX.to_string() + &"0".repeat(operation::model::BLAKE3_HEX_LENGTH),
        description: "Read-only Cairn test operation".to_string(),
        tags: vec!["cairn".to_string(), "read-only".to_string()],
        methods: vec![
            cairn_method(operation::runtime::CAIRN_CHANGE_LIST_METHOD),
            cairn_method(operation::runtime::CAIRN_VALIDATE_METHOD),
        ],
        runtime: operation::model::RuntimeRequirement {
            kind: operation::runtime::CAIRN_RUNTIME_KIND.to_string(),
            key: operation::runtime::CAIRN_RUNTIME_KEY.to_string(),
            executor_identity,
        },
        execution_requirements: operation::ExecutionRequirements::cairn_read_only(),
        capabilities: vec![operation::CapabilityClass::ProcessRead],
        credential_bindings: Vec::new(),
        bounds,
        required_non_claims: operation::model::REQUIRED_NON_CLAIMS.iter().map(|claim| (*claim).to_string()).collect(),
    };
    operation_type.revision = operation::identity::type_revision(&operation_type).expect("type revision");
    let catalog = operation::catalog::validate(operation::Catalog {
        schema: operation::model::CATALOG_SCHEMA.to_string(),
        types: vec![operation_type],
    })
    .expect("valid catalog");

    let definition = operation::OperationInstance {
        id: format!("instance-{name}"),
        display_alias: format!("Instance {name}"),
        type_id: "cairn.repository".to_string(),
        type_revision: catalog.types["cairn.repository"].definition.revision.clone(),
        target: BTreeMap::from([(
            operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
            serde_json::Value::String(repository_root.to_string_lossy().into_owned()),
        )]),
        tags: BTreeMap::from([("environment".to_string(), "test".to_string())]),
        method_defaults: BTreeMap::new(),
        credentials: BTreeMap::new(),
    };
    let instance = operation::instance::validate(
        operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![definition],
        },
        &catalog,
    )
    .expect("valid instance")
    .remove(&format!("instance-{name}"))
    .expect("fixture instance");

    let expected_catalog_identity = catalog.identity.clone();
    let expected_instance_identity = instance.identity.clone();
    let operation_def = &catalog.types["cairn.repository"].definition;
    operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &instance,
        method: operation::runtime::CAIRN_CHANGE_LIST_METHOD,
        arguments: BTreeMap::new(),
        expected_catalog_identity: &expected_catalog_identity,
        expected_instance_identity: &expected_instance_identity,
        runtime: operation::RuntimeFact {
            kind: operation_def.runtime.kind.clone(),
            key: operation_def.runtime.key.clone(),
            executor_identity: operation_def.runtime.executor_identity.clone(),
            executable_path: executable.to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: operation_def.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: vec![operation::CapabilityClass::ProcessRead],
            allow_mutation: false,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("valid operation plan")
}

fn exact_binding(node_id: NodeId, plan: &operation::InvocationPlan) -> authority::IntentBinding {
    let process = operation::runtime::process_request_plan(plan).expect("process plan");
    let payload = runtime::process_plan_identity(&process);
    let request_ref = runtime::dispatch_request_identity(&payload);
    authority::IntentBinding {
        schema: authority::CHOREGRAPH_EFFECT_AUTHORITY_BINDING_SCHEMA.to_owned(),
        run: authority::RunIdentity::new("exact-concurrency-run/1").expect("run identity"),
        machine: authority::MachineIdentity::new("exact-machine").expect("machine identity"),
        workflow_revision: authority::WorkflowRevisionIdentity::new("exact-revision").expect("revision identity"),
        node: authority::NodeIdentity::new(format!("lattice-node/{}", node_id.0)).expect("node identity"),
        transition: authority::TransitionIdentity::new("ready->start").expect("transition identity"),
        operation: authority::OperationIdentity::new(OPERATION_EFFECT).expect("operation identity"),
        resource: authority::ResourceIdentity::new(format!("lattice://process/{}", node_id.0))
            .expect("resource identity"),
        ability: authority::AbilityIdentity::new(PROCESS_ABILITY).expect("ability identity"),
        payload: authority::PayloadIdentity::new(payload).expect("payload identity"),
        request: authority::RequestIdentity::new(request_ref).expect("request identity"),
        policy: authority::PolicyIdentity::new(authority::CHOREGRAPH_EFFECT_AUTHORITY_POLICY_REF)
            .expect("policy identity"),
        authority: authority::AuthorityIdentity::new(TEST_AUTHORITY_REF).expect("authority identity"),
        intent: authority::IntentIdentity::new(format!("exact-intent/{}", node_id.0)).expect("intent identity"),
        scope: authority::CollaborationScopeBinding::Unscoped,
    }
}

#[tokio::test]
async fn disjoint_product_operation_nodes_execute_concurrently() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker_a = dir.path().join("a.started");
    let marker_b = dir.path().join("b.started");

    // Both operations must overlap in real time to satisfy the mutual rendezvous barrier;
    // synchronous execution on the Tokio task times out and fails deterministically.
    let plan_a = operation_plan(dir.path(), "a", &marker_a, &marker_b);
    let plan_b = operation_plan(dir.path(), "b", &marker_b, &marker_a);

    let mut workflow = Workflow::new("parallel-operations", WorkflowTimestamp::epoch());
    let node_a = workflow.add_operation_node("op-a", plan_a);
    let node_b = workflow.add_operation_node("op-b", plan_b);

    let lane_limits = frontier::uniform_lane_limits(PARALLEL_SLOTS);
    let policy = frontier::capacity_policy(PARALLEL_SLOTS, &lane_limits).expect("parallel policy");
    let mut executor = Executor::new()
        .with_frontier_policy(policy)
        .expect("executor policy")
        .with_resolved_resource_alias(node_a, "operation:op-a")
        .expect("op-a alias")
        .with_resolved_resource_alias(node_b, "operation:op-b")
        .expect("op-b alias");
    let context = authorized_context(RunId(1), &dir.path().join("authorized.redb"));

    let (_run_id, steps) = executor.run_authorized(&workflow, &HashMap::new(), &context).await;

    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].node_id, node_a);
    assert_eq!(steps[1].node_id, node_b);
    for step in &steps {
        assert!(
            matches!(step.status, NodeStatus::Completed { .. }),
            "disjoint operation {:?} did not complete concurrently: {:?}",
            step.node_id,
            step.status
        );
    }
}

#[tokio::test]
async fn exact_authorized_operation_nodes_execute_concurrently() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker_a = dir.path().join("exact-a.started");
    let marker_b = dir.path().join("exact-b.started");

    let plan_a = operation_plan(dir.path(), "exact-a", &marker_a, &marker_b);
    let plan_b = operation_plan(dir.path(), "exact-b", &marker_b, &marker_a);

    let mut workflow = Workflow::new("exact-parallel-operations", WorkflowTimestamp::epoch());
    let node_a = workflow.add_operation_node("exact-a", plan_a.clone());
    let node_b = workflow.add_operation_node("exact-b", plan_b.clone());

    let binding_a = exact_binding(node_a, &plan_a);
    let binding_b = exact_binding(node_b, &plan_b);
    let dispatch = dispatch_shell(&dir.path().join("exact.redb"));
    let executor = Executor::new();
    let empty_inputs = HashMap::new();

    let (step_a, step_b) = tokio::join!(
        executor.execute_authorized_node(&workflow, node_a, &empty_inputs, &binding_a, &dispatch),
        executor.execute_authorized_node(&workflow, node_b, &empty_inputs, &binding_b, &dispatch),
    );

    assert!(
        matches!(step_a.status, NodeStatus::Completed { .. }),
        "exact operation a did not complete concurrently: {:?}",
        step_a.status
    );
    assert!(
        matches!(step_b.status, NodeStatus::Completed { .. }),
        "exact operation b did not complete concurrently: {:?}",
        step_b.status
    );
}
