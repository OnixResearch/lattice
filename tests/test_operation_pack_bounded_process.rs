//! End-to-end shift-left regression tests for generic admitted `bounded_process`
//! operation-pack execution and explicit approval-bound mutation authority.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use lattice::operation;
use lattice::operation::runtime::pack::PACK_INVOCATION_SCHEMA;
use lattice::operation::runtime::pack::PackInvocationEnvelope;
use lattice::operation_pack as pack;

const EXECUTABLE_MODE: u32 = 0o755;
const ANALYZER_OUTPUT_SCHEMA_ID: &str = "b3:e5f7781ff222896bf47b4e06857b6c0fef7ca6b253c1c3136639bf48acd81559";
const ANALYZER_RETENTION_ID: &str = "b3:2f5506bb11764e2e098b6ee4f773a5210d86c3c3e8b48b0145f4da2327ebb8e9";
const PACK_LICENSE: &str = "Apache-2.0";

const ANALYZER_SCRIPT: &str = r##"#!/bin/sh
set -eu
if [ "${1:-}" != "analyze" ]; then
  exit 2
fi
while IFS= read -r line || [ -n "$line" ]; do
  :
done
printf '%s\n' '{"schema":"lattice.operation-pack-analyzer-output.v1","structured":{"summary":"generic pack analysis"},"markdown":"# Summary\n\nGeneric bounded_process pack analysis.","non_claims":["analyzer output does not strengthen the original operation observation"]}'
"##;

fn nickel(value: &impl serde::Serialize) -> String {
    fn literal(value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::Object(fields) => format!(
                "{{{}}}",
                fields
                    .iter()
                    .map(|(key, value)| format!("{} = {}", serde_json::to_string(key).unwrap(), literal(value)))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            serde_json::Value::Array(values) => {
                format!("[{}]", values.iter().map(literal).collect::<Vec<_>>().join(","))
            }
            value => value.to_string(),
        }
    }
    literal(&serde_json::to_value(value).expect("fixture value"))
}

fn write_executable(path: &Path, script: &str) {
    std::fs::write(path, script).expect("write executable");
    let mut permissions = std::fs::metadata(path).expect("executable metadata").permissions();
    permissions.set_mode(EXECUTABLE_MODE);
    std::fs::set_permissions(path, permissions).expect("chmod executable");
}

struct PackFixtureConfig<'a> {
    catalog_runtime_kind: &'a str,
    read_only_script: &'a str,
    mutating_script: &'a str,
    read_only_deny_unknown_output: bool,
    read_only_input_bytes: usize,
    mutating_binds_approval_field: bool,
    include_repository_root_target: bool,
}

struct PackFixture {
    root: tempfile::TempDir,
    pack_root: PathBuf,
    repository_root: PathBuf,
    instances_path: PathBuf,
    data_dir: PathBuf,
    admitted: pack::AdmittedPack,
    read_only_type_revision: String,
    mutating_type_revision: String,
    pack_bindings: Vec<operation::AdmittedPackBinding>,
}

