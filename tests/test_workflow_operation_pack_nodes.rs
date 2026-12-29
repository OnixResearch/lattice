//! End-to-end shift-left & live execution tests for first-class typed
//! Operation Pack workflow nodes (`NodeConfig::OperationPack`).

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use lattice::mcp_server::audit_workflow_authorities;
use lattice::operation;
use lattice::operation::runtime::pack::PACK_INVOCATION_SCHEMA;
use lattice::operation::runtime::pack::PackInvocationEnvelope;
use lattice::operation_pack as pack;
use lattice::shift_left::LintOptions;
use lattice::shift_left::SimulationMode;
use lattice::shift_left::explain_workflow_plan;
use lattice::shift_left::lint_nickel_file;
use lattice::shift_left::load_workflow_from_nickel_file;
use lattice::shift_left::simulate_workflow;
use lattice::store::Store;
use lattice::workflow_format::choregraph::lower_portable;
use lattice::workflow_format::workflow_to_portable;

const EXECUTABLE_MODE: u32 = 0o755;
const PACK_LICENSE: &str = "Apache-2.0";
const ANALYZER_OUTPUT_SCHEMA_ID: &str = "b3:e5f7781ff222896bf47b4e06857b6c0fef7ca6b253c1c3136639bf48acd81559";
const ANALYZER_RETENTION_ID: &str = "b3:2f5506bb11764e2e098b6ee4f773a5210d86c3c3e8b48b0145f4da2327ebb8e9";
const TRICKY_CHAIN_KEY: &str = "derived-$(id); 'quoted' \"double\" & | safe";

const ANALYZER_SCRIPT: &str = r##"#!/bin/sh
set -eu
if [ "${1:-}" != "analyze" ]; then
  exit 2
fi
while IFS= read -r line || [ -n "$line" ]; do
  :
done
printf '%s\n' '{"schema":"lattice.operation-pack-analyzer-output.v1","structured":{"summary":"workflow pack node analysis"},"markdown":"# Summary\n\nWorkflow pack node analysis.","non_claims":["analyzer output does not strengthen the original operation observation"]}'
"##;

const READ_ONLY_SCRIPT: &str = r#"#!/bin/sh
set -eu
stdin_payload=""
while IFS= read -r line || [ -n "$line" ]; do
  stdin_payload="${stdin_payload}${line}"
done
env_clean="true"
if [ -n "${LATTICE_TEST_AMBIENT_SECRET:-}" ]; then
  env_clean="false"
fi
printf '{"args_seen":"%s %s","count":7,"env_clean":%s,"next_key":"derived-$(id); '\''quoted'\'' \\"double\\" & | safe","received_envelope":%s}\n' "${1:-}" "${2:-}" "$env_clean" "$stdin_payload"
"#;

const MUTATING_SCRIPT: &str = r#"#!/bin/sh
set -eu
stdin_payload=""
while IFS= read -r line || [ -n "$line" ]; do
  stdin_payload="${stdin_payload}${line}"
done
printf '%s\n' "$stdin_payload" > mutation-envelope.json
printf '{"applied":true,"change_ref":"applied-dag-01"}\n'
"#;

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

struct WorkflowPackFixture {
    root: tempfile::TempDir,
    pack_root: PathBuf,
    lock_path: PathBuf,
    instances_path: PathBuf,
    repository_root: PathBuf,
    data_dir: PathBuf,
    config_path: PathBuf,
}

impl WorkflowPackFixture {
    fn build() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let pack_root = root.path().join("pack");
        std::fs::create_dir(&pack_root).expect("pack dir");
        let repository_root = root.path().join("repo");
        std::fs::create_dir(&repository_root).expect("repo dir");
        let data_dir = root.path().join("data");
        std::fs::create_dir(&data_dir).expect("data dir");

        let config_path = root.path().join("lattice.ncl");
        std::fs::write(
            &config_path,
            format!(
                "{{ data_dir = {:?}, default_timeout_secs = 30, shell = \"sh\", max_parallelism = 1 }}\n",
                data_dir.to_string_lossy()
            ),
        )
        .expect("write lattice config");

        let ro_exec = pack_root.join("acme-read-only-runtime");
        write_executable(&ro_exec, READ_ONLY_SCRIPT);
        let mut_exec = pack_root.join("acme-mutating-runtime");
        write_executable(&mut_exec, MUTATING_SCRIPT);
        let analyzer_exec = pack_root.join("acme-analyzer");
        write_executable(&analyzer_exec, ANALYZER_SCRIPT);

        let ro_executor_id = operation::identity::executor_file(&ro_exec).expect("ro executor id");
        let mut_executor_id = operation::identity::executor_file(&mut_exec).expect("mut executor id");

        let mut ro_type = operation::OperationType {
            id: "acme.inspect".to_string(),
            schema_version: operation::model::TYPE_SCHEMA_VERSION,
            revision: String::new(),
            description: "Generic bounded_process read-only inspection".to_string(),
            tags: vec!["acme".to_string(), "read-only".to_string()],
            methods: vec![operation::model::Method {
                name: "inspect_state".to_string(),
                description: "Inspect bounded state".to_string(),
                arguments: operation::model::RecordContract {
                    fields: vec![
                        operation::model::FieldContract {
                            name: "expected_count".to_string(),
                            value_type: operation::model::ValueType::Integer,
                            required: false,
                            max_bytes: 32,
                        },
                        operation::model::FieldContract {
                            name: "query".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: true,
                            max_bytes: 4096,
                        },
                    ],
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
                            name: "next_key".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: true,
                            max_bytes: 512,
                        },
                        operation::model::FieldContract {
                            name: "received_envelope".to_string(),
                            value_type: operation::model::ValueType::Object,
                            required: true,
                            max_bytes: 16384,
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
                capabilities: vec![operation::CapabilityClass::ProcessRead],
                side_effect: operation::model::SideEffectClass::ReadOnly,
            }],
            runtime: operation::model::RuntimeRequirement {
                kind: "bounded_process".to_string(),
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
                input_bytes: 65_536,
                output_bytes: 65_536,
                artifact_bytes: 4_096,
            },
            required_non_claims: operation::model::REQUIRED_NON_CLAIMS.iter().map(|s| (*s).to_string()).collect(),
        };
        ro_type.revision = operation::identity::type_revision(&ro_type).expect("ro type revision");

        let mut mut_type = operation::OperationType {
            id: "acme.mutate".to_string(),
            schema_version: operation::model::TYPE_SCHEMA_VERSION,
            revision: String::new(),
            description: "Generic bounded_process approval-gated mutation".to_string(),
            tags: vec!["acme".to_string(), "mutation".to_string()],
            methods: vec![operation::model::Method {
                name: "apply_change".to_string(),
                description: "Apply bounded state mutation behind explicit approval".to_string(),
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
                            max_bytes: 256,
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
        std::fs::write(pack_root.join("operation-catalog.ncl"), &catalog_bytes).expect("write catalog");

        let ro_bytes = std::fs::read(&ro_exec).expect("read ro exec");
        let mut_bytes = std::fs::read(&mut_exec).expect("read mut exec");
        let analyzer_bytes = std::fs::read(&analyzer_exec).expect("read analyzer exec");

        let platform = pack::shell::platform_label();
        let manifest = pack::Manifest {
            schema: pack::model::MANIFEST_SCHEMA.to_string(),
            pack_id: "acme.workflow-pack".to_string(),
            description: "Admitted bounded_process operation pack for workflow DAG tests".to_string(),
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
                identity: pack::content_identity(b"acme-workflow-admission"),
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
        let lock_path = root.path().join("pack.lock.json");
        pack::shell::installation::write_lock_create_only(&lock_path, &lock).expect("write lock");

        let canonical_repo = std::fs::canonicalize(&repository_root).expect("canonical repo");
        let target = BTreeMap::from([
            ("tenant".to_string(), serde_json::json!("sandbox")),
            (
                operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
                serde_json::json!(canonical_repo.to_string_lossy().into_owned()),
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
                    target: target.clone(),
                    tags: BTreeMap::from([("env".to_string(), "test".to_string())]),
                    method_defaults: BTreeMap::new(),
                    credentials: BTreeMap::new(),
                },
                operation::OperationInstance {
                    id: "acme-ro-instance".to_string(),
                    display_alias: "Acme read-only instance".to_string(),
                    type_id: ro_type.id.clone(),
                    type_revision: ro_type.revision.clone(),
                    target,
                    tags: BTreeMap::from([("env".to_string(), "test".to_string())]),
                    method_defaults: BTreeMap::new(),
                    credentials: BTreeMap::new(),
                },
            ],
        };
        let instances_path = root.path().join("instances.ncl");
        std::fs::write(&instances_path, nickel(&instances)).expect("write instances");

        Self {
            root,
            pack_root,
            lock_path,
            instances_path,
            repository_root,
            data_dir,
            config_path,
        }
    }

    fn lattice_cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lattice"));
        cmd.arg("--config").arg(&self.config_path);
        cmd.env("LATTICE_TEST_AMBIENT_SECRET", "must-never-leak-into-pack");
        cmd
    }

    fn write_three_node_workflow(&self, name: &str, approval_digest: &str) -> PathBuf {
        let workflow_path = self.root.path().join(format!("{name}.ncl"));
        let source = format!(
            r#"{{
  meta = {{
    name = "{name}",
    description = "Three-node zero-shell operation-pack DAG",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "inspect-seed",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{{ id = 101, label = "result", type_tag = "json" }}],
    }},
    {{
      id = 2,
      label = "inspect-chained",
      x = 260,
      y = 0,
      input_ports = [{{ id = 201, label = "input", type_tag = "json" }}],
      output_ports = [{{ id = 202, label = "result", type_tag = "json" }}],
    }},
    {{
      id = 3,
      label = "apply-approved-mutation",
      x = 520,
      y = 0,
      input_ports = [{{ id = 301, label = "input", type_tag = "json" }}],
      output_ports = [{{ id = 302, label = "result", type_tag = "json" }}],
    }},
  ],
  edges = [
    {{ source = 101, target = 201 }},
    {{ source = 202, target = 301 }},
  ],
  configs = [
    {{
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = {{ query = "seed-request" }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      }},
    }},
    {{
      node_id = 2,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = {{}},
        input_bindings = {{
          query = {{
            source_node_id = 1,
            source_port = "result",
            json_pointer = "/next_key",
          }},
          expected_count = {{
            source_node_id = 1,
            source_port = "result",
            json_pointer = "/count",
          }},
        }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 2,
      }},
    }},
    {{
      node_id = 3,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-mut-instance",
        method = "apply_change",
        arguments = {{ approval_token_digest = "{approval_digest}" }},
        input_bindings = {{
          target_key = {{
            source_node_id = 2,
            source_port = "result",
            json_pointer = "/received_envelope/arguments/query",
          }},
        }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = false,
        mutation_approval_digest = "{approval_digest}",
        side_effect = "mutation",
        sequence = 3,
      }},
    }},
  ],
  triggers = [],
}}
"#
        );
        std::fs::write(&workflow_path, source).expect("write workflow");
        workflow_path
    }
}

