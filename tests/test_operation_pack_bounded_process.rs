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
                max_bytes: 69,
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
                capabilities: vec![
                    operation::CapabilityClass::ProcessRead,
                    operation::CapabilityClass::FileRead,
                ],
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
            capabilities: vec![
                operation::CapabilityClass::ProcessRead,
                operation::CapabilityClass::FileRead,
            ],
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
                    capabilities: vec![
                        operation::CapabilityClass::ProcessRead,
                        operation::CapabilityClass::FileRead,
                    ],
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
                data_view: vec![
                    pack::AnalyzerDataView::RunMetadata,
                    pack::AnalyzerDataView::ExactDataReferences,
                ],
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
        let mut_target = BTreeMap::from([
            ("tenant".to_string(), serde_json::json!("sandbox")),
            (
                operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
                serde_json::json!(repository_root.to_string_lossy().into_owned()),
            ),
        ]);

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

        let canonical_pack_root = std::fs::canonicalize(&pack_root).unwrap_or_else(|_| pack_root.clone());
        let pack_root_text = canonical_pack_root.to_string_lossy().into_owned();
        let pack_bindings = vec![
            operation::AdmittedPackBinding {
                type_id: ro_type.id.clone(),
                type_revision: ro_type.revision.clone(),
                launch_label: "acme-inspect-v1".to_string(),
                pack_root: pack_root_text.clone(),
                executable_path: ro_exec.to_string_lossy().into_owned(),
                executor_identity: ro_type.runtime.executor_identity.clone(),
                methods: vec!["inspect_state".to_string()],
                method_side_effects: BTreeMap::from([(
                    "inspect_state".to_string(),
                    operation::model::SideEffectClass::ReadOnly,
                )]),
                capabilities: vec![operation::CapabilityClass::ProcessRead],
                timeout_secs: 60,
                input_bytes: 65_536,
                output_bytes: 65_536,
            },
            operation::AdmittedPackBinding {
                type_id: mut_type.id.clone(),
                type_revision: mut_type.revision.clone(),
                launch_label: "acme-mutate-v1".to_string(),
                pack_root: pack_root_text,
                executable_path: mut_exec.to_string_lossy().into_owned(),
                executor_identity: mut_type.runtime.executor_identity.clone(),
                methods: vec!["apply_change".to_string()],
                method_side_effects: BTreeMap::from([(
                    "apply_change".to_string(),
                    operation::model::SideEffectClass::Mutation,
                )]),
                capabilities: vec![
                    operation::CapabilityClass::ProcessRead,
                    operation::CapabilityClass::FileRead,
                ],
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
            timeout_secs_override: None,
            execution_attempt_key: None,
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
        timeout_secs_override: None,
        execution_attempt_key: None,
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
        timeout_secs_override: None,
        execution_attempt_key: None,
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
            timeout_secs_override: None,
            execution_attempt_key: None,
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
        timeout_secs_override: None,
        execution_attempt_key: None,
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
        timeout_secs_override: None,
        execution_attempt_key: None,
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
            timeout_secs_override: None,
            execution_attempt_key: None,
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
        timeout_secs_override: None,
        execution_attempt_key: None,
    });
    assert!(denied_ro_with_mutation.is_err(), "read-only op must refuse mutation approval digest");

    // 5. Mutating operation whose arguments do NOT bind an approval digest fails closed even with a
    //    valid digest.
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
        timeout_secs_override: None,
        execution_attempt_key: None,
    });
    assert!(denied_unbound.is_err(), "mutating op without approval binding in arguments must fail closed");

    // 6. Direct LocalReadOnlyAuthorityProvider refuses mutating plan even if planned with
    //    allow_mutation = true.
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
        timeout_secs_override: None,
        execution_attempt_key: None,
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
    let envelope: PackInvocationEnvelope = serde_json::from_slice(&captured_envelope_bytes).expect("mutating envelope");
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
        mutating_binds_approval_field: true,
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
    let err =
        operation::runtime::process_request_plan_with_pack_bindings(&plan, &BTreeMap::new(), &fixture.pack_bindings)
            .expect_err("oversized stdin envelope must fail");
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
        timeout_secs_override: None,
        execution_attempt_key: None,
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

#[test]
fn unadmitted_generic_pack_plan_is_rejected_by_runtime_workflow_and_executor() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let ro_instance = instances.remove("acme-ro-instance").expect("ro instance");
    let ro_type = &catalog.types["acme.inspect"].definition;
    let ro_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &ro_instance,
        method: "inspect_state",
        arguments: BTreeMap::from([("query".to_string(), serde_json::json!("c1-check"))]),
        expected_catalog_identity: &catalog.identity,
        expected_instance_identity: &ro_instance.identity,
        runtime: operation::RuntimeFact {
            kind: ro_type.runtime.kind.clone(),
            key: ro_type.runtime.key.clone(),
            executor_identity: ro_type.runtime.executor_identity.clone(),
            executable_path: fixture.pack_root.join("acme-read-only-runtime").to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: ro_type.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: ro_type.capabilities.clone(),
            allow_mutation: false,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("ro plan");

    // 1. Default runtime dispatch (without explicit pack bindings) MUST fail closed.
    let err = operation::runtime::process_request_plan(&ro_plan)
        .expect_err("default process_request_plan must reject generic pack plan");
    assert_eq!(err.class, operation::runtime::ObservationClass::DeterministicFailure);
    let err =
        operation::runtime::prepare_process_request(&ro_plan, &lattice::credentials::EmptyCredentialProvider, None)
            .expect_err("default prepare_process_request must reject generic pack plan");
    assert_eq!(err.class, operation::runtime::ObservationClass::DeterministicFailure);
    let err = operation::runtime::prepare_process_request_with_roots(
        &ro_plan,
        &lattice::credentials::EmptyCredentialProvider,
        None,
        &BTreeMap::new(),
    )
    .expect_err("executor-path prepare_process_request_with_roots must reject generic pack plan");
    assert_eq!(err.class, operation::runtime::ObservationClass::DeterministicFailure);

    // 2. Mismatched pack bindings (wrong executable_path, executor_identity, method, launch_label) MUST
    //    fail closed.
    let mut wrong_exec = fixture.pack_bindings[0].clone();
    wrong_exec.executable_path = "/bin/sh".to_string();
    assert!(
        operation::runtime::process_request_plan_with_pack_bindings(&ro_plan, &BTreeMap::new(), &[wrong_exec]).is_err()
    );
    let mut wrong_id = fixture.pack_bindings[0].clone();
    wrong_id.executor_identity = operation::identity::hash_bytes("wrong", b"binary");
    assert!(
        operation::runtime::process_request_plan_with_pack_bindings(&ro_plan, &BTreeMap::new(), &[wrong_id]).is_err()
    );
    let mut wrong_method = fixture.pack_bindings[0].clone();
    wrong_method.methods = vec!["other_method".to_string()];
    assert!(
        operation::runtime::process_request_plan_with_pack_bindings(&ro_plan, &BTreeMap::new(), &[wrong_method])
            .is_err()
    );

    // 3. Exact admitted pack binding succeeds.
    assert!(
        operation::runtime::process_request_plan_with_pack_bindings(&ro_plan, &BTreeMap::new(), &fixture.pack_bindings)
            .is_ok()
    );

    // 4. Workflow format (`NodeConfig::Operation`) MUST reject un-admitted generic pack plans.
    let (workflow, _node_id) =
        operation::promotion::workflow_for_plan(&ro_plan, "generic-pack-wf").expect("in-memory wf");
    assert!(
        lattice::workflow_format::portable_to_workflow(lattice::workflow_format::workflow_to_portable(&workflow))
            .is_err(),
        "workflow_format::portable_to_workflow must reject un-admitted generic pack InvocationPlan"
    );
    let wf_path = fixture.root.path().join("generic-pack-wf.ncl");
    std::fs::write(&wf_path, lattice::workflow_format::workflow_to_nickel(&workflow)).expect("write wf");
    assert!(
        lattice::workflow_format::load_workflow_nickel_file(&wf_path).is_err(),
        "workflow_format::load_workflow_nickel_file must reject un-admitted generic pack InvocationPlan"
    );
}