impl PackFixture {
    fn build(cfg: PackFixtureConfig<'_>) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let pack_root = root.path().join("pack");
        std::fs::create_dir(&pack_root).expect("pack dir");
        let repository_root = root.path().join("repo");
        std::fs::create_dir(&repository_root).expect("repo dir");
        let data_dir = root.path().join("data");

        let ro_exec = pack_root.join("acme-read-only-runtime");
        write_executable(&ro_exec, cfg.read_only_script);
        let mut_exec = pack_root.join("acme-mutating-runtime");
        write_executable(&mut_exec, cfg.mutating_script);
        let analyzer_exec = pack_root.join("acme-analyzer");
        write_executable(&analyzer_exec, ANALYZER_SCRIPT);

        let ro_executor_id = operation::identity::executor_file(&ro_exec).expect("ro executor id");
        let mut_executor_id = operation::identity::executor_file(&mut_exec).expect("mut executor id");

        let ro_preflight = if cfg.include_repository_root_target {
            vec![
                operation::model::PreflightCheck::RuntimeAvailable,
                operation::model::PreflightCheck::ExecutableAvailable,
                operation::model::PreflightCheck::RepositoryRootAdmitted,
                operation::model::PreflightCheck::CredentialReferencesValid,
            ]
        } else {
            vec![
                operation::model::PreflightCheck::RuntimeAvailable,
                operation::model::PreflightCheck::ExecutableAvailable,
                operation::model::PreflightCheck::CredentialReferencesValid,
            ]
        };

        let mut ro_type = operation::OperationType {
            id: "acme.inspect".to_string(),
            schema_version: operation::model::TYPE_SCHEMA_VERSION,
            revision: String::new(),
            description: "Generic third-party bounded_process read-only inspection".to_string(),
            tags: vec!["acme".to_string(), "read-only".to_string()],
            methods: vec![operation::model::Method {
                name: "inspect_state".to_string(),
                description: "Inspect bounded state".to_string(),
                arguments: operation::model::RecordContract {
                    fields: vec![operation::model::FieldContract {
                        name: "query".to_string(),
                        value_type: operation::model::ValueType::String,
                        required: true,
                        max_bytes: 4096,
                    }],
                    deny_unknown_fields: true,
                },
                output: operation::model::RecordContract {
                    fields: vec![
                        operation::model::FieldContract {
                            name: "args_seen".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: true,
                            max_bytes: 512,
                        },
                        operation::model::FieldContract {
                            name: "count".to_string(),
                            value_type: operation::model::ValueType::Integer,
                            required: true,
                            max_bytes: 32,
                        },
                        operation::model::FieldContract {
                            name: "env_clean".to_string(),
                            value_type: operation::model::ValueType::Boolean,
                            required: true,
                            max_bytes: 16,
                        },
                        operation::model::FieldContract {
                            name: "received_envelope".to_string(),
                            value_type: operation::model::ValueType::Object,
                            required: true,
                            max_bytes: 16384,
                        },
                    ],
                    deny_unknown_fields: cfg.read_only_deny_unknown_output,
                },
                preflight: ro_preflight,
                capabilities: vec![operation::CapabilityClass::ProcessRead],
                side_effect: operation::model::SideEffectClass::ReadOnly,
            }],
            runtime: operation::model::RuntimeRequirement {
                kind: cfg.catalog_runtime_kind.to_string(),
                key: "acme-inspect-v1".to_string(),
                executor_identity: ro_executor_id,
            },
            execution_requirements: operation::ExecutionRequirements {
                format: operation::backend::ExecutionFormat::NativeBinary,
                filesystem: operation::backend::FilesystemSemantics::ReadOnlyFilesystem,
                network: operation::backend::NetworkPosture::NetworkDenied,
                process: operation::backend::ProcessModel::SingleProcess,
                terminal: operation::backend::TerminalNeed::NoTerminal,
                peripheral: operation::backend::PeripheralNeed::NoPeripheral,
                persistence: operation::backend::PersistenceNeed::Ephemeral,
                isolation: operation::backend::IsolationClaim::GuardedProcessIsolation,
                resources: operation::ResourceRequirements {
                    memory_bytes: 67_108_864,
                    storage_bytes: 4_194_304,
                    cpu_milliseconds: 30_000,
                    wall_milliseconds: 30_000,
                },
            },
            capabilities: vec![operation::CapabilityClass::ProcessRead],
            credential_bindings: Vec::new(),
            bounds: operation::Bounds {
                timeout_seconds: 30,
                input_bytes: cfg.read_only_input_bytes,
                output_bytes: 65_536,
                artifact_bytes: 4_096,
            },
            required_non_claims: operation::model::REQUIRED_NON_CLAIMS.iter().map(|s| (*s).to_string()).collect(),
        };
        ro_type.revision = operation::identity::type_revision(&ro_type).expect("ro type revision");

        let mut mut_arg_fields = vec![operation::model::FieldContract {
            name: "target_key".to_string(),
            value_type: operation::model::ValueType::String,
            required: true,
            max_bytes: 128,
        }];
        if cfg.mutating_binds_approval_field {
            mut_arg_fields.insert(0, operation::model::FieldContract {
                name: "approval_token_digest".to_string(),
                value_type: operation::model::ValueType::String,
                required: true,
                max_bytes: 128,
            });
        }

        let mut mut_type = operation::OperationType {
            id: "acme.mutate".to_string(),
            schema_version: operation::model::TYPE_SCHEMA_VERSION,
            revision: String::new(),
            description: "Generic third-party bounded_process approval-gated mutation".to_string(),
            tags: vec!["acme".to_string(), "mutation".to_string()],
            methods: vec![operation::model::Method {
                name: "apply_change".to_string(),
                description: "Apply bounded state mutation behind explicit approval".to_string(),
                arguments: operation::model::RecordContract {
                    fields: mut_arg_fields,
                    deny_unknown_fields: true,
                },
                output: operation::model::RecordContract {
                    fields: vec![
                        operation::model::FieldContract {
                            name: "applied".to_string(),
                            value_type: operation::model::ValueType::Boolean,
                            required: true,
                            max_bytes: 16,
                        },
                        operation::model::FieldContract {
                            name: "change_ref".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: true,
                            max_bytes: 256,
                        },
                    ],
                    deny_unknown_fields: true,
                },
                preflight: vec![
                    operation::model::PreflightCheck::RuntimeAvailable,
                    operation::model::PreflightCheck::ExecutableAvailable,
                    operation::model::PreflightCheck::CredentialReferencesValid,
                ],
                capabilities: vec![operation::CapabilityClass::ProcessRead, operation::CapabilityClass::FileRead],
                side_effect: operation::model::SideEffectClass::Mutation,
            }],
            runtime: operation::model::RuntimeRequirement {
                kind: cfg.catalog_runtime_kind.to_string(),
                key: "acme-mutate-v1".to_string(),
                executor_identity: mut_executor_id,
            },
            execution_requirements: operation::ExecutionRequirements {
                format: operation::backend::ExecutionFormat::NativeBinary,
                filesystem: operation::backend::FilesystemSemantics::WritableWorkspace,
                network: operation::backend::NetworkPosture::NetworkDenied,
                process: operation::backend::ProcessModel::SingleProcess,
                terminal: operation::backend::TerminalNeed::NoTerminal,
                peripheral: operation::backend::PeripheralNeed::NoPeripheral,
                persistence: operation::backend::PersistenceNeed::DurableWorkspace,
                isolation: operation::backend::IsolationClaim::GuardedProcessIsolation,
                resources: operation::ResourceRequirements {
                    memory_bytes: 67_108_864,
                    storage_bytes: 4_194_304,
                    cpu_milliseconds: 30_000,
                    wall_milliseconds: 30_000,
                },
            },
            capabilities: vec![operation::CapabilityClass::ProcessRead, operation::CapabilityClass::FileRead],
            credential_bindings: Vec::new(),
            bounds: operation::Bounds {
                timeout_seconds: 30,
                input_bytes: 65_536,
                output_bytes: 65_536,
                artifact_bytes: 4_096,
            },
            required_non_claims: operation::model::REQUIRED_NON_CLAIMS.iter().map(|s| (*s).to_string()).collect(),
        };
        mut_type.revision = operation::identity::type_revision(&mut_type).expect("mut type revision");

        let catalog = operation::Catalog {
            schema: operation::model::CATALOG_SCHEMA.to_string(),
            types: vec![ro_type.clone(), mut_type.clone()],
        };
        let catalog_bytes = nickel(&catalog).into_bytes();
        let catalog_path = pack_root.join("operation-catalog.ncl");
        std::fs::write(&catalog_path, &catalog_bytes).expect("write catalog");

        let ro_bytes = std::fs::read(&ro_exec).expect("read ro exec");
        let mut_bytes = std::fs::read(&mut_exec).expect("read mut exec");
        let analyzer_bytes = std::fs::read(&analyzer_exec).expect("read analyzer exec");

        let platform = pack::shell::platform_label();
        let manifest = pack::Manifest {
            schema: pack::model::MANIFEST_SCHEMA.to_string(),
            pack_id: "acme.generic-operations".to_string(),
            description: "Third-party generic bounded_process test operation pack".to_string(),
            contents: vec![
                pack::ContentItem {
                    id: "operation-catalog".to_string(),
                    role: pack::ContentRole::OperationCatalog,
                    path: "operation-catalog.ncl".to_string(),
                    content_identity: pack::content_identity(&catalog_bytes),
                    byte_length: catalog_bytes.len() as u64,
                    media_class: "nickel".to_string(),
                },
                pack::ContentItem {
                    id: "runtime-analyzer".to_string(),
                    role: pack::ContentRole::RuntimeArtifact,
                    path: "acme-analyzer".to_string(),
                    content_identity: pack::content_identity(&analyzer_bytes),
                    byte_length: analyzer_bytes.len() as u64,
                    media_class: "executable".to_string(),
                },
                pack::ContentItem {
                    id: "runtime-mutating".to_string(),
                    role: pack::ContentRole::RuntimeArtifact,
                    path: "acme-mutating-runtime".to_string(),
                    content_identity: pack::content_identity(&mut_bytes),
                    byte_length: mut_bytes.len() as u64,
                    media_class: "executable".to_string(),
                },
                pack::ContentItem {
                    id: "runtime-read-only".to_string(),
                    role: pack::ContentRole::RuntimeArtifact,
                    path: "acme-read-only-runtime".to_string(),
                    content_identity: pack::content_identity(&ro_bytes),
                    byte_length: ro_bytes.len() as u64,
                    media_class: "executable".to_string(),
                },
            ],
            operations: vec![
                pack::OperationBinding {
                    type_id: ro_type.id.clone(),
                    type_revision: ro_type.revision.clone(),
                    catalog_content_id: "operation-catalog".to_string(),
                    runtime_id: "acme-read-only-runtime".to_string(),
                    launch_label: "acme-inspect-v1".to_string(),
                    methods: vec!["inspect_state".to_string()],
                },
                pack::OperationBinding {
                    type_id: mut_type.id.clone(),
                    type_revision: mut_type.revision.clone(),
                    catalog_content_id: "operation-catalog".to_string(),
                    runtime_id: "acme-mutating-runtime".to_string(),
                    launch_label: "acme-mutate-v1".to_string(),
                    methods: vec!["apply_change".to_string()],
                },
            ],
            runtimes: vec![
                pack::RuntimeArtifact {
                    id: "acme-analyzer-runtime".to_string(),
                    content_id: "runtime-analyzer".to_string(),
                    kind: "bounded_process".to_string(),
                    launch_labels: vec!["analyze".to_string()],
                    platforms: vec![platform.clone()],
                    capabilities: vec![operation::CapabilityClass::ProcessRead],
                    timeout_seconds: 15,
                    input_bytes: 65_536,
                    output_bytes: 65_536,
                    clear_environment: true,
                    wasm: None,
                },
                pack::RuntimeArtifact {
                    id: "acme-mutating-runtime".to_string(),
                    content_id: "runtime-mutating".to_string(),
                    kind: "bounded_process".to_string(),
                    launch_labels: vec!["acme-mutate-v1".to_string()],
                    platforms: vec![platform.clone()],
                    capabilities: vec![operation::CapabilityClass::ProcessRead, operation::CapabilityClass::FileRead],
                    timeout_seconds: 60,
                    input_bytes: 65_536,
                    output_bytes: 65_536,
                    clear_environment: true,
                    wasm: None,
                },
                pack::RuntimeArtifact {
                    id: "acme-read-only-runtime".to_string(),
                    content_id: "runtime-read-only".to_string(),
                    kind: "bounded_process".to_string(),
                    launch_labels: vec!["acme-inspect-v1".to_string()],
                    platforms: vec![platform.clone()],
                    capabilities: vec![operation::CapabilityClass::ProcessRead],
                    timeout_seconds: 60,
                    input_bytes: 65_536,
                    output_bytes: 65_536,
                    clear_environment: true,
                    wasm: None,
                },
            ],
            analyzers: vec![pack::AnalyzerManifest {
                id: "summary".to_string(),
                scope: pack::AnalyzerScope::Method,
                data_view: vec![pack::AnalyzerDataView::RunMetadata, pack::AnalyzerDataView::ExactDataReferences],
                required: true,
                runtime_id: "acme-analyzer-runtime".to_string(),
                launch_label: "analyze".to_string(),
                input_bytes: 65_536,
                timeout_seconds: 15,
                output_bytes: 65_536,
                output_schema_identity: ANALYZER_OUTPUT_SCHEMA_ID.to_string(),
                markdown_allowed: true,
                maximum_markdown_bytes: 65_536,
                retention_identity: ANALYZER_RETENTION_ID.to_string(),
                sensitivity: lattice::operation_data::SensitivityClass::Internal,
                required_non_claims: vec![
                    "analyzer output does not strengthen the original operation observation".to_string(),
                ],
            }],
            skills: Vec::new(),
            dependencies: Vec::new(),
            platforms: vec![platform.clone()],
            admission: pack::AdmissionProfile {
                identity: pack::content_identity(b"acme-admission-profile"),
                required_evidence: Vec::new(),
                allowed_licenses: vec![PACK_LICENSE.to_string()],
                allowed_capabilities: vec![
                    operation::CapabilityClass::ProcessRead,
                    operation::CapabilityClass::FileRead,
                ],
            },
            release: pack::ReleaseMetadata {
                display_version: "1.0.0".to_string(),
                channel: pack::ReleaseChannel::Beta,
                deprecated: false,
                superseded_by: None,
                publication_epoch_seconds: None,
            },
            licenses: vec![PACK_LICENSE.to_string()],
            probe: None,
            required_non_claims: pack::model::REQUIRED_NON_CLAIMS.iter().map(|s| (*s).to_string()).collect(),
            workflow_bundles: Vec::new(),
        };
        std::fs::write(pack_root.join("manifest.ncl"), nickel(&manifest)).expect("write manifest");

        let candidate = pack::shell::load(&pack_root).expect("load pack candidate");
        let facts = pack::AdmissionFacts {
            trusted_pack_identity: candidate.pack_identity.clone(),
            platform,
            dependency_identities: BTreeMap::new(),
            allowed_licenses: vec![PACK_LICENSE.to_string()],
            allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
            evidence: BTreeMap::new(),
        };
        let lock = pack::create_lock(&candidate, &facts).expect("create lock");
        let admitted = pack::admit(&candidate, &lock, &facts).expect("admit pack");

        let mut ro_target = BTreeMap::from([("tenant".to_string(), serde_json::json!("sandbox"))]);
        if cfg.include_repository_root_target {
            ro_target.insert(
                operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
                serde_json::json!(repository_root.to_string_lossy().into_owned()),
            );
        }
        let mut_target = BTreeMap::from([("tenant".to_string(), serde_json::json!("sandbox"))]);

        let instances = operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![
                operation::OperationInstance {
                    id: "acme-mut-instance".to_string(),
                    display_alias: "Acme mutating instance".to_string(),
                    type_id: mut_type.id.clone(),
                    type_revision: mut_type.revision.clone(),
                    target: mut_target,
                    tags: BTreeMap::from([("env".to_string(), "test".to_string())]),
                    method_defaults: BTreeMap::new(),
                    credentials: BTreeMap::new(),
                },
                operation::OperationInstance {
                    id: "acme-ro-instance".to_string(),
                    display_alias: "Acme read-only instance".to_string(),
                    type_id: ro_type.id.clone(),
                    type_revision: ro_type.revision.clone(),
                    target: ro_target,
                    tags: BTreeMap::from([("env".to_string(), "test".to_string())]),
                    method_defaults: BTreeMap::new(),
                    credentials: BTreeMap::new(),
                },
            ],
        };
        let instances_path = root.path().join("instances.ncl");
        std::fs::write(&instances_path, nickel(&instances)).expect("write instances");