#[test]
fn three_node_zero_shell_dag_passes_import_lint_sim_and_live_run() {
    let fixture = WorkflowPackFixture::build();
    let approval_digest = operation::identity::hash_bytes("test.wf-pack.v1", b"approved-dag-001");
    let workflow_path = fixture.write_three_node_workflow("zero-shell-pack-dag", &approval_digest);

    // 1. lattice import --check
    let check_out = fixture
        .lattice_cmd()
        .args(["import", "--check"])
        .arg(&workflow_path)
        .output()
        .expect("run lattice import --check");
    assert!(
        check_out.status.success(),
        "lattice import --check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&check_out.stdout),
        String::from_utf8_lossy(&check_out.stderr),
    );

    // 2. lattice lint --strict (fatal=0, warnings=0)
    let lint_out = fixture
        .lattice_cmd()
        .args(["lint", "--strict", "--json"])
        .arg(&workflow_path)
        .output()
        .expect("run lattice lint --strict");
    assert!(
        lint_out.status.success(),
        "lattice lint --strict failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&lint_out.stdout),
        String::from_utf8_lossy(&lint_out.stderr),
    );
    let lint_json: serde_json::Value = serde_json::from_slice(&lint_out.stdout).expect("parse lint json");
    assert_eq!(lint_json["passed"], serde_json::json!(true), "lint report: {lint_json}");
    assert_eq!(lint_json["fatal_count"], serde_json::json!(0), "lint report: {lint_json}");
    assert_eq!(lint_json["warning_count"], serde_json::json!(0), "lint report: {lint_json}");

    // 3. lattice sim --all-branches (deadlocked=0)
    let sim_out = fixture
        .lattice_cmd()
        .args(["sim", "--all-branches", "--json"])
        .arg(&workflow_path)
        .output()
        .expect("run lattice sim --all-branches");
    assert!(
        sim_out.status.success(),
        "lattice sim --all-branches failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&sim_out.stdout),
        String::from_utf8_lossy(&sim_out.stderr),
    );
    let sim_json: serde_json::Value = serde_json::from_slice(&sim_out.stdout).expect("parse sim json");
    assert_eq!(sim_json["deadlocked_scenarios"], serde_json::json!(0), "sim report: {sim_json}");

    // 4. lattice import into store
    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("run lattice import");
    assert!(
        import_out.status.success(),
        "lattice import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr),
    );

    // 5. lattice run --allow-local-effects end-to-end
    let run_out = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "zero-shell-pack-dag",
        ])
        .output()
        .expect("run lattice run");
    if !run_out.status.success() {
        let store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open store");
        let details = store.load_run_details(lattice::engine::RunId(0));
        panic!(
            "lattice run failed:\nstdout={}\nstderr={}\ndetails={details:?}",
            String::from_utf8_lossy(&run_out.stdout),
            String::from_utf8_lossy(&run_out.stderr),
        );
    }
    let run_json: serde_json::Value = serde_json::from_slice(&run_out.stdout).expect("parse run json");
    assert_eq!(run_json["failures"], serde_json::json!(0), "run summary: {run_json}");
    assert_eq!(run_json["node_count"], serde_json::json!(3), "run summary: {run_json}");
    let run_id = run_json["run_id"].as_u64().expect("run_id u64");

    // 6. Verify Node 3 received chained JSON verbatim (including shell metacharacters) and cleared env!
    let envelope_bytes =
        std::fs::read(fixture.repository_root.join("mutation-envelope.json")).expect("read mutation envelope");
    let envelope: PackInvocationEnvelope = serde_json::from_slice(&envelope_bytes).expect("parse envelope");
    assert_eq!(envelope.schema, PACK_INVOCATION_SCHEMA);
    assert_eq!(envelope.method, "apply_change");
    assert_eq!(envelope.arguments.get("target_key"), Some(&serde_json::json!(TRICKY_CHAIN_KEY)));
    assert_eq!(envelope.arguments.get("approval_token_digest"), Some(&serde_json::json!(approval_digest)));

    // 7. Verify structured JSON outputs were published on all 3 nodes in Store
    let store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open store");
    let detail = store
        .load_run_details(lattice::engine::RunId(run_id))
        .expect("load run detail")
        .expect("run detail present");
    assert_eq!(detail.nodes.len(), 3);
    for step in &detail.nodes {
        assert_eq!(step.status, lattice::store::RunNodeDetailStatus::Completed);
        assert!(!step.outputs.is_empty());
        assert_eq!(step.outputs[0].port_label, "result");
    }
    let node2_output = detail.nodes.iter().find(|s| s.node_label == "inspect-chained").expect("node 2");
    let node2_text: String = node2_output.outputs.iter().map(|o| o.text.as_str()).collect::<Vec<_>>().join("\n");
    let node2_json: serde_json::Value = serde_json::from_str(&node2_text).expect("parse node 2 output json");
    assert_eq!(node2_json["env_clean"], serde_json::json!(true));
    assert_eq!(node2_json["received_envelope"]["arguments"]["query"], serde_json::json!(TRICKY_CHAIN_KEY));
    assert_eq!(node2_json["received_envelope"]["arguments"]["expected_count"], serde_json::json!(7));
    drop(store);

    // 8. Verify round-trip export -> import --check preserves typed operation_pack nodes!
    let exported_path = fixture.root.path().join("exported.ncl");
    let export_out = fixture
        .lattice_cmd()
        .args(["export", "--expanded", "zero-shell-pack-dag"])
        .arg(&exported_path)
        .output()
        .expect("run lattice export");
    assert!(
        export_out.status.success(),
        "lattice export failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&export_out.stdout),
        String::from_utf8_lossy(&export_out.stderr),
    );
    let rt_check = fixture
        .lattice_cmd()
        .args(["import", "--check"])
        .arg(&exported_path)
        .output()
        .expect("run round-trip import --check");
    assert!(
        rt_check.status.success(),
        "round-trip import --check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&rt_check.stdout),
        String::from_utf8_lossy(&rt_check.stderr),
    );
}

#[test]
fn authority_analysis_plan_and_choregraph_classify_mutating_pack_as_process_mutate() {
    let fixture = WorkflowPackFixture::build();
    let approval_digest = operation::identity::hash_bytes("test.wf-pack.auth.v1", b"approved-auth-001");
    let workflow_path = fixture.write_three_node_workflow("auth-audit-pack-dag", &approval_digest);
    let workflow = load_workflow_from_nickel_file(&workflow_path).expect("load workflow");

    // 1. mcp_server::analysis::audit_workflow_authorities
    let audit = audit_workflow_authorities(&workflow, None);
    assert!(audit.required_abilities.contains(&"process/execute".to_string()), "audit: {audit:?}");
    assert!(audit.required_abilities.contains(&"process/mutate".to_string()), "audit: {audit:?}");
    let node1_audit = audit.per_node.values().find(|n| n.label == "inspect-seed").expect("node 1 audit");
    let node3_audit = audit.per_node.values().find(|n| n.label == "apply-approved-mutation").expect("node 3 audit");
    assert!(node3_audit.abilities.contains(&"process/mutate".to_string()), "node3: {node3_audit:?}");
    assert!(!node3_audit.abilities.contains(&"process/execute".to_string()), "node3: {node3_audit:?}");
    let grant3 = audit
        .standalone_grants
        .iter()
        .find(|g| g.node_id == node3_audit.node_id)
        .expect("node 3 standalone grant");
    assert_eq!(grant3.operation, "lattice/operation_pack");
    assert_eq!(grant3.ability, "process/mutate");

    // 2. shift_left::explain_workflow_plan
    let plan = explain_workflow_plan(&workflow);
    assert!(!plan.has_cycle);
    assert!(plan.unbounded_nodes.is_empty(), "plan: {plan:?}");
    assert!(plan.all_authorities.contains(&"process/mutate".to_string()), "plan: {plan:?}");
    assert!(plan.all_authorities.contains(&"process/execute".to_string()), "plan: {plan:?}");
    let node3_auth = plan.required_authorities.get("apply-approved-mutation").expect("node 3 authorities");
    assert!(node3_auth.contains(&"process/mutate".to_string()), "node3_auth: {node3_auth:?}");

    // 3. shift_left::lint + shift_left::sim
    let lint = lint_nickel_file(&workflow_path, LintOptions { strict: true }).expect("lint file");
    assert!(lint.passed && lint.fatal_count == 0 && lint.warning_count == 0, "lint: {lint:?}");
    let sim = simulate_workflow(&workflow, SimulationMode::AllBranches { max_scenarios: 32 });
    assert_eq!(sim.deadlocked_scenarios, 0, "sim: {sim:?}");

    // 4. choregraph::lower_portable effect contract
    let portable = workflow_to_portable(&workflow);
    let lowered = lower_portable(&portable).expect("choregraph lower_portable");
    assert_eq!(lowered.machine.node_ids().len(), 3);
    let cfg1 = portable.configs.iter().find(|c| c.node_id == node1_audit.node_id).expect("cfg 1");
    let cfg3 = portable.configs.iter().find(|c| c.node_id == node3_audit.node_id).expect("cfg 3");
    assert_eq!(
        lattice::workflow_format::choregraph::effect_contract(cfg1),
        Some(("lattice://process/", "process/execute"))
    );
    assert_eq!(
        lattice::workflow_format::choregraph::effect_contract(cfg3),
        Some(("lattice://process/", "process/mutate"))
    );
}

#[test]
fn inline_ref_node_output_works_without_explicit_edges_and_preserves_json_types() {
    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("inline-ref-dag.ncl");
    // Notice: arbitrary portable node IDs (10 -> 20), NO explicit edges (expression_dependencies wires
    // ordering!).
    let source = r#"{
  meta = {
    name = "inline-ref-pack-dag",
    description = "Tests $ref:node_output:<node>:<pointer> without shell glue or explicit edges",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 10,
      label = "producer",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 1001, label = "result", type_tag = "json" }],
    },
    {
      id = 20,
      label = "consumer",
      x = 260,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 2001, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 10,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "initial" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
    {
      node_id = 20,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = {
          query = "$ref:node_output:10:/next_key",
          expected_count = "$ref:node_output:10:/count",
        },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 2,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write inline ref workflow");

    let lint = lint_nickel_file(&workflow_path, LintOptions { strict: true }).expect("lint");
    assert!(lint.passed && lint.fatal_count == 0 && lint.warning_count == 0, "lint: {lint:?}");

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    let run_out = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "inline-ref-pack-dag",
        ])
        .output()
        .expect("run");
    assert!(
        run_out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
    let run_json: serde_json::Value = serde_json::from_slice(&run_out.stdout).expect("parse run json");
    assert_eq!(run_json["failures"], serde_json::json!(0), "run json: {run_json}");
    let run_id = run_json["run_id"].as_u64().expect("run_id");

    let store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open store");
    let detail = store.load_run_details(lattice::engine::RunId(run_id)).expect("load").expect("detail");
    let consumer = detail.nodes.iter().find(|s| s.node_label == "consumer").expect("consumer step");
    let json_text: String = consumer.outputs.iter().map(|o| o.text.as_str()).collect::<Vec<_>>().join("\n");
    let json: serde_json::Value = serde_json::from_str(&json_text).expect("parse consumer json");
    assert_eq!(json["received_envelope"]["arguments"]["query"], serde_json::json!(TRICKY_CHAIN_KEY));
    assert_eq!(json["received_envelope"]["arguments"]["expected_count"], serde_json::json!(7));
}