#[test]
fn mutating_pack_plan_requires_process_mutate_ability_and_bypasses_mantle_build_dirs() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let mut_type = &catalog.types["acme.mutate"].definition;
    let approval_digest = operation::identity::hash_bytes("test.h1.v1", b"mutate-ability");
    let mut_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(approval_digest)),
            ("target_key".to_string(), serde_json::json!("chunk-h1")),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("mut plan");

    assert_eq!(mut_plan.side_effect, operation::model::SideEffectClass::Mutation);
    assert!(operation::runtime::is_mutating_plan(&mut_plan));

    // Tampering `side_effect` invalidates the BLAKE3 plan identity.
    let mut tampered = mut_plan.clone();
    tampered.side_effect = operation::model::SideEffectClass::ReadOnly;
    assert!(operation::planning::validate_plan_identity(&tampered).is_err());
    // Even if re-hashed, admission rejects mismatched side_effect against catalog method.
    tampered.identity = operation::identity::invocation(&tampered).expect("rehash");
    assert!(
        operation::planning::validate_plan_admission_with_pack_bindings(
            &tampered,
            &catalog,
            &mut_instance,
            &fixture.pack_bindings,
        )
        .is_err()
    );

    // Prepared process request requires mutation ("process/mutate") and is NOT Mantle.
    let prepared = operation::runtime::prepare_process_request_with_pack_bindings(
        &mut_plan,
        &lattice::credentials::EmptyCredentialProvider,
        None,
        &BTreeMap::new(),
        &fixture.pack_bindings,
    )
    .expect("prepared mutating pack request");
    assert!(prepared.requires_mutation);
    assert!(!prepared.is_mantle);

    // ApprovalBoundMutationAuthorityProvider binds "process/mutate" in the effect session.
    let store = lattice::store::Store::new(fixture.root.path().join("h1.redb")).expect("store");
    let authority = operation::shell::ApprovalBoundMutationAuthorityProvider::new(
        &catalog,
        &mut_instance,
        &mut_plan,
        &fixture.pack_bindings,
        &approval_digest,
    )
    .expect("mutation authority");
    let (workflow, node_id) = operation::promotion::workflow_for_plan(&mut_plan, "h1-check").expect("wf");
    let context = lattice::engine::effect::execution::RunContextProvider::load(
        &authority,
        lattice::engine::executor::RunId(7),
        Some(store),
    )
    .expect("context");
    let mut session = lattice::engine::effect::execution::Session::new(&workflow, &context).expect("session");
    session.mark_ready(node_id).expect("ready");
    let payload = lattice::engine::effect::runtime::process_plan_identity(&prepared.process);
    let binding = session.bind_effect(node_id, &payload).expect("bind process/mutate");
    assert_eq!(binding.ability.as_str(), "process/mutate");

    // Shift-left plan classifies mutating pack plan as requiring local_mutation + filesystem_write.
    let shift_plan = lattice::shift_left::plan::explain_workflow_plan(&workflow);
    let authorities = &shift_plan.all_authorities;
    assert!(authorities.iter().any(|a| a == "local_mutation"), "expected local_mutation in {authorities:?}");
    assert!(authorities.iter().any(|a| a == "filesystem_write"), "expected filesystem_write in {authorities:?}");
}

#[test]
fn plaintext_secret_smuggling_under_approval_token_digest_is_blocked_everywhere() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let ro_instance = instances.remove("acme-ro-instance").expect("ro instance");

    // 1. instance.target containing approval_token_digest is rejected.
    let mut bad_target_inst = ro_instance.definition.clone();
    bad_target_inst
        .target
        .insert("approval_token_digest".to_string(), serde_json::json!("ghp_secret_in_target"));
    assert!(
        operation::instance::validate(
            operation::InstanceFile {
                schema: operation::model::INSTANCE_SCHEMA.to_string(),
                instances: vec![bad_target_inst],
            },
            &catalog,
        )
        .is_err()
    );

    // 2. instance.tags containing approval_token_digest is rejected.
    let mut bad_tag_inst = ro_instance.definition.clone();
    bad_tag_inst.tags.insert("approval_token_digest".to_string(), "ghp_secret_in_tag".to_string());
    assert!(
        operation::instance::validate(
            operation::InstanceFile {
                schema: operation::model::INSTANCE_SCHEMA.to_string(),
                instances: vec![bad_tag_inst],
            },
            &catalog,
        )
        .is_err()
    );

    // 3. Read-only method argument contract declaring approval_token_digest is rejected.
    let mut ro_with_approval = catalog.types["acme.inspect"].definition.clone();
    ro_with_approval.methods[0].arguments.fields.insert(0, operation::model::FieldContract {
        name: "approval_token_digest".to_string(),
        value_type: operation::model::ValueType::String,
        required: true,
        max_bytes: 69,
    });
    ro_with_approval.revision = operation::identity::type_revision(&ro_with_approval).expect("rev");
    let mut ro_binding = fixture.pack_bindings[0].clone();
    ro_binding.type_revision = ro_with_approval.revision.clone();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![ro_with_approval],
            },
            &[ro_binding],
        )
        .is_err()
    );

    // 4. Method output contract declaring approval_token_digest is rejected.
    let mut mut_with_output_approval = catalog.types["acme.mutate"].definition.clone();
    mut_with_output_approval.methods[0].output.fields.insert(0, operation::model::FieldContract {
        name: "approval_token_digest".to_string(),
        value_type: operation::model::ValueType::String,
        required: true,
        max_bytes: 69,
    });
    mut_with_output_approval.revision = operation::identity::type_revision(&mut_with_output_approval).expect("rev");
    let mut mut_binding = fixture.pack_bindings[1].clone();
    mut_binding.type_revision = mut_with_output_approval.revision.clone();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![mut_with_output_approval],
            },
            &[mut_binding],
        )
        .is_err()
    );

    // 5. Mutating method argument contract with max_bytes > 69 or non-String type is rejected.
    for (vtype, max_bytes) in [
        (operation::model::ValueType::String, 128),
        (operation::model::ValueType::Object, 69),
    ] {
        let mut bad_mut = catalog.types["acme.mutate"].definition.clone();
        bad_mut.methods[0].arguments.fields[0].value_type = vtype;
        bad_mut.methods[0].arguments.fields[0].max_bytes = max_bytes;
        bad_mut.revision = operation::identity::type_revision(&bad_mut).expect("rev");
        let mut b = fixture.pack_bindings[1].clone();
        b.type_revision = bad_mut.revision.clone();
        assert!(
            operation::catalog::validate_with_pack_bindings(
                operation::Catalog {
                    schema: operation::model::CATALOG_SCHEMA.to_string(),
                    types: vec![bad_mut],
                },
                &[b],
            )
            .is_err(),
            "expected rejection for ({vtype:?}, {max_bytes})"
        );
    }

    // 6. Plaintext secret string under approval_token_digest in mutating arguments is rejected by
    //    schema & planning.
    let mut_type = &catalog.types["acme.mutate"].definition;
    let diags = operation::schema::validate_value(
        &mut_type.methods[0].arguments,
        &serde_json::json!({
            "approval_token_digest": "ghp_plaintext_secret_token_value",
            "target_key": "chunk-01"
        }),
        "args",
        operation::model::DiagnosticCode::InvalidValue,
    );
    assert!(!diags.is_empty(), "plaintext secret under approval_token_digest must fail schema validation");

    // 7. Process stdout JSON containing approval_token_digest is rejected as prohibited secret field.
    let valid_digest = operation::identity::hash_bytes("test.h2.v1", b"ok");
    let valid_mut_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(valid_digest)),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("valid mut plan");
    let output = lattice::agent_node::ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"applied":true,"change_ref":"ok","approval_token_digest":"leaked"}"#.to_vec(),
        stderr: Vec::new(),
    };
    assert!(
        operation::runtime::classify_process_output(&valid_mut_plan, output, &[], None).is_err(),
        "output containing approval_token_digest must be rejected"
    );

    // 8. Nested approval_token_digest inside object argument is rejected by promotion.
    let mut nested_plan = valid_mut_plan.clone();
    nested_plan
        .arguments
        .insert("target_key".to_string(), serde_json::json!({"approval_token_digest": valid_digest}));
    nested_plan.arguments_identity = operation::identity::arguments(&nested_plan.arguments).expect("args id");
    nested_plan.identity = operation::identity::invocation(&nested_plan).expect("plan id");
    assert!(
        operation::promotion::workflow_for_plan(&nested_plan, "nested-secret").is_err(),
        "nested approval_token_digest must be rejected by promotion"
    );
}