        let pack_bindings = vec![
            operation::AdmittedPackBinding {
                type_id: ro_type.id.clone(),
                type_revision: ro_type.revision.clone(),
                launch_label: "acme-inspect-v1".to_string(),
                capabilities: vec![operation::CapabilityClass::ProcessRead],
                timeout_secs: 60,
                input_bytes: 65_536,
                output_bytes: 65_536,
            },
            operation::AdmittedPackBinding {
                type_id: mut_type.id.clone(),
                type_revision: mut_type.revision.clone(),
                launch_label: "acme-mutate-v1".to_string(),
                capabilities: vec![operation::CapabilityClass::ProcessRead, operation::CapabilityClass::FileRead],
                timeout_secs: 60,
                input_bytes: 65_536,
                output_bytes: 65_536,
            },
        ];

        Self {
            root,
            pack_root,
            repository_root,
            instances_path,
            data_dir,
            admitted,
            read_only_type_revision: ro_type.revision,
            mutating_type_revision: mut_type.revision,
            pack_bindings,
        }
    }

    fn app_config(&self) -> lattice::config::AppConfig {
        lattice::config::AppConfig {
            data_dir: self.data_dir.clone(),
            ..lattice::config::AppConfig::default()
        }
    }
}

const VALID_READ_ONLY_SCRIPT: &str = r#"#!/bin/sh
set -eu
stdin_payload=""
while IFS= read -r line || [ -n "$line" ]; do
  stdin_payload="${stdin_payload}${line}"