#[test]
fn tampered_pack_lock_fails_closed() {
    let fixture = WorkflowPackFixture::build();
    let approval_digest = operation::identity::hash_bytes("test.wf-pack.tamper.v1", b"tamper-001");
    let workflow_path = fixture.write_three_node_workflow("tampered-lock-dag", &approval_digest);

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success());

    // Tamper pack.lock.json after workflow import.
    let mut lock_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fixture.lock_path).expect("read lock")).expect("parse lock");
    lock_json["pack_identity"] =
        serde_json::json!("b3:0000000000000000000000000000000000000000000000000000000000000000");
    std::fs::write(&fixture.lock_path, serde_json::to_vec_pretty(&lock_json).unwrap()).expect("tamper lock");

    let run_out = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", "tampered-lock-dag"])
        .output()
        .expect("run");
    assert!(!run_out.status.success(), "tampered lock must fail closed");
    assert!(!fixture.repository_root.join("mutation-envelope.json").exists(), "mutation must never run");
}

#[test]
fn downgraded_side_effect_fails_closed() {
    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("downgraded-side-effect.ncl");
    // Maliciously declares side_effect = "read_only" + confirm_read_only = true on mutating method
    // apply_change!
    let source = r#"{
  meta = {
    name = "downgraded-side-effect-dag",
    description = "Attempts to downgrade mutating pack method to read_only",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "downgraded-mutator",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-mut-instance",
        method = "apply_change",
        arguments = {
          approval_token_digest = "b3:1111111111111111111111111111111111111111111111111111111111111111",
          target_key = "should-never-apply",
        },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write downgraded workflow");

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    let run_out = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "downgraded-side-effect-dag",
        ])
        .output()
        .expect("run");
    assert!(!run_out.status.success(), "downgraded side_effect must fail closed");
    assert!(!fixture.repository_root.join("mutation-envelope.json").exists(), "mutation must never run");
}

#[test]
fn mutating_node_without_approval_fails_closed() {
    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("unapproved-mutation.ncl");
    let source = r#"{
  meta = {
    name = "unapproved-mutation-dag",
    description = "Mutating pack node missing approval digest",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "unapproved-mutator",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-mut-instance",
        method = "apply_change",
        arguments = { target_key = "no-approval" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = false,
        side_effect = "mutation",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write unapproved workflow");

    // Shift-left lint catches it immediately!
    let lint_out = fixture
        .lattice_cmd()
        .args(["lint", "--strict", "--json"])
        .arg(&workflow_path)
        .output()
        .expect("lint");
    assert!(!lint_out.status.success(), "unapproved mutation must fail lint --strict");

    // Import & run also fail closed!
    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    if import_out.status.success() {
        let run_out = fixture
            .lattice_cmd()
            .args(["run", "--allow-local-effects", "unapproved-mutation-dag"])
            .output()
            .expect("run");
        assert!(!run_out.status.success(), "unapproved mutation must fail closed on run");
    }
    assert!(!fixture.repository_root.join("mutation-envelope.json").exists(), "mutation must never run");
}

#[test]
fn replayed_mutation_approval_digest_fails_closed() {
    let fixture = WorkflowPackFixture::build();
    let approval_digest = operation::identity::hash_bytes("test.wf-pack.replay.v1", b"single-use-approval-001");
    let workflow_path = fixture.write_three_node_workflow("replay-approval-dag", &approval_digest);

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success());

    // First run succeeds and burns the approval digest in operation_approval_digests_v1.
    let first_run = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "replay-approval-dag",
        ])
        .output()
        .expect("first run");
    assert!(
        first_run.status.success(),
        "first run must succeed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&first_run.stdout),
        String::from_utf8_lossy(&first_run.stderr),
    );
    assert!(fixture.repository_root.join("mutation-envelope.json").exists());
    std::fs::remove_file(fixture.repository_root.join("mutation-envelope.json")).expect("remove marker");

    // Second run replays the EXACT SAME approval digest -> MUST FAIL CLOSED!
    let second_run = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "replay-approval-dag",
        ])
        .output()
        .expect("second run");
    assert!(
        !second_run.status.success(),
        "replayed mutation approval digest must fail closed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&second_run.stdout),
        String::from_utf8_lossy(&second_run.stderr),
    );
    assert!(
        !fixture.repository_root.join("mutation-envelope.json").exists(),
        "replayed mutation must never execute a second time",
    );
}

#[test]
fn missing_authority_and_symlink_pack_paths_fail_closed() {
    let fixture = WorkflowPackFixture::build();
    let approval_digest = operation::identity::hash_bytes("test.wf-pack.sec.v1", b"sec-001");
    let workflow_path = fixture.write_three_node_workflow("authority-and-symlink-dag", &approval_digest);

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success());

    // 1. Running without --allow-local-effects fails closed with authority denial.
    let denied_run = fixture
        .lattice_cmd()
        .args(["run", "--output", "json", "authority-and-symlink-dag"])
        .output()
        .expect("run without authority");
    assert!(!denied_run.status.success(), "run without --allow-local-effects must fail closed");
    assert!(!fixture.repository_root.join("mutation-envelope.json").exists());

    // 2. Replacing lock_path with a symlink fails closed at runtime!
    let real_lock_copy = fixture.root.path().join("real-lock-copy.json");
    std::fs::copy(&fixture.lock_path, &real_lock_copy).expect("copy lock");
    std::fs::remove_file(&fixture.lock_path).expect("remove original lock");
    symlink(&real_lock_copy, &fixture.lock_path).expect("create symlink lock");

    let symlink_run = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "authority-and-symlink-dag",
        ])
        .output()
        .expect("run with symlink lock");
    assert!(!symlink_run.status.success(), "symlinked lock_path must fail closed");
    assert!(!fixture.repository_root.join("mutation-envelope.json").exists());

    // 3. Also fails closed at import --check when lock_path is a symlink!
    let symlink_check = fixture
        .lattice_cmd()
        .args(["import", "--check"])
        .arg(&workflow_path)
        .output()
        .expect("import --check with symlink lock");
    assert!(!symlink_check.status.success(), "import --check must refuse symlinked lock_path");
    let _ = fixture.pack_root;
    let _ = fixture.instances_path;
}

#[test]
fn dynamic_mutation_approval_binding_from_upstream_node_executes_and_burns_digest() {
    let fixture = WorkflowPackFixture::build();
    let approval_digest = operation::identity::hash_bytes("test.wf-pack.dyn-approval.v1", b"dyn-001");
    let workflow_path = fixture.root.path().join("dynamic-approval-binding.ncl");
    let source = format!(
        r#"{{
  meta = {{
    name = "dynamic-approval-binding-dag",
    description = "Mutating pack node binds mutation_approval_binding from upstream structured output",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "emit-approval-context",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{{ id = 101, label = "result", type_tag = "json" }}],
    }},
    {{
      id = 2,
      label = "apply-dynamically-approved-mutation",
      x = 260,
      y = 0,
      input_ports = [{{ id = 201, label = "input", type_tag = "json" }}],
      output_ports = [{{ id = 202, label = "result", type_tag = "json" }}],
    }},
  ],
  edges = [
    {{ source = 101, target = 201 }},
  ],
  configs = [
    {{
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = {{ query = "{approval_digest}" }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      }},
    }},
    {{
      node_id = 2,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-mut-instance",
        method = "apply_change",
        arguments = {{}},
        input_bindings = {{
          approval_token_digest = {{
            source_node_id = 1,
            source_port = "result",
            json_pointer = "/received_envelope/arguments/query",
          }},
          target_key = {{
            source_node_id = 1,
            source_port = "result",
            json_pointer = "/next_key",
          }},
        }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = false,
        mutation_approval_binding = {{
          source_node_id = 1,
          source_port = "result",
          json_pointer = "/received_envelope/arguments/query",
        }},
        side_effect = "mutation",
        sequence = 2,
      }},
    }},
  ],
  triggers = [],
}}
"#
    );
    std::fs::write(&workflow_path, source).expect("write dynamic approval workflow");

    let lint = lint_nickel_file(&workflow_path, LintOptions { strict: true }).expect("lint");
    assert!(lint.passed && lint.fatal_count == 0 && lint.warning_count == 0, "lint: {lint:?}");

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    let first_run = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "dynamic-approval-binding-dag",
        ])
        .output()
        .expect("first run");
    assert!(
        first_run.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&first_run.stdout),
        String::from_utf8_lossy(&first_run.stderr),
    );
    let envelope_bytes =
        std::fs::read(fixture.repository_root.join("mutation-envelope.json")).expect("read mutation envelope");
    let envelope: PackInvocationEnvelope = serde_json::from_slice(&envelope_bytes).expect("parse envelope");
    assert_eq!(envelope.arguments.get("approval_token_digest"), Some(&serde_json::json!(approval_digest)));
    assert_eq!(envelope.arguments.get("target_key"), Some(&serde_json::json!(TRICKY_CHAIN_KEY)));

    // Replay with the same dynamically bound digest must fail closed.
    let second_run = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "dynamic-approval-binding-dag",
        ])
        .output()
        .expect("second run");
    assert!(!second_run.status.success(), "replayed dynamically bound approval digest must fail closed");
}