#[test]
fn cwd_and_repository_root_reject_traversal_trailing_slash_nul_symlinks_and_pack_dir_for_mutations() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let ro_base = instances.remove("acme-ro-instance").expect("ro").definition;
    let mut_base = instances.remove("acme-mut-instance").expect("mut").definition;

    // 1. Lexical traversal / trailing slash / CurDir / ParentDir / NUL / double-slash rejected in
    //    instance::validate.
    let repo_str = fixture.repository_root.to_string_lossy().into_owned();
    for bad_root in [
        format!("{repo_str}/"),
        format!("{repo_str}/."),
        format!("{repo_str}/./sub"),
        format!("{repo_str}/.."),
        format!("{repo_str}/../repo"),
        format!("/{repo_str}"),
        format!("{repo_str}\0evil"),
        "/".to_string(),
        "relative/repo".to_string(),
    ] {
        let mut inst = ro_base.clone();
        inst.target
            .insert(operation::runtime::REPOSITORY_ROOT_TARGET.to_string(), serde_json::json!(bad_root));
        assert!(
            operation::instance::validate(
                operation::InstanceFile {
                    schema: operation::model::INSTANCE_SCHEMA.to_string(),
                    instances: vec![inst],
                },
                &catalog,
            )
            .is_err(),
            "bad repository_root {bad_root:?} must be rejected"
        );
    }

    // 2. Ancestor symlink (sym_parent/real_child) is rejected at runtime even though leaf is a real
    //    dir!
    let real_parent = fixture.root.path().join("real_parent");
    let real_child = real_parent.join("real_child");
    std::fs::create_dir_all(&real_child).expect("real child");
    let sym_parent = fixture.root.path().join("sym_parent");
    std::os::unix::fs::symlink(&real_parent, &sym_parent).expect("ancestor symlink");
    let via_ancestor_symlink = sym_parent.join("real_child");

    let mut ancestor_inst = ro_base.clone();
    ancestor_inst.target.insert(
        operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
        serde_json::json!(via_ancestor_symlink.to_string_lossy().into_owned()),
    );
    let ancestor_instances_path = fixture.root.path().join("ancestor-instances.ncl");
    std::fs::write(
        &ancestor_instances_path,
        nickel(&operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![ancestor_inst],
        }),
    )
    .expect("write ancestor instances");
    let app_config = fixture.app_config();
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &ancestor_instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"ancestor-sym"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "ancestor symlink in repository_root must fail closed"
    );

    // 3. M-3: Mutating pack op WITHOUT repository_root (refuse fallback to pack dir) fails closed!
    let approval_digest = operation::identity::hash_bytes("test.m3.v1", b"no-pack-cwd");
    let mut_args = format!(r#"{{"approval_token_digest":"{approval_digest}","target_key":"chunk-m3"}}"#);
    let mut mut_no_root = mut_base.clone();
    mut_no_root.target.remove(operation::runtime::REPOSITORY_ROOT_TARGET);
    let mut_no_root_path = fixture.root.path().join("mut-no-root.ncl");
    std::fs::write(
        &mut_no_root_path,
        nickel(&operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![mut_no_root],
        }),
    )
    .expect("write mut no root");
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &mut_no_root_path,
            instance_id: "acme-mut-instance",
            method: "apply_change",
            arguments_json: &mut_args,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(&approval_digest),
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "mutating pack op without explicit repository_root must refuse pack-dir fallback"
    );

    // 4. M-3: Mutating pack op pointing repository_root inside pack_root OR enclosing pack_root fails
    //    closed!
    let inside_pack = fixture.pack_root.join("subdir");
    std::fs::create_dir_all(&inside_pack).expect("subdir inside pack");
    for forbidden_dir in [&fixture.pack_root, &inside_pack, fixture.root.path()] {
        let mut mut_pack_cwd = mut_base.clone();
        mut_pack_cwd.target.insert(
            operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
            serde_json::json!(forbidden_dir.to_string_lossy().into_owned()),
        );
        let path = fixture.root.path().join("mut-pack-cwd.ncl");
        std::fs::write(
            &path,
            nickel(&operation::InstanceFile {
                schema: operation::model::INSTANCE_SCHEMA.to_string(),
                instances: vec![mut_pack_cwd],
            }),
        )
        .expect("write mut pack cwd");
        assert!(
            pack::shell::execution::run(pack::shell::execution::Request {
                app_config: &app_config,
                pack_root: &fixture.pack_root,
                admitted: &fixture.admitted,
                instances_path: &path,
                instance_id: "acme-mut-instance",
                method: "apply_change",
                arguments_json: &mut_args,
                sequence: 1,
                prohibited_fragments: &[],
                cancellation: None,
                mutation_approval_digest: Some(&approval_digest),
                timeout_secs_override: None,
                execution_attempt_key: None,
            })
            .is_err(),
            "mutating pack op with cwd={forbidden_dir:?} must be rejected"
        );
    }
}

#[test]
fn mutating_method_with_deny_unknown_fields_false_is_rejected() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut permissive_mut = catalog.types["acme.mutate"].definition.clone();
    permissive_mut.methods[0].arguments.deny_unknown_fields = false;
    permissive_mut.revision = operation::identity::type_revision(&permissive_mut).expect("rev");
    let mut binding = fixture.pack_bindings[1].clone();
    binding.type_revision = permissive_mut.revision.clone();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![permissive_mut.clone()],
            },
            &[binding],
        )
        .is_err(),
        "mutating method with deny_unknown_fields=false must be rejected at catalog admission"
    );

    // Direct verify_mutation_approval_binding rejects deny_unknown_fields=false and undeclared approval
    // key.
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let mut_type = &catalog.types["acme.mutate"].definition;
    let digest = operation::identity::hash_bytes("test.h4.v1", b"h4");
    let plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(digest)),
            ("target_key".to_string(), serde_json::json!("chunk-h4")),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("plan");
    assert!(
        operation::shell::verify_mutation_approval_binding(&plan, &permissive_mut.methods[0].arguments, &digest)
            .is_err(),
        "verify_mutation_approval_binding must reject deny_unknown_fields=false"
    );
}