done
env_clean="true"
if [ -n "${LATTICE_TEST_AMBIENT_SECRET:-}" ]; then
  env_clean="false"
fi
printf '{"args_seen":"%s %s","count":3,"env_clean":%s,"received_envelope":%s}\n' "${1:-}" "${2:-}" "$env_clean" "$stdin_payload"
"#;

const VALID_MUTATING_SCRIPT: &str = r#"#!/bin/sh
set -eu
while IFS= read -r line || [ -n "$line" ]; do
  :
done
printf '{"applied":true,"change_ref":"%s:%s"}\n' "${1:-}" "${2:-}"
"#;

#[test]
fn generic_bounded_process_read_only_executes_publishes_and_runs_analyzer() {
    for (catalog_runtime_kind, include_repository_root_target) in
        [("bounded_process", true), ("process", true), ("bounded_process", false)]
    {
        let fixture = PackFixture::build(PackFixtureConfig {
            catalog_runtime_kind,
            read_only_script: VALID_READ_ONLY_SCRIPT,
            mutating_script: VALID_MUTATING_SCRIPT,
            read_only_deny_unknown_output: true,
            read_only_input_bytes: 65_536,
            mutating_binds_approval_field: true,
            include_repository_root_target,
        });
        let app_config = fixture.app_config();
        let report = pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"workers-active"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
        })
        .expect("generic bounded_process read-only execution");

        assert_eq!(report.status, pack::shell::execution::Status::Completed);
        assert_eq!(report.operation_state, operation::RunState::Completed);
        let version_id = report.operation_data_version.as_deref().expect("published operation data version");
        assert_eq!(report.analyzer_outcomes.len(), 1);
        assert_eq!(report.analyzer_outcomes[0].status, pack::analyzer::Status::Completed);
        assert!(report.output_content_omitted);
        assert!(report.credentials_omitted);
        assert!(report.private_paths_omitted);

        let store_path = lattice::config::store_path(&fixture.data_dir);
        let plane = lattice::operation_data::Plane::open(&store_path, &fixture.data_dir).expect("operation data plane");
        let records = plane.list_metadata().expect("list metadata");
        assert_eq!(records.len(), 2, "expected operation output and post-operation analyzer records");

        let metadata = plane.load_metadata(version_id).expect("load metadata").expect("published metadata");
        let payload_bytes = plane.read_payload(&metadata).expect("read published payload");
        let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).expect("parse published payload");
        assert_eq!(payload["args_seen"], serde_json::json!("acme-inspect-v1 inspect_state"));
        assert_eq!(payload["env_clean"], serde_json::json!(true));
        let envelope: PackInvocationEnvelope = serde_json::from_value(payload["received_envelope"].clone())
            .expect("strict lattice.operation-pack-invocation.v1 envelope");
        assert_eq!(envelope.schema, PACK_INVOCATION_SCHEMA);
        assert_eq!(envelope.type_id, "acme.inspect");
        assert_eq!(envelope.type_revision, fixture.read_only_type_revision);
        assert_eq!(envelope.instance_id, "acme-ro-instance");
        assert_eq!(envelope.method, "inspect_state");
        assert_eq!(envelope.launch_label, "acme-inspect-v1");
        assert_eq!(envelope.arguments.get("query"), Some(&serde_json::json!("workers-active")));
        assert_eq!(envelope.target.get("tenant"), Some(&serde_json::json!("sandbox")));
        assert_eq!(envelope.invocation_identity, report.invocation_identity);
    }
}