#[test]
fn export_expanded_escapes_nickel_interpolation_and_special_keys_round_trip() {
    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("special-keys-and-interp.ncl");
    // Include Nickel interpolation syntax `%{import "/etc/hosts"}` as literal data AND
    // special record keys (`first-name`, `in`, `a = 1`) in `arguments`.
    let source = r#"{
  meta = {
    name = "special-keys-and-interp-dag",
    description = "Verifies LAT-H1 Nickel interpolation and special key escaping on export --expanded",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "inspect-tricky",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = {
          query = "prefix \%{import \"/etc/hosts\"} suffix",
          "first-name" = "Ada",
          "in" = "keyword-key",
          "a = 1" = "equals-key",
        },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write special keys workflow");

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(
        import_out.status.success(),
        "import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr),
    );

    let exported_path = fixture.root.path().join("special-keys-exported.ncl");
    let export_out = fixture
        .lattice_cmd()
        .args(["export", "--expanded", "special-keys-and-interp-dag"])
        .arg(&exported_path)
        .output()
        .expect("export --expanded");
    assert!(
        export_out.status.success(),
        "export --expanded failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&export_out.stdout),
        String::from_utf8_lossy(&export_out.stderr),
    );
    let exported_text = std::fs::read_to_string(&exported_path).expect("read exported");
    assert!(!exported_text.contains("invalid_operation_pack"), "exported={exported_text}");

    let rt_check = fixture
        .lattice_cmd()
        .args(["import", "--check"])
        .arg(&exported_path)
        .output()
        .expect("round-trip import --check");
    assert!(
        rt_check.status.success(),
        "round-trip import --check failed:\nstdout={}\nstderr={}\nexported={exported_text}",
        String::from_utf8_lossy(&rt_check.stdout),
        String::from_utf8_lossy(&rt_check.stderr),
    );

    let reloaded = load_workflow_from_nickel_file(&exported_path).expect("reload exported workflow");
    let node_id = reloaded.graph.nodes().next().expect("node").id;
    let Some(lattice::engine::workflow::NodeConfig::OperationPack(pack_cfg)) = reloaded.node_config(node_id) else {
        panic!("expected OperationPack config");
    };
    assert_eq!(pack_cfg.arguments["query"], serde_json::json!("prefix %{import \"/etc/hosts\"} suffix"));
    assert_eq!(pack_cfg.arguments["first-name"], serde_json::json!("Ada"));
    assert_eq!(pack_cfg.arguments["in"], serde_json::json!("keyword-key"));
    assert_eq!(pack_cfg.arguments["a = 1"], serde_json::json!("equals-key"));
}

#[test]
fn operation_pack_node_config_hash_covers_all_fields() {
    use std::collections::HashMap;

    use lattice::engine::executor::node_execution_cache_key;
    use lattice::engine::workflow::NodeConfig;
    use lattice::engine::workflow::NodeId;

    let base_pack = pack::OperationPackNodeConfig {
        pack_path: "/tmp/pack".to_string(),
        lock_path: "/tmp/pack.lock.json".to_string(),
        instances_path: "/tmp/instances.ncl".to_string(),
        instance_id: "acme-ro".to_string(),
        method: "inspect_state".to_string(),
        arguments: serde_json::json!({ "query": "seed" }),
        input_bindings: BTreeMap::from([("extra".to_string(), pack::OperationPackInputBinding {
            source_node_id: 1,
            source_port: "result".to_string(),
            json_pointer: Some("/a".to_string()),
        })]),
        allow_licenses: vec!["Apache-2.0".to_string()],
        confirm_trust_local: true,
        confirm_read_only: true,
        mutation_approval_digest: None,
        mutation_approval_binding: None,
        side_effect: operation::model::SideEffectClass::ReadOnly,
        timeout_secs: Some(30),
        sequence: 1,
        ca_store_path: None,
    };
    let inputs = HashMap::new();
    let hash_of = |cfg: &pack::OperationPackNodeConfig| {
        node_execution_cache_key(NodeId(1), &NodeConfig::operation_pack(cfg.clone()), &inputs)
    };
    let base_hash = hash_of(&base_pack);

    let mut changed_pointer = base_pack.clone();
    changed_pointer.input_bindings.get_mut("extra").unwrap().json_pointer = Some("/b".to_string());
    assert_ne!(base_hash, hash_of(&changed_pointer), "input_bindings json_pointer must affect hash");

    let mut changed_timeout = base_pack.clone();
    changed_timeout.timeout_secs = Some(10);
    assert_ne!(base_hash, hash_of(&changed_timeout), "timeout_secs must affect hash");

    let mut changed_licenses = base_pack.clone();
    changed_licenses.allow_licenses = vec!["MIT".to_string()];
    assert_ne!(base_hash, hash_of(&changed_licenses), "allow_licenses must affect hash");

    let mut changed_approval_binding = base_pack.clone();
    changed_approval_binding.mutation_approval_binding = Some(pack::OperationPackInputBinding {
        source_node_id: 2,
        source_port: "result".to_string(),
        json_pointer: Some("/approval".to_string()),
    });
    assert_ne!(base_hash, hash_of(&changed_approval_binding), "mutation_approval_binding must affect hash");

    let mut changed_approval_digest = base_pack.clone();
    changed_approval_digest.mutation_approval_digest = Some(operation::identity::hash_bytes("test.h2.v1", b"approval"));
    assert_ne!(base_hash, hash_of(&changed_approval_digest), "mutation_approval_digest must affect hash");

    let mut changed_trust = base_pack.clone();
    changed_trust.confirm_trust_local = false;
    assert_ne!(base_hash, hash_of(&changed_trust), "confirm_trust_local must affect hash");

    let mut changed_ro = base_pack.clone();
    changed_ro.confirm_read_only = false;
    assert_ne!(base_hash, hash_of(&changed_ro), "confirm_read_only must affect hash");
}

#[test]
fn read_only_operation_pack_workflow_reruns_and_identical_siblings_succeed() {
    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("readonly-siblings.ncl");
    // Two IDENTICAL read-only sibling OperationPack nodes in the same DAG, run TWICE against the same
    // Store!
    let source = r#"{
  meta = {
    name = "readonly-siblings-dag",
    description = "Two identical read-only sibling operation-pack nodes run twice against the same Store",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "sibling-a",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
    {
      id = 2,
      label = "sibling-b",
      x = 0,
      y = 120,
      input_ports = [],
      output_ports = [{ id = 201, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "identical-ro-call" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
    {
      node_id = 2,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "identical-ro-call" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write sibling workflow");

    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    for attempt in 1..=2 {
        let run_out = fixture
            .lattice_cmd()
            .args([
                "run",
                "--allow-local-effects",
                "--output",
                "json",
                "readonly-siblings-dag",
            ])
            .output()
            .expect("run");
        assert!(
            run_out.status.success(),
            "read-only run #{attempt} must succeed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&run_out.stdout),
            String::from_utf8_lossy(&run_out.stderr),
        );
        let run_json: serde_json::Value = serde_json::from_slice(&run_out.stdout).expect("parse json");
        assert_eq!(run_json["failures"], serde_json::json!(0), "attempt #{attempt}: {run_json}");
        assert_eq!(run_json["node_count"], serde_json::json!(2), "attempt #{attempt}: {run_json}");
    }
}

#[test]
fn operation_pack_timeout_secs_enforced_and_persists_unknown_after_dispatch() {
    use redb::ReadableDatabase as _;
    use redb::ReadableTable as _;

    let fixture = WorkflowPackFixture::build();
    // Replace the read-only runtime script with a pure-shell infinite loop (works under cleared env)
    // and re-lock the pack.
    let slow_script = "#!/bin/sh\nset -eu\nwhile :; do :; done\n";
    let ro_exec = fixture.pack_root.join("acme-read-only-runtime");
    write_executable(&ro_exec, slow_script);
    let ro_bytes = std::fs::read(&ro_exec).expect("read slow exec");
    let ro_exec_id = operation::identity::executor_file(&ro_exec).expect("slow exec id");

    // Update catalog + manifest + lock cleanly so the pack is admitted with 30s/60s bounds.
    let catalog_path = fixture.pack_root.join("operation-catalog.ncl");
    let catalog_val = lattice::nickel::evaluate_file(&catalog_path).expect("eval catalog");
    let mut catalog: operation::Catalog = serde_json::from_value(catalog_val).expect("parse catalog");
    let ro_type = catalog.types.iter_mut().find(|t| t.id == "acme.inspect").expect("ro type");
    ro_type.runtime.executor_identity = ro_exec_id;
    ro_type.revision = operation::identity::type_revision(ro_type).expect("rev");
    let new_ro_rev = ro_type.revision.clone();
    let catalog_bytes = nickel(&catalog).into_bytes();
    std::fs::write(&catalog_path, &catalog_bytes).expect("rewrite catalog");

    let manifest_path = fixture.pack_root.join("manifest.ncl");
    let manifest_val = lattice::nickel::evaluate_file(&manifest_path).expect("eval manifest");
    let mut manifest: pack::Manifest = serde_json::from_value(manifest_val).expect("parse manifest");
    for item in &mut manifest.contents {
        if item.id == "operation-catalog" {
            item.content_identity = pack::content_identity(&catalog_bytes);
            item.byte_length = catalog_bytes.len() as u64;
        } else if item.id == "runtime-read-only" {
            item.content_identity = pack::content_identity(&ro_bytes);
            item.byte_length = ro_bytes.len() as u64;
        }
    }
    for op in &mut manifest.operations {
        if op.type_id == "acme.inspect" {
            op.type_revision = new_ro_rev.clone();
        }
    }
    std::fs::write(&manifest_path, nickel(&manifest)).expect("rewrite manifest");

    let inst_val = lattice::nickel::evaluate_file(&fixture.instances_path).expect("eval instances");
    let mut instances: operation::InstanceFile = serde_json::from_value(inst_val).expect("parse instances");
    for inst in &mut instances.instances {
        if inst.type_id == "acme.inspect" {
            inst.type_revision = new_ro_rev.clone();
        }
    }
    std::fs::write(&fixture.instances_path, nickel(&instances)).expect("rewrite instances");

    std::fs::remove_file(&fixture.lock_path).expect("rm old lock");
    let candidate = pack::shell::load(&fixture.pack_root).expect("load slow candidate");
    let facts = pack::AdmissionFacts {
        trusted_pack_identity: candidate.pack_identity.clone(),
        platform: pack::shell::platform_label(),
        dependency_identities: BTreeMap::new(),
        allowed_licenses: vec![PACK_LICENSE.to_string()],
        allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: BTreeMap::new(),
    };
    let lock = pack::create_lock(&candidate, &facts).expect("create lock");
    pack::shell::installation::write_lock_create_only(&fixture.lock_path, &lock).expect("write lock");

    let workflow_path = fixture.root.path().join("tight-timeout.ncl");
    let source = r#"{
  meta = {
    name = "tight-timeout-dag",
    description = "Enforces tighter node timeout_secs = 1 over 30s pack bound and records UnknownAfterDispatch",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "slow-inspect",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "slow" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        timeout_secs = 1,
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write slow workflow");
    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    let started = std::time::Instant::now();
    let run_out = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", "tight-timeout-dag"])
        .output()
        .expect("run");
    let elapsed = started.elapsed();
    assert!(!run_out.status.success(), "timed-out pack node must fail");
    assert!(
        elapsed.as_secs() < 4,
        "tighter timeout_secs = 1 must enforce timeout well before 5s sleep (elapsed={elapsed:?})"
    );

    // Verify effect_outcomes_v1 persisted UnknownAfterDispatch (LAT-H5) rather than ObservedFailure!
    let db = redb::Database::open(lattice::config::store_path(&fixture.data_dir)).expect("open redb");
    let txn = db.begin_read().expect("begin read");
    let outcomes_table: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("effect_outcomes_v1");
    let table = txn.open_table(outcomes_table).expect("open effect_outcomes_v1");
    let mut saw_unknown_after_dispatch = false;
    for entry in table.iter().expect("iter outcomes") {
        let (_, value) = entry.expect("entry");
        let event: lattice::engine::effect::authority::AuthorizationOutcomeEvent =
            serde_json::from_slice(value.value()).expect("decode outcome event");
        if event.state == lattice::engine::effect::authority::OutcomeState::UnknownAfterDispatch {
            saw_unknown_after_dispatch = true;
        }
    }
    assert!(
        saw_unknown_after_dispatch,
        "timed-out operation pack node must persist OutcomeState::UnknownAfterDispatch"
    );
}

#[test]
fn binding_only_edges_participate_in_sim_plan_lint_and_mcp_analysis() {
    use lattice::mcp_server::SimulationRequest;
    use lattice::mcp_server::default_lint_hook;
    use lattice::mcp_server::default_plan_hook;
    use lattice::mcp_server::default_sim_hook;

    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("binding-only-analysis.ncl");
    let source = r#"{
  meta = {
    name = "binding-only-analysis-dag",
    description = "Binding-only OperationPack edge with edges = [] for LAT-M2 verification",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 10,
      label = "producer",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 1001, label = "result", type_tag = "json" }],
    },
    {
      id = 20,
      label = "consumer",
      x = 260,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 2001, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 10,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "seed" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
    {
      node_id = 20,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = {},
        input_bindings = {
          query = {
            source_node_id = 10,
            source_port = "result",
            json_pointer = "/next_key",
          },
        },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 2,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write binding-only workflow");
    let workflow = load_workflow_from_nickel_file(&workflow_path).expect("load workflow");

    // 1. shift_left::simulate_workflow --fail-node producer must skip consumer!
    let sim = simulate_workflow(&workflow, SimulationMode::FailAtNode {
        node_id: "producer".to_string(),
    });
    assert_eq!(sim.scenarios.len(), 1, "sim={sim:?}");
    let trace = &sim.scenarios[0];
    assert!(trace.failed_nodes.iter().any(|n| n == "producer"), "trace={trace:?}");
    assert!(trace.skipped_nodes.iter().any(|n| n == "consumer"), "consumer must be skipped: trace={trace:?}");
    assert!(!trace.executed_nodes.iter().any(|n| n == "consumer"), "consumer must not execute: trace={trace:?}");

    // 2. shift_left::explain_workflow_plan sees edge_count >= 1, 2 waves, critical path of 2 nodes!
    let plan = explain_workflow_plan(&workflow);
    assert!(plan.edge_count >= 1, "plan={plan:?}");
    assert_eq!(plan.waves.len(), 2, "plan={plan:?}");
    assert_eq!(plan.critical_path_nodes, vec!["producer".to_string(), "consumer".to_string()]);

    // 3. mcp_server default_lint_hook reports zero orphan_node diagnostics!
    let mcp_lint = default_lint_hook(&workflow, true).expect("mcp lint");
    let diags = mcp_lint["diagnostics"].as_array().expect("diagnostics array");
    assert!(
        !diags.iter().any(|d| d["code"] == "orphan_node"),
        "binding-only nodes must not be flagged as orphans: {mcp_lint}"
    );

    // 4. mcp_server default_plan_hook reports edge_count >= 1, 2 waves, and 2-node critical path!
    let mcp_plan = default_plan_hook(&workflow).expect("mcp plan");
    assert!(mcp_plan["edge_count"].as_u64().unwrap_or(0) >= 1, "mcp_plan={mcp_plan}");
    assert_eq!(mcp_plan["waves"].as_array().map(Vec::len), Some(2), "mcp_plan={mcp_plan}");
    assert_eq!(mcp_plan["critical_path_nodes"].as_array().map(Vec::len), Some(2), "mcp_plan={mcp_plan}");

    // 5. mcp_server default_sim_hook fail_at producer skips consumer!
    let mcp_sim = default_sim_hook(&workflow, &SimulationRequest::fail_at("producer", 8)).expect("mcp sim");
    let mcp_trace = &mcp_sim["traces"][0];
    let skipped = mcp_trace["skipped_nodes"].as_array().expect("skipped_nodes");
    assert!(
        skipped.iter().any(|n| n.as_str().is_some_and(|s| s.contains("consumer"))),
        "mcp sim fail_at producer must skip consumer: {mcp_sim}"
    );
}

#[test]
fn missing_authority_fails_before_reserving_store_run_and_ancestor_symlink_fails_closed() {
    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("preflight-auth.ncl");
    let source = r#"{
  meta = {
    name = "preflight-auth-dag",
    description = "Verifies LAT-M5 preflight authority check before reserving a run in Store",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "ro-node",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "auth-check" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write workflow");
    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success());

    // LAT-M5: running with --input without --allow-local-effects fails in preflight BEFORE reserving
    // any run in Store!
    let inputs_path = fixture.root.path().join("empty-inputs.json");
    std::fs::write(&inputs_path, "{}\n").expect("write empty inputs");
    let denied = fixture
        .lattice_cmd()
        .args(["run", "--input"])
        .arg(&inputs_path)
        .args(["--output", "json", "preflight-auth-dag"])
        .output()
        .expect("run denied");
    assert!(!denied.status.success(), "must fail without --allow-local-effects");
    let store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open store");
    let runs = store.list_runs(10).expect("list runs");
    assert!(
        runs.is_empty(),
        "LAT-M5: missing effect authority must fail before reserving a run in Store, got: {runs:?}"
    );
    drop(store);

    // LAT-M1: ancestor symlink in instances_path fails closed!
    let real_inst_dir = fixture.root.path().join("real-inst-dir");
    std::fs::create_dir(&real_inst_dir).expect("mkdir");
    std::fs::copy(&fixture.instances_path, real_inst_dir.join("instances.ncl")).expect("copy instances");
    let symlink_dir = fixture.root.path().join("sym-inst-dir");
    symlink(&real_inst_dir, &symlink_dir).expect("symlink dir");
    let sym_instances_path = symlink_dir.join("instances.ncl");
    let candidate = pack::shell::load(&fixture.pack_root).expect("load candidate");
    let lock = pack::shell::load_lock(&fixture.lock_path).expect("load lock");
    let facts = pack::AdmissionFacts {
        trusted_pack_identity: candidate.pack_identity.clone(),
        platform: pack::shell::platform_label(),
        dependency_identities: BTreeMap::new(),
        allowed_licenses: vec![PACK_LICENSE.to_string()],
        allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: BTreeMap::new(),
    };
    let admitted = pack::admit(&candidate, &lock, &facts).expect("admit");
    let app_config = lattice::config::AppConfig {
        data_dir: fixture.data_dir.clone(),
        ..lattice::config::AppConfig::default()
    };
    let err = pack::shell::execution::execute(pack::shell::execution::Request {
        app_config: &app_config,
        pack_root: &fixture.pack_root,
        admitted: &admitted,
        instances_path: &sym_instances_path,
        instance_id: "acme-ro-instance",
        method: "inspect_state",
        arguments_json: r#"{"query":"ancestor-symlink"}"#,
        sequence: 1,
        prohibited_fragments: &[],
        cancellation: None,
        mutation_approval_digest: None,
        timeout_secs_override: None,
        execution_attempt_key: None,
    })
    .expect_err("ancestor symlink in instances_path must fail closed");
    assert!(err.to_string().contains("symlink") || err.to_string().contains("canonical"), "err={err}");
}

#[test]
fn subworkflow_with_operation_pack_node_executes_end_to_end() {
    let fixture = WorkflowPackFixture::build();
    let child_path = fixture.root.path().join("child-pack-wf.ncl");
    let child_source = r#"{
  meta = {
    name = "child-pack-wf",
    description = "Child workflow containing an OperationPack node",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "child-inspect",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "from-child-subworkflow" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&child_path, child_source).expect("write child workflow");
    let parent_path = fixture.root.path().join("parent-subwf.ncl");
    let parent_source = r#"{
  meta = {
    name = "parent-subwf",
    description = "Parent workflow invoking child-pack-wf subworkflow",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "call-child",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "subworkflow",
      subworkflow_name = "child-pack-wf",
      subworkflow_input_mappings = [],
      subworkflow_output_mappings = [
        { child_output = "result", parent_output = "result" },
      ],
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&parent_path, parent_source).expect("write parent workflow");

    let import_child = fixture.lattice_cmd().arg("import").arg(&child_path).output().expect("import child");
    assert!(import_child.status.success(), "stderr={}", String::from_utf8_lossy(&import_child.stderr));
    let import_parent = fixture.lattice_cmd().arg("import").arg(&parent_path).output().expect("import parent");
    assert!(import_parent.status.success(), "stderr={}", String::from_utf8_lossy(&import_parent.stderr));

    let run_out = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", "parent-subwf"])
        .output()
        .expect("run parent");
    assert!(
        run_out.status.success(),
        "LAT-M6 subworkflow with OperationPack must succeed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
    let run_json: serde_json::Value = serde_json::from_slice(&run_out.stdout).expect("parse json");
    assert_eq!(run_json["failures"], serde_json::json!(0), "run_json={run_json}");
}

#[test]
fn l1_relative_paths_rejected_without_root_and_l4_duplicate_ports_and_edge_contracts() {
    use lattice::engine::workflow::NodeConfig;
    use lattice::engine::workflow::PortSpec;
    use lattice::engine::workflow::Workflow;
    use lattice::engine::workflow::WorkflowTimestamp;

    // 1. LAT-L1: portable_to_workflow and from_nickel_value reject relative OperationPack paths!
    let mut rel_wf = Workflow::new("relative-no-root", WorkflowTimestamp::epoch());
    let n1_id = rel_wf.graph.add_node("rel-pack", &[], &[PortSpec::new("result", "json")]);
    rel_wf.set_node_config(
        n1_id,
        NodeConfig::operation_pack(pack::OperationPackNodeConfig {
            pack_path: "pack".to_string(),
            lock_path: "pack.lock.json".to_string(),
            instances_path: "instances.ncl".to_string(),
            instance_id: "acme-ro".to_string(),
            method: "inspect_state".to_string(),
            arguments: serde_json::json!({}),
            input_bindings: BTreeMap::new(),
            allow_licenses: vec!["Apache-2.0".to_string()],
            confirm_trust_local: true,
            confirm_read_only: true,
            mutation_approval_digest: None,
            mutation_approval_binding: None,
            side_effect: operation::model::SideEffectClass::ReadOnly,
            timeout_secs: None,
            sequence: 1,
            ca_store_path: None,
        }),
    );
    let portable = workflow_to_portable(&rel_wf);
    assert!(
        lattice::workflow_format::portable_to_workflow(portable.clone()).is_err(),
        "LAT-L1: portable_to_workflow must reject unresolved relative OperationPack paths"
    );
    let portable_val = serde_json::to_value(&portable).expect("portable value");
    assert!(
        lattice::workflow_format::from_nickel_value(portable_val, &BTreeMap::new()).is_err(),
        "LAT-L1: from_nickel_value must reject unresolved relative OperationPack paths"
    );

    // 2. LAT-L4a: duplicate output port labels resolve first-match consistently with runtime `.find()`.
    let mut dup_wf = Workflow::new("dup-port-wf", WorkflowTimestamp::epoch());
    let producer_id = dup_wf
        .graph
        .add_node("producer @output_schema[/next_key]:schema.alpha.v1", &[], &[PortSpec::new("result", "json")]);
    let consumer_id = dup_wf
        .graph
        .add_node("consumer @input_schema[query]:schema.beta.v1", &[], &[PortSpec::new("result", "json")]);
    dup_wf.set_node_config(
        consumer_id,
        NodeConfig::operation_pack(pack::OperationPackNodeConfig {
            pack_path: "/tmp/pack".to_string(),
            lock_path: "/tmp/pack.lock.json".to_string(),
            instances_path: "/tmp/instances.ncl".to_string(),
            instance_id: "acme-ro".to_string(),
            method: "inspect_state".to_string(),
            arguments: serde_json::json!({}),
            input_bindings: BTreeMap::from([("query".to_string(), pack::OperationPackInputBinding {
                source_node_id: producer_id.0,
                source_port: "result".to_string(),
                json_pointer: Some("/next_key".to_string()),
            })]),
            allow_licenses: vec!["Apache-2.0".to_string()],
            confirm_trust_local: true,
            confirm_read_only: true,
            mutation_approval_digest: None,
            mutation_approval_binding: None,
            side_effect: operation::model::SideEffectClass::ReadOnly,
            timeout_secs: None,
            sequence: 1,
            ca_store_path: None,
        }),
    );
    let mut dup_portable = workflow_to_portable(&dup_wf);
    let first_port_id = dup_portable.nodes[0].output_ports[0].id;
    dup_portable.nodes[0].output_ports.push(lattice::workflow_format::PortablePort {
        id: first_port_id + 99,
        label: "result".to_string(),
        type_tag: "json".to_string(),
    });
    let proj = lattice::expression_dependencies::portable_projection(&dup_portable).expect("projection");
    assert_eq!(proj.expression_dependencies.len(), 1);
    assert_eq!(
        proj.expression_dependencies[0].producer_output_port,
        lattice::expressions::ExpressionPortId(first_port_id),
        "LAT-L4: duplicate output port labels must select the first port, matching runtime .find()"
    );

    // 3. LAT-L4b: check_edge_contracts detects pointer-level schema mismatch on binding-only
    //    OperationPack edge!
    let contract_diags = lattice::shift_left::check_edge_contracts(&dup_wf);
    assert!(
        contract_diags
            .iter()
            .any(|d| d.code == lattice::shift_left::ShiftLeftDiagnosticCode::EdgeContractMismatch),
        "LAT-L4: pointer-level schema mismatch on OperationPack binding edge must be flagged: {contract_diags:?}"
    );
}

#[tokio::test]
async fn approval_gate_resume_with_downstream_operation_pack_node_succeeds() {
    use lattice::engine::RunId;
    use lattice::engine::value::Value;
    use lattice::engine::workflow::NodeConfig;
    use lattice::engine::workflow::PortSpec;
    use lattice::engine::workflow::Workflow;
    use lattice::engine::workflow::WorkflowTimestamp;
    use lattice::headless::HeadlessRunStatus;
    use lattice::headless::local_authority::LocalExactWorkflowAuthorityProvider;
    use lattice::workflow::gate::*;

    let fixture = WorkflowPackFixture::build();
    let app_config = lattice::config::AppConfig {
        data_dir: fixture.data_dir.clone(),
        ..lattice::config::AppConfig::default()
    };
    let store_path = lattice::config::store_path(&fixture.data_dir);
    let store = Store::new(&store_path).expect("open store");
    let approval_digest = operation::identity::hash_bytes("test.approval.lat2_h1.v1", b"approved-resume-mutation");

    let mut workflow = Workflow::new("approval-then-pack-dag", WorkflowTimestamp::epoch());
    let gate_node = workflow.add_approval_node("release-approval", ApprovalNodeConfig {
        gate_id: GateId::try_from_text("release-gate").expect("gate id"),
        safe_summary: "Approve downstream mutating operation pack node".to_string(),
        selected_input_ports: Vec::new(),
        required_artifacts: Vec::new(),
        authority: ApprovalAuthorityPolicy {
            profile: AuthorityProfile::LocalOperator,
            local_actors: vec![ActorId::try_from_text("reviewer").expect("actor")],
            accepted_abilities: vec![DecisionAbility::Approve, DecisionAbility::Reject],
            prohibit_self_approval: true,
            delegated_policy_reference: None,
        },
        expiry: ApprovalExpiryPolicy {
            decision_ttl_millis: 60_000,
            resume_ttl_millis: 60_000,
            approval_must_be_fresh_at_resume: true,
            clock_source: ClockSourceClass::UtcWallClock,
        },
        reason: ApprovalReasonPolicy {
            required: false,
            identity_bound: true,
            max_bytes: 256,
        },
        resume: ApprovalResumeSchema {
            values: vec![ResumeValueField {
                name: ResumeBindingName::try_from_text("approval_digest").expect("binding"),
                type_tag: "string".to_string(),
            }],
            credential_bindings: Vec::new(),
        },
        terminal: ApprovalTerminalPolicy {
            on_rejection: TerminalOutcome::FailWorkflow,
            on_expiry: TerminalOutcome::CancelWorkflow,
        },
        required_non_claims: REQUIRED_APPROVAL_NON_CLAIMS.map(str::to_owned).to_vec(),
    });
    let pack_node = workflow
        .graph
        .add_node("apply-after-approval", &[PortSpec::new("trigger", "string")], &[PortSpec::new("result", "json")]);
    workflow.set_node_config(
        pack_node,
        NodeConfig::operation_pack(pack::OperationPackNodeConfig {
            pack_path: fixture.pack_root.to_string_lossy().into_owned(),
            lock_path: fixture.lock_path.to_string_lossy().into_owned(),
            instances_path: fixture.instances_path.to_string_lossy().into_owned(),
            instance_id: "acme-mut-instance".to_string(),
            method: "apply_change".to_string(),
            arguments: serde_json::json!({
                "target_key": "post-approval-target",
                "approval_token_digest": approval_digest,
            }),
            input_bindings: BTreeMap::new(),
            allow_licenses: vec![PACK_LICENSE.to_string()],
            confirm_trust_local: true,
            confirm_read_only: false,
            mutation_approval_digest: Some(approval_digest.clone()),
            mutation_approval_binding: None,
            side_effect: operation::model::SideEffectClass::Mutation,
            timeout_secs: Some(15),
            sequence: 1,
            ca_store_path: None,
        }),
    );
    let gate_out = workflow.graph.node(gate_node).expect("gate").output_ports[0].id;
    let pack_in = workflow.graph.node(pack_node).expect("pack").input_ports[0].id;
    workflow.graph.add_edge(gate_out, pack_in).expect("connect gate to pack");
    store.save_workflow(&workflow).expect("save workflow");

    let authority_provider =
        LocalExactWorkflowAuthorityProvider::for_workflow(&workflow, RunId(1)).expect("local authority");
    let suspended = lattice::headless::run_saved_workflow_with_authority_provider(
        &store,
        "approval-then-pack-dag",
        RunId(1),
        &authority_provider,
    )
    .await
    .expect("workflow suspends at approval gate");
    assert_eq!(suspended.status, HeadlessRunStatus::Suspended);

    let request = store
        .load_workflow_approval_for_run(RunId(1))
        .expect("load approval request")
        .expect("approval request exists");
    let decide_out = lattice::workflow::gate::shell::decide(&store, &DecisionCommand {
        request_id: request.id.clone(),
        expected_workflow_revision: request.workflow_revision.clone(),
        actor: ActorId::try_from_text("reviewer").expect("actor"),
        decision: DecisionClass::Approve,
        reason: Some("approved for LAT2-H1 test".to_string()),
        observed_epoch_millis: request.requested_epoch_millis + 1_000,
        evidence: DecisionAuthorityEvidence::LocalOperator,
    })
    .expect("approve gate");
    assert!(matches!(decide_out, DecisionOutcome::Recorded { .. }));

    let approved_request = store
        .load_workflow_approval(&request.id)
        .expect("reload approved request")
        .expect("approved request exists");
    let resumed = lattice::workflow::gate::shell::resume_with_app_config_and_authority_provider(
        &store,
        &ResumeCommand {
            request_id: approved_request.id.clone(),
            expected_workflow_revision: approved_request.workflow_revision.clone(),
            expected_event_head: approved_request.events.last().expect("event head").id.clone(),
            owner: ResumeOwnerId::try_from_text("resume-worker").expect("owner"),
            observed_epoch_millis: approved_request.requested_epoch_millis + 2_000,
            values: vec![ResumeValue {
                name: ResumeBindingName::try_from_text("approval_digest").expect("binding"),
                value: Value::from_string(approval_digest.clone()),
            }],
            credentials: Vec::new(),
        },
        &app_config,
        &authority_provider,
    )
    .await
    .expect("LAT2-H1: approval gate resume with downstream OperationPack node must succeed");
    assert_eq!(
        resumed.summary.failures, 0,
        "LAT2-H1: downstream OperationPack node must complete cleanly after approval resume: {:?}",
        resumed.summary
    );
    assert!(
        fixture.repository_root.join("mutation-envelope.json").exists(),
        "LAT2-H1: mutating operation pack must have executed after approval resume"
    );
}

#[test]
fn post_dispatch_publication_failure_records_unknown_after_dispatch() {
    use redb::ReadableDatabase as _;
    use redb::ReadableTable as _;

    let fixture = WorkflowPackFixture::build();
    let workflow_path = fixture.root.path().join("post-dispatch-fail.ncl");
    let source = r#"{
  meta = {
    name = "post-dispatch-fail-dag",
    description = "Post-dispatch operation_data publication failure records UnknownAfterDispatch (LAT2-H2)",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "inspect-publish-blocked",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "publish-blocked" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write post-dispatch workflow");
    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    // Pre-create a stale operation-data mutation lock so the primary operation succeeds, then
    // post-dispatch `plane.publish` fails with Conflict("mutation owner is active or uncertain").
    let lock_file = fixture.data_dir.join(".operation-data-mutation.lock");
    std::fs::write(&lock_file, b"active\n").expect("create stale lock");

    let run_out = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "post-dispatch-fail-dag",
        ])
        .output()
        .expect("run");
    assert!(!run_out.status.success(), "post-dispatch publication failure must fail workflow");

    let db = redb::Database::open(lattice::config::store_path(&fixture.data_dir)).expect("open redb");
    let txn = db.begin_read().expect("begin read");
    let outcomes_table: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("effect_outcomes_v1");
    let table = txn.open_table(outcomes_table).expect("open effect_outcomes_v1");
    let mut saw_unknown_after_dispatch = false;
    for entry in table.iter().expect("iter outcomes") {
        let (_, value) = entry.expect("entry");
        let event: lattice::engine::effect::authority::AuthorizationOutcomeEvent =
            serde_json::from_slice(value.value()).expect("decode outcome event");
        if event.state == lattice::engine::effect::authority::OutcomeState::UnknownAfterDispatch {
            saw_unknown_after_dispatch = true;
        }
    }
    assert!(
        saw_unknown_after_dispatch,
        "LAT2-H2: post-dispatch plane.publish error must persist OutcomeState::UnknownAfterDispatch"
    );
}

#[test]
fn analyzer_timeout_clamped_by_timeout_secs_and_persists_unknown_after_dispatch() {
    use redb::ReadableDatabase as _;
    use redb::ReadableTable as _;

    let fixture = WorkflowPackFixture::build();
    // Replace only the analyzer script with a busy loop while keeping primary operation fast &
    // successful.
    let slow_analyzer = "#!/bin/sh\nset -eu\nwhile :; do :; done\n";
    let analyzer_exec = fixture.pack_root.join("acme-analyzer");
    write_executable(&analyzer_exec, slow_analyzer);
    let analyzer_bytes = std::fs::read(&analyzer_exec).expect("read slow analyzer");

    let manifest_path = fixture.pack_root.join("manifest.ncl");
    let manifest_val = lattice::nickel::evaluate_file(&manifest_path).expect("eval manifest");
    let mut manifest: pack::Manifest = serde_json::from_value(manifest_val).expect("parse manifest");
    for item in &mut manifest.contents {
        if item.id == "runtime-analyzer" {
            item.content_identity = pack::content_identity(&analyzer_bytes);
            item.byte_length = analyzer_bytes.len() as u64;
        }
    }
    manifest.analyzers[0].timeout_seconds = 15;
    std::fs::write(&manifest_path, nickel(&manifest)).expect("rewrite manifest");

    std::fs::remove_file(&fixture.lock_path).expect("rm old lock");
    let candidate = pack::shell::load(&fixture.pack_root).expect("load slow-analyzer candidate");
    let facts = pack::AdmissionFacts {
        trusted_pack_identity: candidate.pack_identity.clone(),
        platform: pack::shell::platform_label(),
        dependency_identities: BTreeMap::new(),
        allowed_licenses: vec![PACK_LICENSE.to_string()],
        allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: BTreeMap::new(),
    };
    let lock = pack::create_lock(&candidate, &facts).expect("create lock");
    pack::shell::installation::write_lock_create_only(&fixture.lock_path, &lock).expect("write lock");

    let workflow_path = fixture.root.path().join("slow-analyzer-timeout.ncl");
    let source = r#"{
  meta = {
    name = "slow-analyzer-timeout-dag",
    description = "Clamps 30s analyzer timeout to timeout_secs = 1 and records UnknownAfterDispatch (LAT2-H3)",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "fast-op-slow-analyzer",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{ id = 101, label = "result", type_tag = "json" }],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "acme-ro-instance",
        method = "inspect_state",
        arguments = { query = "slow-analyzer" },
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        timeout_secs = 1,
        sequence = 1,
      },
    },
  ],
  triggers = [],
}
"#;
    std::fs::write(&workflow_path, source).expect("write slow-analyzer workflow");
    let import_out = fixture.lattice_cmd().arg("import").arg(&workflow_path).output().expect("import");
    assert!(import_out.status.success(), "stderr={}", String::from_utf8_lossy(&import_out.stderr));

    let started = std::time::Instant::now();
    let run_out = fixture
        .lattice_cmd()
        .args([
            "run",
            "--allow-local-effects",
            "--output",
            "json",
            "slow-analyzer-timeout-dag",
        ])
        .output()
        .expect("run");
    let elapsed = started.elapsed();
    assert!(!run_out.status.success(), "timed-out required analyzer must fail node");
    assert!(
        elapsed.as_secs() < 5,
        "LAT2-H3: analyzer timeout must be clamped by timeout_secs = 1 (elapsed={elapsed:?})"
    );

    let db = redb::Database::open(lattice::config::store_path(&fixture.data_dir)).expect("open redb");
    let txn = db.begin_read().expect("begin read");
    let outcomes_table: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("effect_outcomes_v1");
    let table = txn.open_table(outcomes_table).expect("open effect_outcomes_v1");
    let mut saw_unknown_after_dispatch = false;
    for entry in table.iter().expect("iter outcomes") {
        let (_, value) = entry.expect("entry");
        let event: lattice::engine::effect::authority::AuthorizationOutcomeEvent =
            serde_json::from_slice(value.value()).expect("decode outcome event");
        if event.state == lattice::engine::effect::authority::OutcomeState::UnknownAfterDispatch {
            saw_unknown_after_dispatch = true;
        }
    }
    assert!(
        saw_unknown_after_dispatch,
        "LAT2-H3: required analyzer timeout after primary operation completed must persist UnknownAfterDispatch"
    );
}

#[test]
fn unsettled_read_only_workflow_run_blocks_subsequent_workflow_and_cli_runs_symmetrically() {
    let fixture = WorkflowPackFixture::build();
    let app_config = lattice::config::AppConfig {
        data_dir: fixture.data_dir.clone(),
        ..lattice::config::AppConfig::default()
    };
    let store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open store");

    // 1. Replace read-only script with a busy-loop so workflow attempt #1 ends in `RunState::Unknown`.
    let slow_script = "#!/bin/sh\nset -eu\nwhile :; do :; done\n";
    let ro_exec = fixture.pack_root.join("acme-read-only-runtime");
    write_executable(&ro_exec, slow_script);
    let ro_bytes = std::fs::read(&ro_exec).expect("read slow exec");
    let ro_exec_id = operation::identity::executor_file(&ro_exec).expect("slow exec id");

    let catalog_path = fixture.pack_root.join("operation-catalog.ncl");
    let catalog_val = lattice::nickel::evaluate_file(&catalog_path).expect("eval catalog");
    let mut catalog: operation::Catalog = serde_json::from_value(catalog_val).expect("parse catalog");
    let ro_type = catalog.types.iter_mut().find(|t| t.id == "acme.inspect").expect("ro type");
    ro_type.runtime.executor_identity = ro_exec_id;
    ro_type.revision = operation::identity::type_revision(ro_type).expect("rev");
    let new_ro_rev = ro_type.revision.clone();
    let catalog_bytes = nickel(&catalog).into_bytes();
    std::fs::write(&catalog_path, &catalog_bytes).expect("rewrite catalog");

    let manifest_path = fixture.pack_root.join("manifest.ncl");
    let manifest_val = lattice::nickel::evaluate_file(&manifest_path).expect("eval manifest");
    let mut manifest: pack::Manifest = serde_json::from_value(manifest_val).expect("parse manifest");
    for item in &mut manifest.contents {
        if item.id == "operation-catalog" {
            item.content_identity = pack::content_identity(&catalog_bytes);
            item.byte_length = catalog_bytes.len() as u64;
        } else if item.id == "runtime-read-only" {
            item.content_identity = pack::content_identity(&ro_bytes);
            item.byte_length = ro_bytes.len() as u64;
        }
    }
    for op in &mut manifest.operations {
        if op.type_id == "acme.inspect" {
            op.type_revision = new_ro_rev.clone();
        }
    }
    std::fs::write(&manifest_path, nickel(&manifest)).expect("rewrite manifest");

    let inst_val = lattice::nickel::evaluate_file(&fixture.instances_path).expect("eval instances");
    let mut instances: operation::InstanceFile = serde_json::from_value(inst_val).expect("parse instances");
    for inst in &mut instances.instances {
        if inst.type_id == "acme.inspect" {
            inst.type_revision = new_ro_rev.clone();
        }
    }
    std::fs::write(&fixture.instances_path, nickel(&instances)).expect("rewrite instances");

    std::fs::remove_file(&fixture.lock_path).expect("rm old lock");
    let candidate = pack::shell::load(&fixture.pack_root).expect("load slow candidate");
    let facts = pack::AdmissionFacts {
        trusted_pack_identity: candidate.pack_identity.clone(),
        platform: pack::shell::platform_label(),
        dependency_identities: BTreeMap::new(),
        allowed_licenses: vec![PACK_LICENSE.to_string()],
        allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: BTreeMap::new(),
    };
    let lock = pack::create_lock(&candidate, &facts).expect("create lock");
    pack::shell::installation::write_lock_create_only(&fixture.lock_path, &lock).expect("write lock");
    let admitted = pack::admit(&candidate, &lock, &facts).expect("admit slow pack");

    // Workflow attempt #1 times out -> RunState::Unknown, recorded in unsettled index.
    let first = pack::shell::execution::execute_with_store(
        pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"unsettled-symmetry"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
            timeout_secs_override: Some(1),
            execution_attempt_key: Some("wf-attempt-1"),
        },
        Some(&store),
    )
    .expect("first attempt produces Unknown outcome");
    assert_eq!(first.report.operation_state, operation::RunState::Unknown);
    assert_eq!(
        store
            .load_unsettled_operation_run(&first.report.invocation_identity)
            .expect("load unsettled")
            .map(|r| r.state),
        Some(operation::RunState::Unknown),
        "LAT2-H4: workflow Unknown run must be indexed as unsettled"
    );

    // Workflow attempt #2 with a fresh attempt key MUST be blocked symmetrically!
    let wf_retry_err = pack::shell::execution::execute_with_store(
        pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"unsettled-symmetry"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
            timeout_secs_override: Some(1),
            execution_attempt_key: Some("wf-attempt-2"),
        },
        Some(&store),
    )
    .expect_err("LAT2-H4: unsettled workflow Run #1 must block workflow Run #2");
    assert!(
        wf_retry_err.to_string().contains("unsettled"),
        "expected unsettled conflict error, got: {wf_retry_err}"
    );

    // CLI attempt (`execution_attempt_key: None`) MUST ALSO be blocked symmetrically!
    let cli_retry_err = pack::shell::execution::execute_with_store(
        pack::shell::execution::Request {
            app_config: &app_config,
            pack_root: &fixture.pack_root,
            admitted: &admitted,
            instances_path: &fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"unsettled-symmetry"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
            timeout_secs_override: Some(1),
            execution_attempt_key: None,
        },
        Some(&store),
    )
    .expect_err("LAT2-H4: unsettled workflow Run #1 must block CLI run");
    assert!(
        cli_retry_err.to_string().contains("unsettled"),
        "expected unsettled conflict error for CLI run, got: {cli_retry_err}"
    );

    // 2. On a normal fast fixture, completing workflow attempt #1 clears the unsettled index so attempt
    //    #2 succeeds!
    let fast_fixture = WorkflowPackFixture::build();
    let fast_config = lattice::config::AppConfig {
        data_dir: fast_fixture.data_dir.clone(),
        ..lattice::config::AppConfig::default()
    };
    let fast_store = Store::new(lattice::config::store_path(&fast_fixture.data_dir)).expect("open fast store");
    let fast_candidate = pack::shell::load(&fast_fixture.pack_root).expect("load fast pack");
    let fast_lock = pack::shell::load_lock(&fast_fixture.lock_path).expect("load fast lock");
    let fast_facts = pack::AdmissionFacts {
        trusted_pack_identity: fast_candidate.pack_identity.clone(),
        platform: pack::shell::platform_label(),
        dependency_identities: BTreeMap::new(),
        allowed_licenses: vec![PACK_LICENSE.to_string()],
        allowed_capabilities: fast_candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: BTreeMap::new(),
    };
    let fast_admitted = pack::admit(&fast_candidate, &fast_lock, &fast_facts).expect("admit fast pack");

    let ok1 = pack::shell::execution::execute_with_store(
        pack::shell::execution::Request {
            app_config: &fast_config,
            pack_root: &fast_fixture.pack_root,
            admitted: &fast_admitted,
            instances_path: &fast_fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"settled-ok"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
            timeout_secs_override: None,
            execution_attempt_key: Some("wf-ok-1"),
        },
        Some(&fast_store),
    )
    .expect("fast attempt #1 succeeds");
    assert_eq!(ok1.report.status, pack::shell::execution::Status::Completed);
    assert!(
        fast_store
            .load_unsettled_operation_run(&ok1.report.invocation_identity)
            .expect("load unsettled after complete")
            .is_none(),
        "LAT2-H4: completed workflow run must clear unsettled marker"
    );

    let ok2 = pack::shell::execution::execute_with_store(
        pack::shell::execution::Request {
            app_config: &fast_config,
            pack_root: &fast_fixture.pack_root,
            admitted: &fast_admitted,
            instances_path: &fast_fixture.instances_path,
            instance_id: "acme-ro-instance",
            method: "inspect_state",
            arguments_json: r#"{"query":"settled-ok"}"#,
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: None,
            mutation_approval_digest: None,
            timeout_secs_override: None,
            execution_attempt_key: Some("wf-ok-2"),
        },
        Some(&fast_store),
    )
    .expect("LAT2-H4: fast attempt #2 succeeds after attempt #1 settled");
    assert_eq!(ok2.report.status, pack::shell::execution::Status::Completed);
}

#[test]
fn pass2_topology_self_cycle_edge_dedup_condition_sim_parity_and_lossy_bindings() {
    use lattice::control_flow::ConditionBranch;
    use lattice::control_flow::ConditionNodeConfig;
    use lattice::control_flow::ConditionPredicate;
    use lattice::engine::workflow::NodeConfig;
    use lattice::engine::workflow::PortSpec;
    use lattice::engine::workflow::Workflow;
    use lattice::engine::workflow::WorkflowTimestamp;
    use lattice::mcp_server::SimulationRequest;
    use lattice::mcp_server::default_lint_hook;
    use lattice::mcp_server::default_sim_hook;

    let sample_pack = |arguments: serde_json::Value,
                       input_bindings: BTreeMap<String, pack::OperationPackInputBinding>| {
        NodeConfig::operation_pack(pack::OperationPackNodeConfig {
            pack_path: "/tmp/pack".to_string(),
            lock_path: "/tmp/pack.lock.json".to_string(),
            instances_path: "/tmp/instances.ncl".to_string(),
            instance_id: "acme-ro".to_string(),
            method: "inspect_state".to_string(),
            arguments,
            input_bindings,
            allow_licenses: vec!["Apache-2.0".to_string()],
            confirm_trust_local: true,
            confirm_read_only: true,
            mutation_approval_digest: None,
            mutation_approval_binding: None,
            side_effect: operation::model::SideEffectClass::ReadOnly,
            timeout_secs: None,
            sequence: 1,
            ca_store_path: None,
        })
    };

    // 1. LAT2-M4: Self-referencing OperationPack binding sets has_cycle = true in WorkflowTopology and
    //    MCP sim!
    let mut self_cycle_wf = Workflow::new("self-cycle-pack", WorkflowTimestamp::epoch());
    let n1 = self_cycle_wf.graph.add_node("self-pack", &[], &[PortSpec::new("result", "json")]);
    self_cycle_wf.set_node_config(
        n1,
        sample_pack(serde_json::json!({ "query": format!("$ref:node_output:{}", n1.0) }), BTreeMap::new()),
    );
    let self_plan = explain_workflow_plan(&self_cycle_wf);
    assert!(self_plan.has_cycle, "LAT2-M4: self-referencing OperationPack binding must set has_cycle = true");
    let mcp_cycle_sim = default_sim_hook(&self_cycle_wf, &SimulationRequest::all_branches(8));
    assert!(
        mcp_cycle_sim.is_err(),
        "LAT2-M4: MCP analysis must detect self-referencing OperationPack binding cycle"
    );

    // 2. LAT2-M5: Explicit edge + implicit binding sharing node-wide schema/unit mismatch emits no
    //    duplicates!
    let mut dedup_wf = Workflow::new("dedup-contracts", WorkflowTimestamp::epoch());
    let src = dedup_wf
        .graph
        .add_node("src @output_schema:schema.a.v1 @output_unit:time:seconds", &[], &[PortSpec::new("result", "json")]);
    let dst = dedup_wf.graph.add_node(
        "dst @input_schema:schema.b.v1 @input_unit:time:milliseconds",
        &[PortSpec::new("in", "json")],
        &[PortSpec::new("result", "json")],
    );
    let src_out = dedup_wf.graph.node(src).unwrap().output_ports[0].id;
    let dst_in = dedup_wf.graph.node(dst).unwrap().input_ports[0].id;
    dedup_wf.graph.add_edge(src_out, dst_in).expect("connect explicit edge");
    dedup_wf.set_node_config(
        dst,
        sample_pack(serde_json::json!({ "query": format!("$ref:node_output:{}", src.0) }), BTreeMap::new()),
    );
    let diags = lattice::shift_left::check_edge_contracts(&dedup_wf);
    let schema_count = diags
        .iter()
        .filter(|d| d.code == lattice::shift_left::ShiftLeftDiagnosticCode::EdgeContractMismatch)
        .count();
    let unit_count = diags
        .iter()
        .filter(|d| d.code == lattice::shift_left::ShiftLeftDiagnosticCode::EdgeUnitMismatch)
        .count();
    assert_eq!(schema_count, 1, "LAT2-M5: duplicate EdgeContractMismatch must be deduplicated: {diags:?}");
    assert_eq!(unit_count, 1, "LAT2-M5: duplicate EdgeUnitMismatch must be deduplicated: {diags:?}");

    // 3. LAT2-L2: Condition node + nonexistent source_port binding simulates as Skipped in BOTH
    //    shift_left and MCP!
    let mut cond_wf = Workflow::new("cond-nonexistent-port", WorkflowTimestamp::epoch());
    let cond = cond_wf
        .graph
        .add_node("gate-cond", &[], &[PortSpec::new("yes", "json"), PortSpec::new("no", "json")]);
    cond_wf.set_node_config(
        cond,
        NodeConfig::Condition(ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "yes".to_string(),
                    predicate: ConditionPredicate::StringEquals("yes".to_string()),
                },
                ConditionBranch {
                    label: "no".to_string(),
                    predicate: ConditionPredicate::StringEquals("no".to_string()),
                },
            ],
        }),
    );
    let downstream = cond_wf.graph.add_node("downstream-pack", &[], &[PortSpec::new("result", "json")]);
    cond_wf.set_node_config(
        downstream,
        sample_pack(
            serde_json::json!({ "query": format!("$ref:node_output:{}:missing_branch", cond.0) }),
            BTreeMap::new(),
        ),
    );
    let shift_sim = simulate_workflow(&cond_wf, SimulationMode::AllBranches { max_scenarios: 8 });
    assert!(!shift_sim.scenarios.is_empty());
    for trace in &shift_sim.scenarios {
        assert!(
            trace.skipped_nodes.iter().any(|n| n == "downstream-pack"),
            "LAT2-L2: nonexistent Condition source_port binding must simulate as Skipped in shift_left::sim: {trace:?}"
        );
        assert!(
            !trace.executed_nodes.iter().any(|n| n == "downstream-pack"),
            "LAT2-L2: nonexistent Condition source_port binding must not execute in shift_left::sim: {trace:?}"
        );
    }
    let mcp_sim = default_sim_hook(&cond_wf, &SimulationRequest::all_branches(8)).expect("mcp sim");
    let mcp_traces = mcp_sim["traces"].as_array().expect("mcp traces");
    assert!(!mcp_traces.is_empty());
    for trace in mcp_traces {
        let skipped = trace["skipped_nodes"].as_array().expect("skipped_nodes");
        assert!(
            skipped.iter().any(|n| n.as_str().is_some_and(|s| s.contains("downstream-pack"))),
            "LAT2-L2: nonexistent Condition source_port binding must simulate as Skipped in MCP analysis: {mcp_sim}"
        );
    }

    // 4. LAT2-L3: Malformed sibling binding must NOT drop valid sibling binding edge in topology or
    //    MCP!
    let mut lossy_wf = Workflow::new("lossy-sibling-bindings", WorkflowTimestamp::epoch());
    let upstream = lossy_wf.graph.add_node("upstream-src", &[], &[PortSpec::new("result", "json")]);
    let consumer = lossy_wf.graph.add_node("consumer-pack", &[], &[PortSpec::new("result", "json")]);
    lossy_wf.set_node_config(
        consumer,
        sample_pack(
            serde_json::json!({
                "valid_arg": format!("$ref:node_output:{}", upstream.0),
                "broken_arg": "$ref:node_output:not-a-number",
            }),
            BTreeMap::new(),
        ),
    );
    let lossy_plan = explain_workflow_plan(&lossy_wf);
    assert_eq!(
        lossy_plan.waves.len(),
        2,
        "LAT2-L3: valid sibling binding must keep upstream -> consumer in 2 sequential waves despite malformed sibling: {:?}",
        lossy_plan.waves
    );
    let mcp_lint = default_lint_hook(&lossy_wf, false).expect("mcp lint");
    let mcp_diags = mcp_lint["diagnostics"].as_array().expect("diagnostics array");
    assert!(
        !mcp_diags.iter().any(|d| d["code"] == "orphan_node"),
        "LAT2-L3: valid sibling binding must connect nodes in MCP analysis despite malformed sibling: {mcp_lint}"
    );
}