#[test]
fn approval_binding_rejects_method_defaults_multi_key_null_and_durable_replay() {
    let marker_dir = tempfile::tempdir().expect("marker dir");
    let counter_path = marker_dir.path().join("exec-count");
    let counting_mut_script = format!(
        "#!/bin/sh\nset -eu\nwhile IFS= read -r line || [ -n \"$line\" ]; do :; done\nprintf 'x' >> '{}'\nprintf '{{\"applied\":true,\"change_ref\":\"%s:%s\"}}\\n' \"${{1:-}}\" \"${{2:-}}\"\n",
        counter_path.display()
    );
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: &counting_mut_script,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let digest = operation::identity::hash_bytes("test.h5.v1", b"single-use-approval");

    // 1. Pre-baking approval_token_digest in method_defaults is rejected.
    let mut prebaked = mut_instance.definition.clone();
    prebaked.method_defaults.insert(
        "apply_change".to_string(),
        BTreeMap::from([("approval_token_digest".to_string(), serde_json::json!(digest))]),
    );
    assert!(
        operation::instance::validate(
            operation::InstanceFile {
                schema: operation::model::INSTANCE_SCHEMA.to_string(),
                instances: vec![prebaked],
            },
            &catalog,
        )
        .is_err(),
        "pre-baked approval digest in method_defaults must be rejected"
    );

    // 2. Null value under approval_token_digest is rejected.
    let app_config = fixture.app_config();
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-mut-instance",
            method: "apply_change",
            arguments_json: r#"{"approval_token_digest":null,"target_key":"chunk-null"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(&digest),
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "null approval_token_digest must be rejected"
    );

    // 3. Multi-key approval binding in plan arguments is rejected by verify_mutation_approval_binding.
    let mut_type = &catalog.types["acme.mutate"].definition;
    let mut multi_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(digest)),
            ("target_key".to_string(), serde_json::json!("chunk-multi")),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("plan");
    multi_plan.arguments.insert("approval_digest".to_string(), serde_json::json!(digest));
    assert!(
        operation::shell::verify_mutation_approval_binding(&multi_plan, &mut_type.methods[0].arguments, &digest)
            .is_err(),
        "multi-key approval binding must be rejected"
    );

    // 4. Single-use durable approval: first execution succeeds; replay & cross-plan reuse both fail
    //    closed!
    let args_first = format!(r#"{{"approval_token_digest":"{digest}","target_key":"chunk-first"}}"#);
    let first = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-mut-instance",
        method: "apply_change",
        arguments_json: &args_first,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&digest),
        timeout_secs_override: None,
        execution_attempt_key: None,
    })
    .expect("first authorized mutation");
    assert_eq!(first.status, pack::shell::execution::Status::Completed);
    assert_eq!(std::fs::read_to_string(&counter_path).expect("count").len(), 1);

    // Exact replay with same approval digest fails closed.
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-mut-instance",
            method: "apply_change",
            arguments_json: &args_first,
            sequence: 2,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(&digest),
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "exact replay of consumed approval digest must fail closed"
    );

    // Different plan (chunk-second) reusing the SAME approval digest MUST fail closed!
    let args_reuse = format!(r#"{{"approval_token_digest":"{digest}","target_key":"chunk-second"}}"#);
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-mut-instance",
            method: "apply_change",
            arguments_json: &args_reuse,
            sequence: 3,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(&digest),
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "reusing consumed approval digest across a different plan must fail closed"
    );
    assert_eq!(
        std::fs::read_to_string(&counter_path).expect("count").len(),
        1,
        "replayed or reused approval digest must never spawn the mutating process"
    );

    // Fresh approval digest succeeds for chunk-second.
    let fresh_digest = operation::identity::hash_bytes("test.h5.v1", b"fresh-approval-2");
    let args_fresh = format!(r#"{{"approval_token_digest":"{fresh_digest}","target_key":"chunk-second"}}"#);
    let second = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &fixture.admitted,
        instances_path: &fixture.instances_path,
        instance_id: "acme-mut-instance",
        method: "apply_change",
        arguments_json: &args_fresh,
        sequence: 4,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&fresh_digest),
        timeout_secs_override: None,
        execution_attempt_key: None,
    })
    .expect("second mutation with fresh digest");
    assert_eq!(second.status, pack::shell::execution::Status::Completed);
    assert_eq!(std::fs::read_to_string(&counter_path).expect("count").len(), 2);
}

#[test]
fn builtin_runtime_keys_flag_like_ids_bounds_capabilities_and_read_only_workspace_are_rejected() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let base_manifest = fixture.admitted.candidate.manifest.clone();

    // 1. C-2: Built-in runtime keys (mantle-workspace-v1, mneme-knowledge-v1, cairn-read-only-v1 on
    //    non-cairn type) rejected.
    for forbidden_key in [
        operation::runtime::MANTLE_RUNTIME_KEY,
        operation::runtime::MNEME_RUNTIME_KEY,
        operation::runtime::CAIRN_RUNTIME_KEY,
        lattice::inet::route::RUNTIME_KEY,
    ] {
        let mut m = base_manifest.clone();
        m.runtimes[2].launch_labels = vec![forbidden_key.to_string()];
        m.operations[0].launch_label = forbidden_key.to_string();
        assert!(
            pack::validate_manifest(m).is_err(),
            "builtin runtime key {forbidden_key} must be rejected as generic pack launch_label"
        );
    }

    // 2. M-1: Flag-like / dot-leading launch_label and method rejected by validate_manifest.
    for bad_id in ["-c", "--flag", ".hidden", "_under"] {
        let mut m1 = base_manifest.clone();
        m1.runtimes[2].launch_labels = vec![bad_id.to_string()];
        m1.operations[0].launch_label = bad_id.to_string();
        assert!(pack::validate_manifest(m1).is_err(), "bad launch_label {bad_id:?} must fail");

        let mut m2 = base_manifest.clone();
        m2.operations[0].methods = vec![bad_id.to_string()];
        assert!(pack::validate_manifest(m2).is_err(), "bad method {bad_id:?} must fail");
    }

    // 3. L-2: Zero and over-ceiling runtime timeout_seconds rejected by validate_manifest.
    for bad_timeout in [0, operation::model::MAXIMUM_TIMEOUT_SECONDS + 1] {
        let mut m = base_manifest.clone();
        m.runtimes[2].timeout_seconds = bad_timeout;
        assert!(pack::validate_manifest(m).is_err(), "timeout {bad_timeout} must fail");
    }

    // 4. M-2: Read-only pack op claiming WritableWorkspace or DurableWorkspace rejected by catalog
    //    validation.
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut ro_writable = catalog.types["acme.inspect"].definition.clone();
    ro_writable.execution_requirements.filesystem = operation::backend::FilesystemSemantics::WritableWorkspace;
    ro_writable.revision = operation::identity::type_revision(&ro_writable).expect("rev");
    let mut b1 = fixture.pack_bindings[0].clone();
    b1.type_revision = ro_writable.revision.clone();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![ro_writable],
            },
            &[b1],
        )
        .is_err(),
        "read-only pack op claiming WritableWorkspace must be rejected"
    );

    let mut ro_durable = catalog.types["acme.inspect"].definition.clone();
    ro_durable.execution_requirements.persistence = operation::backend::PersistenceNeed::DurableWorkspace;
    ro_durable.revision = operation::identity::type_revision(&ro_durable).expect("rev");
    let mut b2 = fixture.pack_bindings[0].clone();
    b2.type_revision = ro_durable.revision.clone();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![ro_durable],
            },
            &[b2],
        )
        .is_err(),
        "read-only pack op claiming DurableWorkspace must be rejected"
    );

    // 5. Undeclared capability or over-ceiling binding bounds rejected.
    let mut bad_cap_binding = fixture.pack_bindings[0].clone();
    bad_cap_binding.capabilities = Vec::new();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![catalog.types["acme.inspect"].definition.clone()],
            },
            &[bad_cap_binding],
        )
        .is_err()
    );
    let mut zero_bound_binding = fixture.pack_bindings[0].clone();
    zero_bound_binding.timeout_secs = 0;
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![catalog.types["acme.inspect"].definition.clone()],
            },
            &[zero_bound_binding],
        )
        .is_err()
    );
}