#[test]
fn contract_violating_output_unknown_or_missing_field_is_deterministically_rejected() {
    let unknown_field_script = r#"#!/bin/sh
set -eu
while IFS= read -r line || [ -n "$line" ]; do :; done
printf '%s\n' '{"args_seen":"acme-inspect-v1 inspect_state","count":1,"env_clean":true,"received_envelope":{},"undeclared_extra":42}'
"#;
    let fixture_unknown = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: unknown_field_script,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: false,
    });
    let app_config = fixture_unknown.app_config();
    let report = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture_unknown.pack_root,
        admitted: &fixture_unknown.admitted,
        instances_path: &fixture_unknown.instances_path,
        instance_id: "acme-ro-instance",
        method: "inspect_state",
        arguments_json: r#"{"query":"unknown-field"}"#,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: None,
    })
    .expect("deterministic rejection returns durable report");
    assert_eq!(report.status, pack::shell::execution::Status::Failed);
    assert_eq!(report.operation_state, operation::RunState::Failed);
    assert!(report.operation_data_version.is_none());

    let missing_required_script = r#"#!/bin/sh
set -eu
while IFS= read -r line || [ -n "$line" ]; do :; done
printf '%s\n' '{"args_seen":"acme-inspect-v1 inspect_state","env_clean":true,"received_envelope":{}}'
"#;
    let fixture_missing = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: missing_required_script,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: false,
    });
    let app_config = fixture_missing.app_config();
    let report = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture_missing.pack_root,
        admitted: &fixture_missing.admitted,
        instances_path: &fixture_missing.instances_path,
        instance_id: "acme-ro-instance",
        method: "inspect_state",
        arguments_json: r#"{"query":"missing-required"}"#,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: None,
    })
    .expect("deterministic rejection returns durable report");
    assert_eq!(report.status, pack::shell::execution::Status::Failed);
    assert_eq!(report.operation_state, operation::RunState::Failed);
    assert!(report.operation_data_version.is_none());
}

