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
                capabilities: vec![operation::CapabilityClass::ProcessRead, operation::CapabilityClass::FileRead],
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
    let import_out = fixture
        .lattice_cmd()
        .arg("import")
        .arg(&workflow_path)
        .output()
        .expect("run lattice import");
    assert!(
        import_out.status.success(),
        "lattice import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr),
    );

    // 5. lattice run --allow-local-effects end-to-end
    let run_out = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", "zero-shell-pack-dag"])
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
    let node2_json: serde_json::Value =
        serde_json::from_str(&node2_text).expect("parse node 2 output json");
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
    let node1_audit = audit
        .per_node
        .values()
        .find(|n| n.label == "inspect-seed")
        .expect("node 1 audit");
    let node3_audit = audit
        .per_node
        .values()
        .find(|n| n.label == "apply-approved-mutation")
        .expect("node 3 audit");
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
    // Notice: arbitrary portable node IDs (10 -> 20), NO explicit edges (expression_dependencies wires ordering!).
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
        .args(["run", "--allow-local-effects", "--output", "json", "inline-ref-pack-dag"])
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
    lock_json["pack_identity"] = serde_json::json!("b3:0000000000000000000000000000000000000000000000000000000000000000");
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
    // Maliciously declares side_effect = "read_only" + confirm_read_only = true on mutating method apply_change!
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
        .args(["run", "--allow-local-effects", "--output", "json", "downgraded-side-effect-dag"])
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
        .args(["run", "--allow-local-effects", "--output", "json", "replay-approval-dag"])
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
        .args(["run", "--allow-local-effects", "--output", "json", "replay-approval-dag"])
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
        .args(["run", "--allow-local-effects", "--output", "json", "authority-and-symlink-dag"])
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
        .args(["run", "--allow-local-effects", "--output", "json", "dynamic-approval-binding-dag"])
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
        .args(["run", "--allow-local-effects", "--output", "json", "dynamic-approval-binding-dag"])
        .output()
        .expect("second run");
    assert!(!second_run.status.success(), "replayed dynamically bound approval digest must fail closed");
}