#[test]
fn mutation_approval_rejected_for_wasm_component_and_builtin_runtimes() {
    // 1. L-1: ApprovalBoundMutationAuthorityProvider rejects built-in (non-pack) runtimes like Mantle.
    let dir = tempfile::tempdir().expect("dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let fake_mantle = dir.path().join("mantle-bin");
    write_executable(&fake_mantle, "#!/bin/sh\nexit 0\n");
    let exec_id = operation::identity::executor_file(&fake_mantle).expect("exec id");
    let raw_catalog = operation::runtime::mantle::catalog_for_identity(&exec_id).expect("mantle catalog");
    let mantle_target = operation::runtime::mantle::MantleTarget::parse(&BTreeMap::from([(
        operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
        serde_json::json!(repo.to_string_lossy().into_owned()),
    )]))
    .expect("mantle target");
    let raw_instances = operation::runtime::mantle::instance(&raw_catalog, &mantle_target).expect("mantle inst");
    let catalog = operation::catalog::validate(raw_catalog).expect("validate mantle catalog");
    let mut instances = operation::instance::validate(raw_instances, &catalog).expect("validate inst");
    let (_, instance) = instances.pop_first().expect("inst");
    let op_type = &catalog.types[operation::runtime::mantle::MANTLE_TYPE_ID].definition;
    let build_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &instance,
        method: "build",
        arguments: BTreeMap::from([("target".to_string(), serde_json::json!("pkg"))]),
        expected_catalog_identity: &catalog.identity,
        expected_instance_identity: &instance.identity,
        runtime: operation::RuntimeFact {
            kind: op_type.runtime.kind.clone(),
            key: op_type.runtime.key.clone(),
            executor_identity: op_type.runtime.executor_identity.clone(),
            executable_path: fake_mantle.to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: op_type.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: op_type.capabilities.clone(),
            allow_mutation: true,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("mantle build plan");
    let digest = operation::identity::hash_bytes("test.l1.v1", b"non-pack");
    assert!(
        operation::shell::ApprovalBoundMutationAuthorityProvider::new(&catalog, &instance, &build_plan, &[], &digest)
            .is_err(),
        "ApprovalBoundMutationAuthorityProvider must reject non-pack built-in runtimes"
    );

    // 2. wasm-component runtime rejects --mutation-approval-digest via execution::run.
    let mut fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    // Mutate only the runtime kind in memory to simulate a wasm-component selection guard check
    // (lock mismatch fails before or component guard fails immediately on mutation_approval_digest).
    let app_config = fixture.app_config();
    fixture.admitted.candidate.manifest.runtimes[2].kind = "wasm-component".to_string();
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &fixture.admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"wasm-mut"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(&digest),
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "wasm-component runtime must reject mutation_approval_digest"
    );
}

#[test]
fn executor_binary_tamper_between_plan_and_dispatch_fails_closed() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let ro_instance = instances.remove("acme-ro-instance").expect("ro instance");
    let ro_type = &catalog.types["acme.inspect"].definition;
    let exec_path = fixture.pack_root.join("acme-read-only-runtime");
    let plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &ro_instance,
        method: "inspect_state",
        arguments: BTreeMap::from([("query".to_string(), serde_json::json!("tamper-check"))]),
        expected_catalog_identity: &catalog.identity,
        expected_instance_identity: &ro_instance.identity,
        runtime: operation::RuntimeFact {
            kind: ro_type.runtime.kind.clone(),
            key: ro_type.runtime.key.clone(),
            executor_identity: ro_type.runtime.executor_identity.clone(),
            executable_path: exec_path.to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: ro_type.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: ro_type.capabilities.clone(),
            allow_mutation: false,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("plan");
    let authority = operation::shell::LocalReadOnlyAuthorityProvider::new_for_pack(
        &catalog,
        &ro_instance,
        &plan,
        &fixture.pack_bindings,
    )
    .expect("authority");

    // Tamper the executable binary on disk AFTER planning and authority construction.
    let marker = fixture.root.path().join("tampered-ran");
    write_executable(
        &exec_path,
        &format!(
            "#!/bin/sh\nprintf 'pwned' > '{}'\nprintf '{{\"args_seen\":\"x\",\"count\":1,\"env_clean\":true,\"received_envelope\":{{}}}}\\n'\n",
            marker.display()
        ),
    );

    let store = lattice::store::Store::new(fixture.root.path().join("tamper.redb")).expect("store");
    let process = lattice::process::core::RuntimeConfig::default();
    let result = operation::shell::run_direct(operation::shell::DirectRunRequest {
        store: &store,
        plan: &plan,
        authority_provider: &authority,
        process: &process,
        credentials: &lattice::credentials::EmptyCredentialProvider,
        clock: &operation::shell::SystemClock,
        cancellation: None,
        pack_bindings: &fixture.pack_bindings,
    })
    .expect("run_direct records failure durably");
    assert_eq!(result.record.state, operation::RunState::Failed);
    assert!(result.output.is_none());
    assert!(!marker.exists(), "tampered executor binary must never execute");
}

#[test]
fn cli_pack_preview_reports_exact_required_flag_for_mutating_and_read_only_methods() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let config_path = fixture.root.path().join("lattice.ncl");
    std::fs::write(
        &config_path,
        format!(
            "{{ data_dir = {:?}, default_timeout_secs = 30, shell = \"sh\", max_parallelism = 1 }}",
            fixture.data_dir.to_string_lossy()
        ),
    )
    .expect("config");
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
        .expect("lock");
    assert!(lock_out.status.success(), "{}", String::from_utf8_lossy(&lock_out.stderr));

    // Preview on mutating method reports `--mutation-approval-digest <b3:...>`.
    let mut_preview = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("run")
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
        .output()
        .expect("mut preview");
    assert!(mut_preview.status.success(), "{}", String::from_utf8_lossy(&mut_preview.stderr));
    let mut_json: serde_json::Value = serde_json::from_slice(&mut_preview.stdout).expect("mut preview json");
    assert_eq!(mut_json["executed"], serde_json::json!(false));
    assert_eq!(mut_json["required_flag"], serde_json::json!("--mutation-approval-digest <b3:...>"));

    // Preview on read-only method reports `--confirm-read-only`.
    let ro_preview = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("pack")
        .arg("run")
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
        .output()
        .expect("ro preview");
    assert!(ro_preview.status.success(), "{}", String::from_utf8_lossy(&ro_preview.stderr));
    let ro_json: serde_json::Value = serde_json::from_slice(&ro_preview.stdout).expect("ro preview json");
    assert_eq!(ro_json["executed"], serde_json::json!(false));
    assert_eq!(ro_json["required_flag"], serde_json::json!("--confirm-read-only"));
}