#[test]
fn prohibited_claim_fields_are_rejected_even_when_unknown_fields_are_permitted() {
    for claim_field in ["production_ready", "release_eligible"] {
        let script = format!(
            "#!/bin/sh\nset -eu\nwhile IFS= read -r line || [ -n \"$line\" ]; do :; done\nprintf '%s\\n' '{{\"args_seen\":\"acme-inspect-v1 inspect_state\",\"count\":1,\"env_clean\":true,\"received_envelope\":{{}},\"{claim_field}\":true}}'\n"
        );
        let fixture = PackFixture::build(PackFixtureConfig {
            catalog_runtime_kind: "bounded_process",
            read_only_script: &script,
            mutating_script: VALID_MUTATING_SCRIPT,
            read_only_deny_unknown_output: false,
            read_only_input_bytes: 65_536,
            mutating_binds_approval_field: true,
            include_repository_root_target: false,
        });
        let app_config = fixture.app_config();
        let report = pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"overclaim"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
        })
        .expect("prohibited claim rejection returns durable report");
        assert_eq!(report.status, pack::shell::execution::Status::Failed, "claim={claim_field}");
        assert_eq!(report.operation_state, operation::RunState::Failed, "claim={claim_field}");
        assert!(report.operation_data_version.is_none(), "claim={claim_field}");

        let store = lattice::store::Store::new(lattice::config::store_path(&fixture.data_dir)).expect("store");
        let record = store
            .load_operation_run(&report.invocation_identity)
            .expect("load run")
            .expect("durable operation record");
        assert!(record.diagnostic.contains("prohibited"), "diagnostic={}", record.diagnostic);
    }
}

#[test]
fn mutating_operation_fails_closed_without_approval_and_succeeds_when_explicitly_authorized() {
    let approval_digest = operation::identity::hash_bytes("test.approval.v1", b"change-ticket-42");
    let mismatched_digest = operation::identity::hash_bytes("test.approval.v1", b"wrong-ticket-99");

    let marker_root = tempfile::tempdir().expect("marker dir");
    let side_effect_marker = marker_root.path().join("mutation-envelope.json");
    let mutating_script = format!(
        "#!/bin/sh\nset -eu\nstdin_payload=\"\"\nwhile IFS= read -r line || [ -n \"$line\" ]; do\n  stdin_payload=\"${{stdin_payload}}${{line}}\"\ndone\nprintf '%s' \"$stdin_payload\" > '{}'\nprintf '{{\"applied\":true,\"change_ref\":\"%s:%s\"}}\\n' \"${{1:-}}\" \"${{2:-}}\"\n",
        side_effect_marker.display()
    );

    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: &mutating_script,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: false,
    });
    let app_config = fixture.app_config();
    let args_json = format!(r#"{{"approval_token_digest":"{approval_digest}","target_key":"chunk-01"}}"#);

    // 1. Missing mutation approval fails closed before store creation and without spawning.
    let denied_missing = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-mut-instance",
        method: "apply_change",
        arguments_json: &args_json,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: None,
    });
    assert!(denied_missing.is_err(), "mutating op must fail closed without approval digest");
    assert!(!side_effect_marker.exists(), "process must not spawn when approval is missing");
    assert!(!fixture.data_dir.exists(), "store must not be created when approval is missing");

    // 2. Mismatched approval digest fails closed before store creation and without spawning.
    let denied_mismatch = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-mut-instance",
        method: "apply_change",
        arguments_json: &args_json,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&mismatched_digest),
    });
    assert!(denied_mismatch.is_err(), "mutating op must fail closed on mismatched approval digest");
    assert!(!side_effect_marker.exists(), "process must not spawn when approval digest mismatches");
    assert!(!fixture.data_dir.exists());

    // 3. Malformed / empty approval digest fails closed.
    for bad in ["", "not-a-b3-digest", "b3:short"] {
        let denied_bad = pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-mut-instance",
            method: "apply_change",
            arguments_json: &args_json,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(bad),
        });
        assert!(denied_bad.is_err(), "bad digest {bad:?} must fail closed");
    }
    assert!(!side_effect_marker.exists());

    // 4. Read-only operation refuses a mutation approval digest.
    let denied_ro_with_mutation = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-ro-instance",
        method: "inspect_state",
        arguments_json: r#"{"query":"ro-with-mut"}"#,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&approval_digest),
    });
    assert!(denied_ro_with_mutation.is_err(), "read-only op must refuse mutation approval digest");

    // 5. Mutating operation whose arguments do NOT bind an approval digest fails closed even with a valid digest.
    let unbound_fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: false,
        include_repository_root_target: false,
    });
    let unbound_config = unbound_fixture.app_config();
    let denied_unbound = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &unbound_config,
        pack_root: &unbound_fixture.pack_root,
        admitted: &unbound_fixture.admitted,
        instances_path: &unbound_fixture.instances_path,
        instance_id: "acme-mut-instance",
        method: "apply_change",
        arguments_json: r#"{"target_key":"chunk-01"}"#,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&approval_digest),
    });
    assert!(denied_unbound.is_err(), "mutating op without approval binding in arguments must fail closed");

    // 6. Direct LocalReadOnlyAuthorityProvider refuses mutating plan even if planned with allow_mutation = true.
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let mut_type = &catalog.types["acme.mutate"].definition;
    let mut_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(approval_digest)),
            ("target_key".to_string(), serde_json::json!("chunk-01")),
        ]),
        expected_catalog_identity: &catalog.identity,
        expected_instance_identity: &mut_instance.identity,
        runtime: operation::RuntimeFact {
            kind: mut_type.runtime.kind.clone(),
            key: mut_type.runtime.key.clone(),
            executor_identity: mut_type.runtime.executor_identity.clone(),
            executable_path: fixture.pack_root.join("acme-mutating-runtime").to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: mut_type.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: mut_type.capabilities.clone(),
            allow_mutation: true,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: false,
            credential_references_valid: true,
        },
    })
    .expect("mutating plan");
    assert!(
        operation::shell::LocalReadOnlyAuthorityProvider::new_for_pack(
            &catalog,
            &mut_instance,
            &mut_plan,
            &fixture.pack_bindings,
        )
        .is_err(),
        "LocalReadOnlyAuthorityProvider must refuse side_effect = mutation"
    );

    // 7. Authorized execution with matching approval digest succeeds end-to-end.
    let report = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-mut-instance",
        method: "apply_change",
        arguments_json: &args_json,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&approval_digest),
    })
    .expect("authorized mutating execution");
    assert_eq!(report.status, pack::shell::execution::Status::Completed);
    assert_eq!(report.operation_state, operation::RunState::Completed);
    assert!(report.operation_data_version.is_some());
    assert_eq!(report.analyzer_outcomes.len(), 1);
    assert_eq!(report.analyzer_outcomes[0].status, pack::analyzer::Status::Completed);
    assert!(side_effect_marker.exists(), "authorized mutation must execute");

    let store_path = lattice::config::store_path(&fixture.data_dir);
    let plane = lattice::operation_data::Plane::open(&store_path, &fixture.data_dir).expect("plane");
    let version_id = report.operation_data_version.as_deref().expect("published version");
    let metadata = plane.load_metadata(version_id).expect("load metadata").expect("published metadata");
    let payload_bytes = plane.read_payload(&metadata).expect("read mutating payload");
    let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).expect("parse mutating payload");
    assert_eq!(payload["applied"], serde_json::json!(true));
    assert_eq!(payload["change_ref"], serde_json::json!("acme-mutate-v1:apply_change"));

    let captured_envelope_bytes = std::fs::read(&side_effect_marker).expect("captured mutating stdin envelope");
    let envelope: PackInvocationEnvelope =
        serde_json::from_slice(&captured_envelope_bytes).expect("mutating envelope");
    assert_eq!(envelope.schema, PACK_INVOCATION_SCHEMA);
    assert_eq!(envelope.type_id, "acme.mutate");
    assert_eq!(envelope.type_revision, fixture.mutating_type_revision);
    assert_eq!(envelope.launch_label, "acme-mutate-v1");
    assert_eq!(envelope.arguments.get("approval_token_digest"), Some(&serde_json::json!(approval_digest)));
}

#[test]
fn stdin_exceeding_input_bytes_fails_closed_deterministically() {
    let marker_root = tempfile::tempdir().expect("marker dir");
    let marker = marker_root.path().join("must-not-run");
    let script = format!(
        "#!/bin/sh\nset -eu\nprintf 'ran' > '{}'\nprintf '%s\\n' '{{\"args_seen\":\"a b\",\"count\":1,\"env_clean\":true,\"received_envelope\":{{}}}}'\n",
        marker.display()
    );
    // Arguments fit within 256 bytes, but the full `lattice.operation-pack-invocation.v1`
    // stdin envelope (including schema, type_revision, invocation_identity, target) exceeds 256 bytes.
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: &script,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 256,
        mutating_binds_approval_field: false,
        include_repository_root_target: false,
    });

    // Direct runtime plan check returns DeterministicFailure.
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let instance = instances.remove("acme-ro-instance").expect("instance");
    let op_type = &catalog.types["acme.inspect"].definition;
    let plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &instance,
        method: "inspect_state",
        arguments: BTreeMap::from([("query".to_string(), serde_json::json!("small-query-argument"))]),
        expected_catalog_identity: &catalog.identity,
        expected_instance_identity: &instance.identity,
        runtime: operation::RuntimeFact {
            kind: op_type.runtime.kind.clone(),
            key: op_type.runtime.key.clone(),
            executor_identity: op_type.runtime.executor_identity.clone(),
            executable_path: fixture.pack_root.join("acme-read-only-runtime").to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: op_type.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: op_type.capabilities.clone(),
            allow_mutation: false,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: false,
            credential_references_valid: true,
        },
    })
    .expect("plan with small argument");
    let err = operation::runtime::process_request_plan(&plan).expect_err("oversized stdin envelope must fail");
    assert_eq!(err.class, operation::runtime::ObservationClass::DeterministicFailure);
    assert!(err.diagnostic.contains("input_bytes"), "diagnostic={}", err.diagnostic);

    // End-to-end execution fails closed before store creation or process spawn.
    let app_config = fixture.app_config();
    let exec_err = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-ro-instance",
        method: "inspect_state",
        arguments_json: r#"{"query":"small-query-argument"}"#,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: None,
    });
    assert!(exec_err.is_err());
    assert!(!marker.exists(), "executable must not spawn when stdin exceeds input_bytes");
    assert!(!fixture.data_dir.exists(), "store must not be created when stdin exceeds input_bytes");
}