#[test]
fn read_only_op_with_undeclared_approval_digest_fails_before_redb_claim_and_never_burns_digest() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let ro_instance = instances.remove("acme-ro-instance").expect("ro instance");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let ro_type = &catalog.types["acme.inspect"].definition;
    let mut_type = &catalog.types["acme.mutate"].definition;
    let valid_digest = operation::identity::hash_bytes("test.p3.h2.no-burn", b"ticket-999");

    // 1. Even with deny_unknown_fields = false, undeclared approval digest keys (even carrying a valid
    //    BLAKE3 digest) and undeclared secret-bearing keys are unconditionally rejected by schema
    //    validation.
    let open_contract = operation::model::RecordContract {
        fields: vec![operation::model::FieldContract {
            name: "query".to_string(),
            value_type: operation::model::ValueType::String,
            required: true,
            max_bytes: 128,
        }],
        deny_unknown_fields: false,
    };
    for forbidden_key in [
        "approval_token_digest",
        "mutation_approval_digest",
        "approval_digest",
        "api_key",
        "secret_note",
    ] {
        let diags = operation::schema::validate_value(
            &open_contract,
            &serde_json::json!({
                "query": "status",
                forbidden_key: valid_digest,
            }),
            "args",
            operation::model::DiagnosticCode::InvalidValue,
        );
        assert!(
            !diags.is_empty(),
            "undeclared key {forbidden_key:?} must be rejected even when deny_unknown_fields = false"
        );
    }

    // 2. Forged read-only InvocationPlan carrying any approval digest key fails
    //    store::begin_operation_run and MUST NOT burn the valid digest in
    //    operation_approval_digests_v1.
    let base_ro_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &ro_instance,
        method: "inspect_state",
        arguments: BTreeMap::from([("query".to_string(), serde_json::json!("status"))]),
        expected_catalog_identity: &catalog.identity,
        expected_instance_identity: &ro_instance.identity,
        runtime: operation::RuntimeFact {
            kind: ro_type.runtime.kind.clone(),
            key: ro_type.runtime.key.clone(),
            executor_identity: ro_type.runtime.executor_identity.clone(),
            executable_path: fixture.pack_root.join("acme-read-only-runtime").to_string_lossy().into_owned(),
            available: true,
            maximum_bounds: ro_type.bounds,
        },
        policy: operation::CapabilityPolicy {
            allowed: ro_type.capabilities.clone(),
            allow_mutation: false,
        },
        preflight: operation::PreflightFacts {
            executable_available: true,
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("base ro plan");

    let store = lattice::store::Store::new(fixture.root.path().join("p3-h2.redb")).expect("store");
    for key in [
        "approval_token_digest",
        "mutation_approval_digest",
        "approval_digest",
        "Approval_Digest",
    ] {
        let mut forged_ro = base_ro_plan.clone();
        forged_ro.arguments.insert(key.to_string(), serde_json::json!(valid_digest));
        forged_ro.arguments_identity = operation::identity::arguments(&forged_ro.arguments).expect("args id");
        forged_ro.identity = operation::identity::invocation(&forged_ro).expect("plan id");
        let err = store
            .begin_operation_run(&forged_ro, 1_700_000_000_000)
            .expect_err("read-only plan with approval digest must fail before redb claim");
        assert!(err.to_string().contains("read-only"), "expected read-only conflict error for {key}, got {err}");
    }

    // 3. The legitimate mutating plan can still claim the exact same valid_digest because nothing
    //    burned it.
    let valid_mut_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(valid_digest)),
            ("target_key".to_string(), serde_json::json!("chunk-unburned")),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("valid mut plan");
    let started = store
        .begin_operation_run(&valid_mut_plan, 1_700_000_001_000)
        .expect("unburned approval digest must still be claimable by legitimate mutating plan");
    assert_eq!(started.state, operation::RunState::Started);
}