#[test]
fn cli_pack_execute_supports_generic_read_only_and_approval_bound_mutation() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let config_path = fixture.root.path().join("config.ncl");
    std::fs::write(
        &config_path,
        format!(
            "{{ data_dir = {:?}, default_timeout_secs = 30, shell = \"sh\", max_parallelism = 1 }}",
            fixture.data_dir.to_string_lossy()
        ),
    )
    .expect("write config");
    let lock_path = fixture.root.path().join("pack.lock.json");

    let lock_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("lock")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--destination")
        .arg(&lock_path)
        .arg("--confirm-create")
        .output()
        .expect("pack lock");
    assert!(lock_out.status.success(), "{}", String::from_utf8_lossy(&lock_out.stderr));

    // Read-only execution via `lattice pack execute` alias.
    let ro_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .env("LATTICE_TEST_AMBIENT_SECRET", "must-not-leak")
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("execute")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--lock")
        .arg(&lock_path)
        .arg("--instances")
        .arg(&fixture.instances_path)
        .arg("--instance")
        .arg("acme-ro-instance")
        .arg("--method")
        .arg("inspect_state")
        .arg("--arguments-json")
        .arg(r#"{"query":"cli-check"}"#)
        .arg("--confirm-read-only")
        .output()
        .expect("pack execute read-only");
    assert!(
        ro_out.status.success(),
        "stderr={} stdout={}",
        String::from_utf8_lossy(&ro_out.stderr),
        String::from_utf8_lossy(&ro_out.stdout)
    );
    assert!(String::from_utf8_lossy(&ro_out.stdout).contains("\"status\": \"completed\""));

    let approval_digest = operation::identity::hash_bytes("test.cli-approval.v1", b"approved-001");
    let wrong_digest = operation::identity::hash_bytes("test.cli-approval.v1", b"wrong-002");
    let mut_args = format!(r#"{{"approval_token_digest":"{approval_digest}","target_key":"chunk-cli"}}"#);

    // Mutating via --confirm-read-only fails closed.
    let denied_ro_flag = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("execute")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--lock")
        .arg(&lock_path)
        .arg("--instances")
        .arg(&fixture.instances_path)
        .arg("--instance")
        .arg("acme-mut-instance")
        .arg("--method")
        .arg("apply_change")
        .arg("--arguments-json")
        .arg(&mut_args)
        .arg("--confirm-read-only")
        .output()
        .expect("mutating with read-only flag");
    assert!(!denied_ro_flag.status.success(), "mutating with --confirm-read-only must fail");

    // Mutating with mismatched --mutation-approval-digest fails closed.
    let denied_wrong = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("execute")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--lock")
        .arg(&lock_path)
        .arg("--instances")
        .arg(&fixture.instances_path)
        .arg("--instance")
        .arg("acme-mut-instance")
        .arg("--method")
        .arg("apply_change")
        .arg("--arguments-json")
        .arg(&mut_args)
        .arg("--mutation-approval-digest")
        .arg(&wrong_digest)
        .output()
        .expect("mutating with wrong digest");
    assert!(!denied_wrong.status.success(), "mutating with mismatched digest must fail");

    // Passing both --confirm-read-only and --mutation-approval-digest fails closed.
    let denied_both = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("execute")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--lock")
        .arg(&lock_path)
        .arg("--instances")
        .arg(&fixture.instances_path)
        .arg("--instance")
        .arg("acme-mut-instance")
        .arg("--method")
        .arg("apply_change")
        .arg("--arguments-json")
        .arg(&mut_args)
        .arg("--confirm-read-only")
        .arg("--mutation-approval-digest")
        .arg(&approval_digest)
        .output()
        .expect("mutating with conflicting flags");
    assert!(!denied_both.status.success(), "conflicting read-only and mutation flags must fail");

    // Mutating with matching --mutation-approval-digest succeeds!
    let mut_ok = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("execute")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--lock")
        .arg(&lock_path)
        .arg("--instances")
        .arg(&fixture.instances_path)
        .arg("--instance")
        .arg("acme-mut-instance")
        .arg("--method")
        .arg("apply_change")
        .arg("--arguments-json")
        .arg(&mut_args)
        .arg("--sequence")
        .arg("2")
        .arg("--mutation-approval-digest")
        .arg(&approval_digest)
        .output()
        .expect("pack execute mutating");
    assert!(
        mut_ok.status.success(),
        "stderr={} stdout={}",
        String::from_utf8_lossy(&mut_ok.stderr),
        String::from_utf8_lossy(&mut_ok.stdout)
    );
    assert!(String::from_utf8_lossy(&mut_ok.stdout).contains("\"status\": \"completed\""));

    // Symlink repository_root fails closed cleanly.
    std::fs::remove_dir(&fixture.repository_root).expect("remove repo dir");
    std::os::unix::fs::symlink(fixture.root.path(), &fixture.repository_root).expect("symlink repo");
    let symlink_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("execute")
        .arg("--pack")
        .arg(&fixture.pack_root)
        .arg("--confirm-trust-local")
        .arg("--allow-license")
        .arg(PACK_LICENSE)
        .arg("--lock")
        .arg(&lock_path)
        .arg("--instances")
        .arg(&fixture.instances_path)
        .arg("--instance")
        .arg("acme-ro-instance")
        .arg("--method")
        .arg("inspect_state")
        .arg("--arguments-json")
        .arg(r#"{"query":"symlink-check"}"#)
        .arg("--sequence")
        .arg("3")
        .arg("--confirm-read-only")
        .output()
        .expect("pack execute symlink repo");
    assert!(!symlink_out.status.success(), "symlink repository_root must fail closed");
}