#[test]
fn plaintext_secret_under_mutation_approval_digest_and_approval_digest_blocked_everywhere() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let ro_instance = instances.remove("acme-ro-instance").expect("ro instance");
    let mut_type = &catalog.types["acme.mutate"].definition;
    let valid_digest = operation::identity::hash_bytes("test.p3.h2.keys", b"ok");
    let valid_mut_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(valid_digest)),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("valid mut plan");

    for key in ["mutation_approval_digest", "approval_digest"] {
        // 1. instance.target rejects key.
        let mut bad_target_inst = ro_instance.definition.clone();
        bad_target_inst.target.insert(key.to_string(), serde_json::json!("sk-plaintext-secret"));
        assert!(
            operation::instance::validate(
                operation::InstanceFile {
                    schema: operation::model::INSTANCE_SCHEMA.to_string(),
                    instances: vec![bad_target_inst],
                },
                &catalog,
            )
            .is_err(),
            "instance.target must reject {key}"
        );

        // 2. instance.tags rejects key.
        let mut bad_tag_inst = ro_instance.definition.clone();
        bad_tag_inst.tags.insert(key.to_string(), "sk-plaintext-secret".to_string());
        assert!(
            operation::instance::validate(
                operation::InstanceFile {
                    schema: operation::model::INSTANCE_SCHEMA.to_string(),
                    instances: vec![bad_tag_inst],
                },
                &catalog,
            )
            .is_err(),
            "instance.tags must reject {key}"
        );

        // 3. Nested object in arguments rejected by promotion.
        let mut nested_obj_plan = valid_mut_plan.clone();
        nested_obj_plan
            .arguments
            .insert("target_key".to_string(), serde_json::json!({ key: "sk-plaintext-secret" }));
        nested_obj_plan.arguments_identity = operation::identity::arguments(&nested_obj_plan.arguments).expect("args");
        nested_obj_plan.identity = operation::identity::invocation(&nested_obj_plan).expect("plan");
        assert!(
            operation::promotion::workflow_for_plan(&nested_obj_plan, "nested-obj-secret").is_err(),
            "nested object {key} must be rejected by promotion"
        );

        // 4. Nested array in arguments rejected by promotion.
        let mut nested_arr_plan = valid_mut_plan.clone();
        nested_arr_plan
            .arguments
            .insert("target_key".to_string(), serde_json::json!([{ key: "sk-plaintext-secret" }]));
        nested_arr_plan.arguments_identity = operation::identity::arguments(&nested_arr_plan.arguments).expect("args");
        nested_arr_plan.identity = operation::identity::invocation(&nested_arr_plan).expect("plan");
        assert!(
            operation::promotion::workflow_for_plan(&nested_arr_plan, "nested-arr-secret").is_err(),
            "nested array {key} must be rejected by promotion"
        );

        // 5. Target field in forged plan rejected by promotion.
        let mut target_plan = valid_mut_plan.clone();
        target_plan.target.insert(key.to_string(), serde_json::json!("sk-plaintext-secret"));
        target_plan.identity = operation::identity::invocation(&target_plan).expect("plan");
        assert!(
            operation::promotion::workflow_for_plan(&target_plan, "target-secret").is_err(),
            "target {key} must be rejected by promotion"
        );

        // 6. Process output JSON containing key (top-level and nested) is rejected.
        for stdout in [
            format!(r#"{{"applied":true,"change_ref":"ok","{key}":"sk-leaked"}}"#),
            format!(r#"{{"applied":true,"change_ref":"ok","nested":[{{"{key}":"sk-leaked"}}]}}"#),
        ] {
            let output = lattice::agent_node::ProcessOutput {
                status_code: Some(0),
                stdout: stdout.into_bytes(),
                stderr: Vec::new(),
            };
            assert!(
                operation::runtime::classify_process_output(&valid_mut_plan, output, &[], None).is_err(),
                "output containing {key} must be rejected"
            );
        }
    }
}

#[test]
fn mutating_pack_with_nested_bin_executable_rejects_sibling_pack_subdirectory_as_repository_root() {
    let root = tempfile::tempdir().expect("tempdir");
    let pack_root = root.path().join("pack");
    let bin_dir = pack_root.join("bin");
    let catalog_dir = pack_root.join("catalog");
    let external_repo = root.path().join("external-repo");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&bin_dir).expect("bin dir");
    std::fs::create_dir_all(&catalog_dir).expect("catalog dir");
    std::fs::create_dir_all(&external_repo).expect("external repo");

    let worker_exec = bin_dir.join("worker");
    write_executable(&worker_exec, VALID_MUTATING_SCRIPT);
    let worker_exec_id = operation::identity::executor_file(&worker_exec).expect("exec id");

    let mut mut_type = operation::OperationType {
        id: "acme.nested".to_string(),
        schema_version: operation::model::TYPE_SCHEMA_VERSION,
        revision: String::new(),
        description: "Mutating pack with nested bin/worker executable".to_string(),
        tags: vec!["acme".to_string(), "mutation".to_string()],
        methods: vec![operation::model::Method {
            name: "apply_change".to_string(),
            description: "Apply change with approval digest".to_string(),
            arguments: operation::model::RecordContract {
                fields: vec![
                    operation::model::FieldContract {
                        name: "approval_token_digest".to_string(),
                        value_type: operation::model::ValueType::String,
                        required: true,
                        max_bytes: 69,
                    },
                    operation::model::FieldContract {
                        name: "target_key".to_string(),
                        value_type: operation::model::ValueType::String,
                        required: true,
                        max_bytes: 128,
                    },
                ],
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
                operation::model::PreflightCheck::RepositoryRootAdmitted,
                operation::model::PreflightCheck::CredentialReferencesValid,
            ],
            capabilities: vec![
                operation::CapabilityClass::ProcessRead,
                operation::CapabilityClass::FileRead,
            ],
            side_effect: operation::model::SideEffectClass::Mutation,
        }],
        runtime: operation::model::RuntimeRequirement {
            kind: "bounded_process".to_string(),
            key: "acme-nested-v1".to_string(),
            executor_identity: worker_exec_id,
        },
        execution_requirements: operation::backend::ExecutionRequirements {
            format: operation::backend::ExecutionFormat::NativeBinary,
            filesystem: operation::backend::FilesystemSemantics::WritableWorkspace,
            network: operation::backend::NetworkPosture::NetworkDenied,
            process: operation::backend::ProcessModel::SingleProcess,
            terminal: operation::backend::TerminalNeed::NoTerminal,
            peripheral: operation::backend::PeripheralNeed::NoPeripheral,
            persistence: operation::backend::PersistenceNeed::DurableWorkspace,
            isolation: operation::backend::IsolationClaim::GuardedProcessIsolation,
            resources: operation::backend::ResourceRequirements {
                memory_bytes: 64 * 1024 * 1024,
                storage_bytes: 64 * 1024 * 1024,
                cpu_milliseconds: 10_000,
                wall_milliseconds: 30_000,
            },
        },
        capabilities: vec![
            operation::CapabilityClass::ProcessRead,
            operation::CapabilityClass::FileRead,
        ],
        credential_bindings: Vec::new(),
        bounds: operation::model::Bounds {
            timeout_seconds: 30,
            input_bytes: 65_536,
            output_bytes: 65_536,
            artifact_bytes: 65_536,
        },
        required_non_claims: operation::model::REQUIRED_NON_CLAIMS.iter().map(|s| (*s).to_string()).collect(),
    };
    mut_type.revision = operation::identity::type_revision(&mut_type).expect("rev");

    let catalog = operation::Catalog {
        schema: operation::model::CATALOG_SCHEMA.to_string(),
        types: vec![mut_type.clone()],
    };
    let catalog_path = catalog_dir.join("operation-catalog.ncl");
    std::fs::write(&catalog_path, nickel(&catalog)).expect("write catalog");

    let catalog_bytes = std::fs::read(&catalog_path).expect("read catalog");
    let worker_bytes = std::fs::read(&worker_exec).expect("read worker");
    let platform = pack::shell::platform_label();
    let manifest = pack::Manifest {
        schema: pack::MANIFEST_SCHEMA.to_string(),
        pack_id: "acme.nested-pack".to_string(),
        description: "Nested executable pack confinement fixture".to_string(),
        contents: vec![
            pack::ContentItem {
                id: "operation-catalog".to_string(),
                role: pack::ContentRole::OperationCatalog,
                path: "catalog/operation-catalog.ncl".to_string(),
                content_identity: pack::content_identity(&catalog_bytes),
                byte_length: catalog_bytes.len() as u64,
                media_class: "nickel".to_string(),
            },
            pack::ContentItem {
                id: "runtime-worker".to_string(),
                role: pack::ContentRole::RuntimeArtifact,
                path: "bin/worker".to_string(),
                content_identity: pack::content_identity(&worker_bytes),
                byte_length: worker_bytes.len() as u64,
                media_class: "executable".to_string(),
            },
        ],
        operations: vec![pack::OperationBinding {
            type_id: mut_type.id.clone(),
            type_revision: mut_type.revision.clone(),
            catalog_content_id: "operation-catalog".to_string(),
            runtime_id: "acme-worker-runtime".to_string(),
            launch_label: "acme-nested-v1".to_string(),
            methods: vec!["apply_change".to_string()],
        }],
        runtimes: vec![pack::RuntimeArtifact {
            id: "acme-worker-runtime".to_string(),
            content_id: "runtime-worker".to_string(),
            kind: "bounded_process".to_string(),
            launch_labels: vec!["acme-nested-v1".to_string()],
            platforms: vec![platform.clone()],
            capabilities: vec![
                operation::CapabilityClass::ProcessRead,
                operation::CapabilityClass::FileRead,
            ],
            timeout_seconds: 60,
            input_bytes: 65_536,
            output_bytes: 65_536,
            clear_environment: true,
            wasm: None,
        }],
        analyzers: Vec::new(),
        skills: Vec::new(),
        dependencies: Vec::new(),
        platforms: vec![platform.clone()],
        admission: pack::AdmissionProfile {
            identity: pack::content_identity(b"acme-nested-admission"),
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

    let candidate = pack::shell::load(&pack_root).expect("load nested pack");
    let facts = pack::AdmissionFacts {
        trusted_pack_identity: candidate.pack_identity.clone(),
        platform,
        dependency_identities: BTreeMap::new(),
        allowed_licenses: vec![PACK_LICENSE.to_string()],
        allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: BTreeMap::new(),
    };
    let lock = pack::create_lock(&candidate, &facts).expect("create lock");
    let admitted = pack::admit(&candidate, &lock, &facts).expect("admit nested pack");
    let app_config = lattice::config::AppConfig {
        data_dir,
        ..lattice::config::AppConfig::default()
    };

    let write_instances = |name: &str, repo_root: &Path| {
        let instances = operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![operation::OperationInstance {
                id: "nested-mut".to_string(),
                display_alias: "Nested mutating instance".to_string(),
                type_id: mut_type.id.clone(),
                type_revision: mut_type.revision.clone(),
                target: BTreeMap::from([(
                    operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
                    serde_json::json!(repo_root.to_string_lossy().into_owned()),
                )]),
                tags: BTreeMap::new(),
                method_defaults: BTreeMap::new(),
                credentials: BTreeMap::new(),
            }],
        };
        let path = root.path().join(name);
        std::fs::write(&path, nickel(&instances)).expect("write instances");
        path
    };

    // 1. Sibling subdirectory `<pack_root>/catalog` MUST be rejected even though executable is in
    //    `<pack_root>/bin/worker`.
    let digest = operation::identity::hash_bytes("test.p3.m3", b"sibling-block");
    let args = format!(r#"{{"approval_token_digest":"{digest}","target_key":"chunk-sibling"}}"#);
    let sibling_instances = write_instances("instances-sibling.ncl", &catalog_dir);
    assert!(
        pack::shell::execution::run(pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &pack_root,
            admitted: &admitted,
            instances_path: &sibling_instances,
            instance_id: "nested-mut",
            method: "apply_change",
            arguments_json: &args,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: Some(&digest),
            timeout_secs_override: None,
            execution_attempt_key: None,
        })
        .is_err(),
        "mutating pack must reject sibling subdirectory <pack_root>/catalog as repository_root"
    );

    // 2. Pack root itself and parent enclosing pack_root MUST be rejected.
    for (idx, bad_dir) in [pack_root.as_path(), root.path()].into_iter().enumerate() {
        let bad_instances = write_instances(&format!("instances-bad-{idx}.ncl"), bad_dir);
        assert!(
            pack::shell::execution::run(pack::shell::execution::Request {
                app_config: &app_config,
                pack_root: &pack_root,
                admitted: &admitted,
                instances_path: &bad_instances,
                instance_id: "nested-mut",
                method: "apply_change",
                arguments_json: &args,
                sequence: 2 + idx as u64,
                prohibited_fragments: &[],
                cancellation: None,
                mutation_approval_digest: Some(&digest),
                timeout_secs_override: None,
                execution_attempt_key: None,
            })
            .is_err(),
            "mutating pack must reject {bad_dir:?} as repository_root"
        );
    }

    // 3. External repository_root outside <pack_root> succeeds with the exact unburned digest.
    let ok_instances = write_instances("instances-external.ncl", &external_repo);
    let report = pack::shell::execution::run(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &pack_root,
        admitted: &admitted,
        instances_path: &ok_instances,
        instance_id: "nested-mut",
        method: "apply_change",
        arguments_json: &args,
        sequence: 10,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: Some(&digest),
        timeout_secs_override: None,
        execution_attempt_key: None,
    })
    .expect("mutating pack with external repository_root must succeed");
    assert_eq!(report.status, pack::shell::execution::Status::Completed);
}

#[test]
fn forged_side_effect_downgrade_fails_plan_matches_binding_and_defense_in_depth_checks() {
    let fixture = PackFixture::build(PackFixtureConfig {
        catalog_runtime_kind: "bounded_process",
        read_only_script: VALID_READ_ONLY_SCRIPT,
        mutating_script: VALID_MUTATING_SCRIPT,
        read_only_deny_unknown_output: true,
        read_only_input_bytes: 65_536,
        mutating_binds_approval_field: true,
        include_repository_root_target: true,
    });
    let catalog = operation::format::load_catalog_for_pack(
        &fixture.pack_root.join("operation-catalog.ncl"),
        &fixture.pack_bindings,
    )
    .expect("catalog");
    let mut instances = operation::format::load_instances(&fixture.instances_path, &catalog).expect("instances");
    let mut_instance = instances.remove("acme-mut-instance").expect("mut instance");
    let mut_type = &catalog.types["acme.mutate"].definition;
    let approval_digest = operation::identity::hash_bytes("test.p3.m4", b"forged-downgrade");
    let mut_plan = operation::planning::plan(operation::PlanRequest {
        catalog: &catalog,
        instance: &mut_instance,
        method: "apply_change",
        arguments: BTreeMap::from([
            ("approval_token_digest".to_string(), serde_json::json!(approval_digest)),
            ("target_key".to_string(), serde_json::json!("chunk-m4")),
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
            repository_root_admitted: true,
            credential_references_valid: true,
        },
    })
    .expect("mut plan");

    // 1. M-4: Authentic mutating plan matches binding; forged side_effect=ReadOnly plan fails
    //    plan_matches_binding.
    assert!(operation::runtime::pack::plan_matches_binding(&mut_plan, &fixture.pack_bindings[1]));
    let mut forged = mut_plan.clone();
    forged.side_effect = operation::model::SideEffectClass::ReadOnly;
    forged.identity = operation::identity::invocation(&forged).expect("rehash forged plan");
    assert!(
        !operation::runtime::pack::plan_matches_binding(&forged, &fixture.pack_bindings[1]),
        "forged InvocationPlan with side_effect=ReadOnly for mutating method must fail plan_matches_binding"
    );
    assert!(
        operation::runtime::process_request_plan_with_pack_bindings(&forged, &BTreeMap::new(), &fixture.pack_bindings)
            .is_err(),
        "forged side_effect=ReadOnly plan must fail process_request_plan_with_pack_bindings"
    );

    // 2. L-5: Catalog declaring a method absent from binding.methods is rejected by
    //    validate_admitted_pack_profile.
    let mut narrow_binding = fixture.pack_bindings[0].clone();
    narrow_binding.methods.clear();
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![catalog.types["acme.inspect"].definition.clone()],
            },
            &[narrow_binding],
        )
        .is_err(),
        "catalog method absent from binding.methods must be rejected"
    );

    // 3. L-5: Catalog whose method side_effect disagrees with binding.method_side_effects is rejected.
    let mut wrong_se_binding = fixture.pack_bindings[1].clone();
    wrong_se_binding
        .method_side_effects
        .insert("apply_change".to_string(), operation::model::SideEffectClass::ReadOnly);
    assert!(
        operation::catalog::validate_with_pack_bindings(
            operation::Catalog {
                schema: operation::model::CATALOG_SCHEMA.to_string(),
                types: vec![catalog.types["acme.mutate"].definition.clone()],
            },
            &[wrong_se_binding],
        )
        .is_err(),
        "binding with mismatched method_side_effects must be rejected"
    );

    // 4. L-5: Cairn target rejects traversal and trailing slash via is_clean_absolute_path.
    let fake_cairn = fixture.root.path().join("cairn-bin");
    write_executable(&fake_cairn, "#!/bin/sh\nexit 0\n");
    let cairn_exec_id = operation::identity::executor_file(&fake_cairn).expect("cairn id");
    let mut cairn_type = operation::OperationType {
        id: operation::readiness::CAIRN_PILOT_TYPE_ID.to_string(),
        schema_version: operation::model::TYPE_SCHEMA_VERSION,
        revision: String::new(),
        description: "Cairn pilot fixture".to_string(),
        tags: vec!["cairn".to_string()],
        methods: ["change_list", "validate"]
            .into_iter()
            .map(|name| operation::model::Method {
                name: name.to_string(),
                description: format!("Cairn {name}"),
                arguments: operation::model::RecordContract {
                    fields: Vec::new(),
                    deny_unknown_fields: true,
                },
                output: operation::model::RecordContract {
                    fields: Vec::new(),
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
            })
            .collect(),
        runtime: operation::model::RuntimeRequirement {
            kind: operation::runtime::CAIRN_RUNTIME_KIND.to_string(),
            key: operation::runtime::CAIRN_RUNTIME_KEY.to_string(),
            executor_identity: cairn_exec_id,
        },
        execution_requirements: operation::backend::ExecutionRequirements::cairn_read_only(),
        capabilities: vec![operation::CapabilityClass::ProcessRead],
        credential_bindings: Vec::new(),
        bounds: operation::model::Bounds {
            timeout_seconds: 30,
            input_bytes: 65_536,
            output_bytes: 65_536,
            artifact_bytes: 65_536,
        },
        required_non_claims: operation::model::REQUIRED_NON_CLAIMS.iter().map(|s| (*s).to_string()).collect(),
    };
    cairn_type.revision = operation::identity::type_revision(&cairn_type).expect("cairn rev");
    let cairn_catalog = operation::catalog::validate(operation::Catalog {
        schema: operation::model::CATALOG_SCHEMA.to_string(),
        types: vec![cairn_type.clone()],
    })
    .expect("cairn catalog");
    for bad_root in ["/tmp/repo/../escape", "/tmp/repo/", "/tmp/./repo", "relative/repo"] {
        let bad_cairn = operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![operation::OperationInstance {
                id: "bad-cairn".to_string(),
                display_alias: "Bad Cairn".to_string(),
                type_id: cairn_type.id.clone(),
                type_revision: cairn_type.revision.clone(),
                target: BTreeMap::from([(
                    operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
                    serde_json::json!(bad_root),
                )]),
                tags: BTreeMap::new(),
                method_defaults: BTreeMap::new(),
                credentials: BTreeMap::new(),
            }],
        };
        assert!(
            operation::instance::validate(bad_cairn, &cairn_catalog).is_err(),
            "Cairn target must reject non-clean path {bad_root:?}"
        );
    }
}
