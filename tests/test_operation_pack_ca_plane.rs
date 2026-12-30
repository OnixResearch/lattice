//! End-to-end tests for Pillar #3a: Native `ca://` `BaoBlobRef` data plane
//! (`ca-bao.16k.v1`), `OperationPackNodeConfig.ca_store_path` pre/post-dispatch
//! cryptographic verification, and cross-machine `CaStepCache` delta bundles.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use base64::Engine as _;
use lattice::engine::executor::node_execution_cache_key;
use lattice::engine::workflow::NodeConfig;
use lattice::engine::workflow::NodeId;
use lattice::engine::workflow::PortSpec;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::operation;
use lattice::operation_pack as pack;
use lattice::operation_pack::ca_plane::BAO_CHUNK_BYTES;
use lattice::operation_pack::ca_plane::BAO_CHUNK_BYTES_U32;
use lattice::operation_pack::ca_plane::BaoBlobRef;
use lattice::operation_pack::ca_plane::BaoBlobRefMetadata;
use lattice::operation_pack::ca_plane::BaoInclusionProof;
use lattice::operation_pack::ca_plane::BaoProofSibling;
use lattice::operation_pack::ca_plane::CA_CACHE_BUNDLE_SIGNATURE_ALG;
use lattice::operation_pack::ca_plane::CA_CACHE_BUNDLE_SIGNATURE_SCHEMA;
use lattice::operation_pack::ca_plane::CA_MANIFEST_SCHEMA;
use lattice::operation_pack::ca_plane::CA_STEP_CACHE_BUNDLE_SCHEMA;
use lattice::operation_pack::ca_plane::CaBlobManifest;
use lattice::operation_pack::ca_plane::CaCacheBundleSignature;
use lattice::operation_pack::ca_plane::CaPlaneError;
use lattice::operation_pack::ca_plane::CaStepCache;
use lattice::operation_pack::ca_plane::CaStepCacheEntry;
use lattice::operation_pack::ca_plane::CaStepKeyInput;
use lattice::operation_pack::ca_plane::EMPTY_BAO_ROOT_BLAKE3;
use lattice::operation_pack::ca_plane::EMPTY_CONTENT_BLAKE3;
use lattice::operation_pack::ca_plane::LatticeCaBaoStore;
use lattice::operation_pack::ca_plane::MAX_BUNDLE_CHUNKS;
use lattice::operation_pack::ca_plane::MAX_BUNDLE_ENTRIES;
use lattice::operation_pack::ca_plane::MAX_BUNDLE_MANIFESTS;
use lattice::operation_pack::ca_plane::MAX_BUNDLE_TOTAL_BYTES;
use lattice::operation_pack::ca_plane::MAX_INCLUSION_PROOF_SIBLINGS;
use lattice::operation_pack::ca_plane::MAX_MANIFEST_CHUNKS;
use lattice::operation_pack::ca_plane::MAX_STEP_ENTRY_BYTES;
use lattice::operation_pack::ca_plane::VerifiedCacheBundle;
use lattice::operation_pack::ca_plane::build_bao_blob_ref;
use lattice::operation_pack::ca_plane::build_inclusion_proof_from_bytes;
use lattice::operation_pack::ca_plane::compute_bao_chunk_hashes;
use lattice::operation_pack::ca_plane::compute_canonical_bao_root_hex;
use lattice::operation_pack::ca_plane::extract_ca_refs;
use lattice::operation_pack::ca_plane::sign_cache_bundle;
use lattice::operation_pack::ca_plane::verify_cache_bundle_signature;
use lattice::operation_pack::ca_plane::verify_inclusion_proof;
use lattice::operation_pack::ca_plane::verify_json_ca_refs;
use lattice::pre_commit_mesh::HostSigningKey;
use lattice::store::Store;
use lattice::workflow_format::workflow_to_portable;
use zeroize::Zeroizing;

const EXECUTABLE_MODE: u32 = 0o755;
const PACK_LICENSE: &str = "Apache-2.0";

const CA_PASS_SCRIPT: &str = r#"#!/bin/sh
set -eu
stdin_payload=""
while IFS= read -r line || [ -n "$line" ]; do
  stdin_payload="${stdin_payload}${line}"
done
printf 'spawned\n' >> spawn-audit.log
after_root="${stdin_payload#*\"bao_root_blake3\":\"}"
root_hex="${after_root%%\"*}"
case "$stdin_payload" in
  *'"stage":"stage1"'*)
    after_next="${stdin_payload#*\"next_blob\":}"
    next_obj="${after_next%%\}*}"
    printf '{"stage":"stage1","output_blob":%s},"input_uri":"ca://%s"}\n' "$next_obj" "$root_hex"
    ;;
  *'"stage":"forge_output"'*)
    printf '{"stage":"forge_output","verified_uri":"ca://0000000000000000000000000000000000000000000000000000000000000000"}\n'
    ;;
  *)
    printf '{"stage":"stage2","verified_uri":"ca://%s","stdin_bytes":%d}\n' "$root_hex" "${#stdin_payload}"
    ;;
esac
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

fn test_signing_key(seed_byte: u8) -> HostSigningKey {
    HostSigningKey::from_seed(&Zeroizing::new([seed_byte; 32])).expect("test Ed25519 signing key")
}

struct CaWorkflowFixture {
    root: tempfile::TempDir,
    ca_store_dir: PathBuf,
    repository_root: PathBuf,
    data_dir: PathBuf,
    config_path: PathBuf,
}

impl CaWorkflowFixture {
    fn build() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let pack_root = root.path().join("pack");
        std::fs::create_dir(&pack_root).expect("pack dir");
        let repository_root = root.path().join("repo");
        std::fs::create_dir(&repository_root).expect("repo dir");
        let data_dir = root.path().join("data");
        std::fs::create_dir(&data_dir).expect("data dir");
        let ca_store_dir = root.path().join("ca-store");
        let _ = LatticeCaBaoStore::open_or_create(&ca_store_dir).expect("create ca store");

        let config_path = root.path().join("lattice.ncl");
        std::fs::write(
            &config_path,
            format!(
                "{{ data_dir = {:?}, default_timeout_secs = 30, shell = \"sh\", max_parallelism = 1 }}\n",
                data_dir.to_string_lossy()
            ),
        )
        .expect("write lattice config");

        let exec_path = pack_root.join("ca-pass-runtime");
        write_executable(&exec_path, CA_PASS_SCRIPT);
        let executor_id = operation::identity::executor_file(&exec_path).expect("executor id");

        let mut op_type = operation::OperationType {
            id: "acme.ca_pass".to_string(),
            schema_version: operation::model::TYPE_SCHEMA_VERSION,
            revision: String::new(),
            description: "Bounded process passing 2 MiB payloads via BaoBlobRef pointers".to_string(),
            tags: vec!["acme".to_string(), "ca".to_string()],
            methods: vec![operation::model::Method {
                name: "relay_blob".to_string(),
                description: "Relay BaoBlobRef pointer without expanding payload into JSON".to_string(),
                arguments: operation::model::RecordContract {
                    fields: vec![
                        operation::model::FieldContract {
                            name: "input_blob".to_string(),
                            value_type: operation::model::ValueType::Object,
                            required: true,
                            max_bytes: 2_048,
                        },
                        operation::model::FieldContract {
                            name: "next_blob".to_string(),
                            value_type: operation::model::ValueType::Object,
                            required: false,
                            max_bytes: 2_048,
                        },
                        operation::model::FieldContract {
                            name: "stage".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: true,
                            max_bytes: 64,
                        },
                    ],
                    deny_unknown_fields: true,
                },
                output: operation::model::RecordContract {
                    fields: vec![
                        operation::model::FieldContract {
                            name: "input_uri".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: false,
                            max_bytes: 128,
                        },
                        operation::model::FieldContract {
                            name: "output_blob".to_string(),
                            value_type: operation::model::ValueType::Object,
                            required: false,
                            max_bytes: 2_048,
                        },
                        operation::model::FieldContract {
                            name: "stage".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: true,
                            max_bytes: 64,
                        },
                        operation::model::FieldContract {
                            name: "stdin_bytes".to_string(),
                            value_type: operation::model::ValueType::Integer,
                            required: false,
                            max_bytes: 32,
                        },
                        operation::model::FieldContract {
                            name: "verified_uri".to_string(),
                            value_type: operation::model::ValueType::String,
                            required: false,
                            max_bytes: 128,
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
                key: "ca-pass-v1".to_string(),
                executor_identity: executor_id,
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
        op_type.revision = operation::identity::type_revision(&op_type).expect("type revision");

        let catalog = operation::Catalog {
            schema: operation::model::CATALOG_SCHEMA.to_string(),
            types: vec![op_type.clone()],
        };
        let catalog_bytes = nickel(&catalog).into_bytes();
        std::fs::write(pack_root.join("operation-catalog.ncl"), &catalog_bytes).expect("write catalog");

        let exec_bytes = std::fs::read(&exec_path).expect("read exec");
        let platform = pack::shell::platform_label();
        let manifest = pack::Manifest {
            schema: pack::model::MANIFEST_SCHEMA.to_string(),
            pack_id: "acme.ca-plane-pack".to_string(),
            description: "Admitted bounded_process operation pack for CA plane tests".to_string(),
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
                    id: "runtime-ca-pass".to_string(),
                    role: pack::ContentRole::RuntimeArtifact,
                    path: "ca-pass-runtime".to_string(),
                    content_identity: pack::content_identity(&exec_bytes),
                    byte_length: exec_bytes.len() as u64,
                    media_class: "executable".to_string(),
                },
            ],
            operations: vec![pack::OperationBinding {
                type_id: op_type.id.clone(),
                type_revision: op_type.revision.clone(),
                catalog_content_id: "operation-catalog".to_string(),
                runtime_id: "ca-pass-runtime".to_string(),
                launch_label: "ca-pass-v1".to_string(),
                methods: vec!["relay_blob".to_string()],
            }],
            runtimes: vec![pack::RuntimeArtifact {
                id: "ca-pass-runtime".to_string(),
                content_id: "runtime-ca-pass".to_string(),
                kind: "bounded_process".to_string(),
                launch_labels: vec!["ca-pass-v1".to_string()],
                platforms: vec![platform.clone()],
                capabilities: vec![operation::CapabilityClass::ProcessRead],
                timeout_seconds: 30,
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
                identity: pack::content_identity(b"acme-ca-plane-admission"),
                required_evidence: Vec::new(),
                allowed_licenses: vec![PACK_LICENSE.to_string()],
                allowed_capabilities: vec![operation::CapabilityClass::ProcessRead],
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

        let candidate = pack::shell::load(&pack_root).expect("load candidate");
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
        let target = BTreeMap::from([(
            operation::runtime::REPOSITORY_ROOT_TARGET.to_string(),
            serde_json::json!(canonical_repo.to_string_lossy().into_owned()),
        )]);
        let instances = operation::InstanceFile {
            schema: operation::model::INSTANCE_SCHEMA.to_string(),
            instances: vec![operation::OperationInstance {
                id: "ca-pass-instance".to_string(),
                display_alias: "CA pass instance".to_string(),
                type_id: op_type.id.clone(),
                type_revision: op_type.revision.clone(),
                target,
                tags: BTreeMap::new(),
                method_defaults: BTreeMap::new(),
                credentials: BTreeMap::new(),
            }],
        };
        let instances_path = root.path().join("instances.ncl");
        std::fs::write(&instances_path, nickel(&instances)).expect("write instances");

        Self {
            root,
            ca_store_dir,
            repository_root,
            data_dir,
            config_path,
        }
    }

    fn lattice_cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lattice"));
        cmd.arg("--config").arg(&self.config_path);
        cmd
    }

    fn write_two_node_ca_workflow(&self, name: &str, input_blob: &BaoBlobRef, output_blob: &BaoBlobRef) -> PathBuf {
        let workflow_path = self.root.path().join(format!("{name}.ncl"));
        let input_blob_ncl = nickel(input_blob);
        let output_blob_ncl = nickel(output_blob);
        let source = format!(
            r#"{{
  meta = {{
    name = "{name}",
    description = "Two-node zero-shell operation-pack DAG passing 2 MiB BaoBlobRef pointers",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "stage1-produce-blob-ref",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{{ id = 101, label = "result", type_tag = "json" }}],
    }},
    {{
      id = 2,
      label = "stage2-consume-blob-ref",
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
        instance_id = "ca-pass-instance",
        method = "relay_blob",
        arguments = {{
          stage = "stage1",
          input_blob = {input_blob_ncl},
          next_blob = {output_blob_ncl},
        }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
        ca_store_path = "ca-store",
      }},
    }},
    {{
      node_id = 2,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "ca-pass-instance",
        method = "relay_blob",
        arguments = {{
          stage = "stage2",
        }},
        input_bindings = {{
          input_blob = {{
            source_node_id = 1,
            source_port = "result",
            json_pointer = "/output_blob",
          }},
        }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
        ca_store_path = "ca-store",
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
fn ca_bao_16k_v1_empty_hash_and_inclusion_proof_tamper_detection() {
    let empty_root = compute_canonical_bao_root_hex(&[]);
    assert_eq!(
        empty_root, "ccc8dd32f79bc0ea599f7c9dc4f656946dc152b6fdd1dbbf6e0e0ccbe05e9dfa",
        "empty blob must match canonical ca-bao.16k.v1 root"
    );
    let empty_ref = build_bao_blob_ref(&[], BaoBlobRefMetadata::default()).expect("empty blob ref");
    assert_eq!(empty_ref.bao_root_blake3, EMPTY_BAO_ROOT_BLAKE3);
    assert_eq!(empty_ref.content_blake3, EMPTY_CONTENT_BLAKE3);
    assert_eq!(empty_ref.chunk_bytes, 16_384);

    // 11 chunks (~176 KiB): exercises odd-node promotion across multiple tree levels.
    let payload: Vec<u8> = (0..(11 * BAO_CHUNK_BYTES - 777)).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
    let dir = tempfile::tempdir().expect("tempdir");
    let store = LatticeCaBaoStore::open_or_create(dir.path().join("ca")).expect("store");
    let blob_ref = store.put_bytes(&payload).expect("put payload");

    for chunk_index in [0usize, 5, 9, 10] {
        let proof = build_inclusion_proof_from_bytes(&payload, chunk_index).expect("build proof");
        assert_eq!(proof.bao_root_blake3, blob_ref.bao_root_blake3);
        assert!(proof.siblings.len() <= 4, "proof must be O(log N), got {}", proof.siblings.len());

        let (stored_chunk, stored_proof) = store
            .read_verified_chunk(&blob_ref.bao_root_blake3, chunk_index as u64)
            .expect("read verified chunk");
        assert_eq!(stored_proof, proof);
        verify_inclusion_proof(&proof, &stored_chunk).expect("valid inclusion proof must pass");

        // 1-bit slice tamper MUST fail.
        let mut tampered_slice = stored_chunk.clone();
        let mid = tampered_slice.len() / 2;
        tampered_slice[mid] ^= 0x80;
        let err = verify_inclusion_proof(&proof, &tampered_slice).expect_err("1-bit slice tamper must fail");
        assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");

        // 1-bit sibling tamper MUST fail.
        let mut tampered_proof = proof.clone();
        let orig = tampered_proof.siblings[0].sibling_hash_blake3.clone();
        let mutated = if let Some(rest) = orig.strip_prefix('a') {
            format!("b{rest}")
        } else {
            format!("a{}", &orig[1..])
        };
        tampered_proof.siblings[0].sibling_hash_blake3 = mutated;
        let err = verify_inclusion_proof(&tampered_proof, &stored_chunk).expect_err("1-bit sibling tamper must fail");
        assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");
    }
}

#[test]
fn two_node_operation_pack_workflow_passes_two_mib_payload_via_bao_blob_ref() {
    let fixture = CaWorkflowFixture::build();
    let store = LatticeCaBaoStore::open_existing(&fixture.ca_store_dir).expect("open ca store");

    // 2 MiB input and 2 MiB output payloads (well above the 65 KiB / 131 KiB stdin cap!).
    let two_mib_in: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| ((i * 73 + 5) & 0xff) as u8).collect();
    let two_mib_out: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| ((i * 29 + 99) & 0xff) as u8).collect();

    let input_ref = store.put_bytes(&two_mib_in).expect("put 2 MiB input");
    let output_ref = store.put_bytes(&two_mib_out).expect("put 2 MiB output");
    let serialized_ref_len = serde_json::to_string(&input_ref).expect("json").len();
    assert!(serialized_ref_len < 512, "BaoBlobRef pointer must stay tiny, got {serialized_ref_len} bytes");
    assert_eq!(input_ref.total_bytes, 2 * 1024 * 1024);
    assert_eq!(output_ref.total_bytes, 2 * 1024 * 1024);

    let wf_name = "ca-2mib-dag";
    let wf_path = fixture.write_two_node_ca_workflow(wf_name, &input_ref, &output_ref);
    let import_out = fixture.lattice_cmd().arg("import").arg(&wf_path).output().expect("import workflow");
    assert!(
        import_out.status.success(),
        "lattice import failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr),
    );
    let output = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", wf_name])
        .output()
        .expect("run lattice workflow");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "2-node 2 MiB CA workflow must succeed:\nstdout={stdout}\nstderr={stderr}");

    let run_json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("parse run json");
    assert_eq!(run_json["failures"], serde_json::json!(0), "run summary: {run_json}");
    assert_eq!(run_json["node_count"], serde_json::json!(2), "run summary: {run_json}");
    let run_id = run_json["run_id"].as_u64().expect("run_id");

    let run_store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open run store");
    let detail = run_store
        .load_run_details(lattice::engine::RunId(run_id))
        .expect("load run details")
        .expect("run details present");
    assert_eq!(detail.nodes.len(), 2);
    for step in &detail.nodes {
        assert_eq!(step.status, lattice::store::RunNodeDetailStatus::Completed);
    }
    let stage2 = detail.nodes.iter().find(|s| s.node_label == "stage2-consume-blob-ref").expect("stage2");
    let stage2_text: String = stage2.outputs.iter().map(|o| o.text.as_str()).collect::<Vec<_>>().join("\n");
    let stage2_json: serde_json::Value = serde_json::from_str(&stage2_text).expect("stage2 output json");
    let stdin_bytes = stage2_json["stdin_bytes"].as_u64().expect("stdin_bytes");
    assert!(
        stdin_bytes < 4_096,
        "2 MiB blob must cross node edge via tiny BaoBlobRef without stdin bloat, got {stdin_bytes} bytes"
    );
    assert_eq!(stage2_json["verified_uri"], serde_json::json!(format!("ca://{}", output_ref.bao_root_blake3)));

    let audit_log = std::fs::read_to_string(fixture.repository_root.join("spawn-audit.log")).expect("spawn log");
    let spawn_lines: Vec<&str> = audit_log.lines().collect();
    assert_eq!(spawn_lines.len(), 2, "both OperationPack nodes should execute once, log={audit_log:?}");

    // Verify full 2 MiB roundtrip back out of the store.
    let recovered = store.read_verified_bytes(&output_ref.bao_root_blake3, 4 * 1024 * 1024).expect("read 2 MiB");
    assert_eq!(recovered.len(), two_mib_out.len());
    assert_eq!(recovered, two_mib_out);
}

#[test]
fn one_bit_disk_corruption_in_ca_store_fails_closed_before_spawning_process() {
    let fixture = CaWorkflowFixture::build();
    let store = LatticeCaBaoStore::open_existing(&fixture.ca_store_dir).expect("open ca store");

    let two_mib_in: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| ((i * 41 + 3) & 0xff) as u8).collect();
    let two_mib_out: Vec<u8> = (0..(2 * 1024 * 1024)).map(|i| ((i * 53 + 11) & 0xff) as u8).collect();
    let input_ref = store.put_bytes(&two_mib_in).expect("put 2 MiB input");
    let output_ref = store.put_bytes(&two_mib_out).expect("put 2 MiB output");

    // Flip 1 bit in chunk #64 of the input blob on disk while preserving 0600 mode.
    let manifest = store.read_manifest(&input_ref.bao_root_blake3).expect("read manifest");
    let target_chunk_hash = &manifest.chunk_content_hashes[64];
    let chunk_path = store.chunk_file_path(target_chunk_hash).expect("chunk path");
    let mut chunk_bytes = std::fs::read(&chunk_path).expect("read chunk");
    chunk_bytes[123] ^= 0x01;
    std::fs::write(&chunk_path, &chunk_bytes).expect("write corrupted chunk");
    std::fs::set_permissions(&chunk_path, std::fs::Permissions::from_mode(0o600)).expect("restore 0600");

    let wf_name = "ca-corrupt-input";
    let wf_path = fixture.write_two_node_ca_workflow(wf_name, &input_ref, &output_ref);
    let import_out = fixture.lattice_cmd().arg("import").arg(&wf_path).output().expect("import workflow");
    assert!(
        import_out.status.success(),
        "lattice import should succeed before runtime CA check:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&import_out.stdout),
        String::from_utf8_lossy(&import_out.stderr),
    );
    let output = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", wf_name])
        .output()
        .expect("run lattice workflow");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "corrupted input blob must fail closed:\nstdout={stdout}\nstderr={stderr}");

    let run_store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open run store");
    let detail = run_store
        .load_run_details(lattice::engine::RunId(0))
        .expect("load run details")
        .expect("run details present");
    let stage1 = detail.nodes.iter().find(|s| s.node_label == "stage1-produce-blob-ref").expect("stage1");
    assert_eq!(stage1.status, lattice::store::RunNodeDetailStatus::Failed);
    let err_msg = stage1.error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("input CA verification failed before dispatch"),
        "expected pre-dispatch CA verification failure diagnostic, got: {err_msg:?} (stderr={stderr})"
    );

    let spawn_log_path = fixture.repository_root.join("spawn-audit.log");
    assert!(!spawn_log_path.exists(), "bounded process must NEVER be spawned when input CA verification fails!");
    drop(run_store);

    // LAT-BAO-H3: Pre-dispatch CA input failure must fail BEFORE dispatch.authorize(), burning
    // ZERO effect authorizations and persisting ZERO ObservedFailure outcomes.
    {
        use redb::ReadableDatabase as _;
        use redb::ReadableTable as _;
        let db = redb::Database::open(lattice::config::store_path(&fixture.data_dir)).expect("open redb");
        let txn = db.begin_read().expect("begin read");
        let attempts_table: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("effect_attempts_v1");
        if let Ok(table) = txn.open_table(attempts_table) {
            assert_eq!(
                table.iter().expect("iter attempts").count(),
                0,
                "LAT-BAO-H3: pre-dispatch CA input failure must burn ZERO effect authorizations"
            );
        }
        let outcomes_table: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("effect_outcomes_v1");
        if let Ok(table) = txn.open_table(outcomes_table) {
            assert_eq!(
                table.iter().expect("iter outcomes").count(),
                0,
                "LAT-BAO-H3: pre-dispatch CA input failure must not persist any effect outcome"
            );
        }
    }
}

#[test]
fn cross_machine_ca_step_cache_delta_bundle_and_poison_rejection() {
    let dir_a = tempfile::tempdir().expect("node a dir");
    let dir_b = tempfile::tempdir().expect("node b dir");
    let store_a = LatticeCaBaoStore::open_or_create(dir_a.path().join("ca")).expect("store a");
    let store_b = LatticeCaBaoStore::open_or_create(dir_b.path().join("ca")).expect("store b");
    let cache_a = CaStepCache::new(store_a.clone());
    let cache_b = CaStepCache::new(store_b.clone());
    let signing_key = test_signing_key(7);
    let trusted_pubkeys = vec![signing_key.public_key_hex()];

    // Build an 8-chunk (128 KiB) artifact where chunks 0..2 are already present on Node B.
    let mut artifact = vec![0u8; 8 * BAO_CHUNK_BYTES];
    for (idx, chunk) in artifact.chunks_mut(BAO_CHUNK_BYTES).enumerate() {
        for (offset, byte) in chunk.iter_mut().enumerate() {
            *byte = ((idx * 17 + offset * 31 + 7) & 0xff) as u8;
        }
    }
    // Pre-populate Node B with the first 2 chunks via an earlier shared blob.
    let shared_prefix = &artifact[..(2 * BAO_CHUNK_BYTES)];
    let _ = store_b.put_bytes(shared_prefix).expect("seed shared chunks on node B");
    let node_b_have: BTreeSet<String> = store_b.list_chunk_hashes().expect("list node B chunks");
    assert_eq!(node_b_have.len(), 2);

    // Node A stores the full artifact and records the step output.
    let artifact_ref = store_a.put_bytes(&artifact).expect("put artifact on node A");
    let input_blob_ref = store_a.put_bytes(b"deterministic input payload").expect("put input");
    let key_input = CaStepKeyInput {
        pack_identity: "b3:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        catalog_identity: "b3:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        type_id: "acme.transform".to_string(),
        type_revision: "b3:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
        method: "compute_summary".to_string(),
        arguments_identity: "b3:4444444444444444444444444444444444444444444444444444444444444444".to_string(),
        input_bao_roots: vec![input_blob_ref.bao_root_blake3],
    };
    let expected_output = serde_json::json!({
        "status": "ok",
        "rows_processed": 4096,
        "artifact": artifact_ref,
    });
    let entry_a = cache_a
        .record_step_output(&key_input, &expected_output, vec![artifact_ref.bao_root_blake3.clone()], 1_767_000_000)
        .expect("record step on node A");

    // Node A exports a delta bundle containing ONLY chunks missing from Node B.
    let bundle = cache_a
        .export_cache_bundle(std::slice::from_ref(&entry_a.step_key), &node_b_have, &signing_key)
        .expect("export delta bundle");
    // 8 artifact chunks - 2 already on Node B + 1 output JSON chunk = 7 chunks exported!
    assert_eq!(bundle.chunks.len(), 7, "delta export must omit the 2 chunks Node B already has");
    assert_eq!(bundle.manifests.len(), 2);
    assert_eq!(bundle.entries.len(), 1);

    // Attack 1: 1-bit poisoned chunk inside the remote bundle MUST fail closed with ZERO pollution!
    let mut poisoned = bundle.clone();
    let (poison_key, poison_b64) = {
        let (k, v) = poisoned.chunks.iter().next().expect("chunk");
        (k.clone(), v.clone())
    };
    let mut raw = base64::engine::general_purpose::STANDARD.decode(&poison_b64).expect("decode");
    raw[0] ^= 0x01;
    poisoned.chunks.insert(poison_key.clone(), base64::engine::general_purpose::STANDARD.encode(&raw));
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut poisoned, &signing_key).expect("re-sign poisoned bundle");
    let err = cache_b
        .import_verified_cache_bundle(&poisoned, &trusted_pubkeys)
        .expect_err("1-bit poisoned chunk must be rejected fail-closed");
    assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");
    assert!(
        cache_b.get_verified_entry(&entry_a.step_key).expect("lookup").is_none(),
        "rejected poisoned bundle must not write step cache entry to Node B"
    );
    assert_eq!(
        store_b.list_chunk_hashes().expect("chunks after poison").len(),
        2,
        "rejected poisoned bundle must not pollute Node B's chunk pool"
    );

    // Attack 2: re-keyed poisoned chunk (content hash matches tampered bytes, but leaf/Merkle root does
    // not).
    let mut rekeyed_poison = bundle.clone();
    let tampered_content_key = blake3::hash(&raw).to_hex().to_string();
    rekeyed_poison.chunks.remove(&poison_key);
    rekeyed_poison
        .chunks
        .insert(tampered_content_key.clone(), base64::engine::general_purpose::STANDARD.encode(&raw));
    for manifest in rekeyed_poison.manifests.values_mut() {
        for hash in &mut manifest.chunk_content_hashes {
            if hash == &poison_key {
                *hash = tampered_content_key.clone();
            }
        }
    }
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut rekeyed_poison, &signing_key)
        .expect("re-sign rekeyed poisoned bundle");
    let err = cache_b
        .import_verified_cache_bundle(&rekeyed_poison, &trusted_pubkeys)
        .expect_err("re-keyed poisoned chunk must fail ca-bao.16k.v1 leaf/root verification");
    assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");
    assert_eq!(
        store_b.list_chunk_hashes().expect("chunks after rekeyed poison").len(),
        2,
        "re-keyed poisoned bundle must not pollute Node B's chunk pool"
    );

    // Attack 3: a self-consistent forged entry + new manifest/chunks cannot poison the cache
    // without a trusted producer signature (and empty trust anchors fail closed).
    let attacker_temp = tempfile::tempdir().expect("attacker tempdir");
    let attacker_store = LatticeCaBaoStore::open_or_create(attacker_temp.path().join("ca")).expect("attacker store");
    let attacker_output = attacker_store.put_bytes(br#"{"status":"forged"}"#).expect("attacker output");
    let attacker_manifest = attacker_store.read_manifest(&attacker_output.bao_root_blake3).expect("attacker manifest");
    let mut forged = bundle.clone();
    forged.entries[0].output_json_bao_root = attacker_output.bao_root_blake3.clone();
    for content_hash in &attacker_manifest.chunk_content_hashes {
        let chunk_path = attacker_store.chunk_file_path(content_hash).expect("attacker chunk path");
        let chunk_bytes = std::fs::read(&chunk_path).expect("attacker chunk");
        forged
            .chunks
            .insert(content_hash.clone(), base64::engine::general_purpose::STANDARD.encode(&chunk_bytes));
    }
    forged.manifests.insert(attacker_output.bao_root_blake3.clone(), attacker_manifest);
    let err = cache_b
        .import_verified_cache_bundle(&forged, &trusted_pubkeys)
        .expect_err("unsigned forged self-consistent bundle must be rejected");
    assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");
    let attacker_key = test_signing_key(9);
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut forged, &attacker_key)
        .expect("attacker signs forged bundle");
    let err = cache_b
        .import_verified_cache_bundle(&forged, &trusted_pubkeys)
        .expect_err("untrusted signer forged bundle must be rejected");
    assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");
    assert!(
        cache_b.get_verified_entry(&entry_a.step_key).expect("lookup").is_none(),
        "forged bundle must not write any step cache entry"
    );
    assert_eq!(
        store_b.list_chunk_hashes().expect("chunks after forgery").len(),
        2,
        "forged bundle must not pollute the chunk pool"
    );
    let err = cache_b
        .import_verified_cache_bundle(&bundle, &[])
        .expect_err("empty trusted public key allowlist must fail closed");
    assert!(matches!(err, CaPlaneError::VerificationFailed(_)), "unexpected error: {err:?}");

    // Valid delta bundle imports cleanly and gives Node B an instant verified hit (0 re-execution)!
    let report = cache_b.import_verified_cache_bundle(&bundle, &trusted_pubkeys).expect("import valid delta bundle");
    assert_eq!(report.entries_imported, 1);
    assert_eq!(report.manifests_imported, 2);
    assert_eq!(report.chunks_imported, 7);

    let (hit_entry, hit_json) = cache_b
        .get_verified_output_json(&entry_a.step_key, 1024 * 1024)
        .expect("verified hit")
        .expect("cache hit must exist on node B");
    assert_eq!(hit_entry, entry_a);
    assert_eq!(hit_json, expected_output);

    let verified_artifact = store_b
        .read_verified_bytes(&artifact_ref.bao_root_blake3, 1024 * 1024)
        .expect("read verified artifact");
    assert_eq!(verified_artifact, artifact);
}

#[test]
fn ca_store_path_affects_cache_key_and_rejects_relative_without_workflow_root() {
    let base_pack = pack::OperationPackNodeConfig {
        pack_path: "/tmp/pack".to_string(),
        lock_path: "/tmp/pack.lock.json".to_string(),
        instances_path: "/tmp/instances.ncl".to_string(),
        instance_id: "acme-ro".to_string(),
        method: "inspect_state".to_string(),
        arguments: serde_json::json!({ "query": "seed" }),
        input_bindings: BTreeMap::new(),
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
    let hash_none = node_execution_cache_key(NodeId(1), &NodeConfig::operation_pack(base_pack.clone()), &inputs);
    let mut with_ca = base_pack.clone();
    with_ca.ca_store_path = Some("/tmp/ca-store-a".to_string());
    let hash_a = node_execution_cache_key(NodeId(1), &NodeConfig::operation_pack(with_ca.clone()), &inputs);
    with_ca.ca_store_path = Some("/tmp/ca-store-b".to_string());
    let hash_b = node_execution_cache_key(NodeId(1), &NodeConfig::operation_pack(with_ca), &inputs);
    assert_ne!(hash_none, hash_a, "setting ca_store_path must change node cache key");
    assert_ne!(hash_a, hash_b, "distinct ca_store_path values must produce distinct cache keys");

    // Relative ca_store_path must be rejected when admitting without a workflow file root.
    let mut rel_wf = Workflow::new("relative-ca-store-no-root", WorkflowTimestamp::epoch());
    let n1 = rel_wf.graph.add_node("ca-pack", &[], &[PortSpec::new("result", "json")]);
    let mut rel_cfg = base_pack;
    rel_cfg.ca_store_path = Some("ca-store".to_string());
    rel_wf.set_node_config(n1, NodeConfig::operation_pack(rel_cfg));
    let portable = workflow_to_portable(&rel_wf);
    assert!(
        lattice::workflow_format::portable_to_workflow(portable).is_err(),
        "relative ca_store_path must be rejected without a workflow file root"
    );
}

#[test]
fn forged_output_bao_blob_ref_fails_post_dispatch_and_store_refuses_symlinks_and_broad_perms() {
    // 1. Store refuses symlinked root and over-broad permissions (0755 dir, 0644 chunk).
    let tmp = tempfile::tempdir().expect("tempdir");
    let real_store = tmp.path().join("real-ca");
    let store = LatticeCaBaoStore::open_or_create(&real_store).expect("create store");
    let blob_ref = store.put_bytes(b"permission and symlink check").expect("put");
    let link_store = tmp.path().join("link-ca");
    std::os::unix::fs::symlink(&real_store, &link_store).expect("symlink");
    assert!(
        matches!(LatticeCaBaoStore::open_existing(&link_store), Err(CaPlaneError::UnsafePath(_))),
        "symlinked CA store root must be refused"
    );
    let manifest = store.read_manifest(&blob_ref.bao_root_blake3).expect("manifest");
    let chunk_path = store.chunk_file_path(&manifest.chunk_content_hashes[0]).expect("chunk path");
    std::fs::set_permissions(&chunk_path, std::fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    assert!(
        matches!(store.verify_ref(&blob_ref), Err(CaPlaneError::UnsafePath(_))),
        "group/world-readable 0644 chunk must be refused fail-closed"
    );

    // 2. Live node with valid input that emits a forged ca:// output URI fails closed POST-dispatch.
    let fixture = CaWorkflowFixture::build();
    let live_store = LatticeCaBaoStore::open_existing(&fixture.ca_store_dir).expect("open store");
    let valid_input = live_store.put_bytes(b"valid input blob").expect("put valid input");
    let input_ncl = nickel(&valid_input);
    let wf_name = "ca-forged-output";
    let wf_path = fixture.root.path().join(format!("{wf_name}.ncl"));
    let source = format!(
        r#"{{
  meta = {{
    name = "{wf_name}",
    description = "Single-node workflow emitting forged ca:// URI",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "forge-output-node",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [{{ id = 101, label = "result", type_tag = "json" }}],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 1,
      kind = "operation_pack",
      operation_pack = {{
        pack_path = "pack",
        lock_path = "pack.lock.json",
        instances_path = "instances.ncl",
        instance_id = "ca-pass-instance",
        method = "relay_blob",
        arguments = {{
          stage = "forge_output",
          input_blob = {input_ncl},
        }},
        allow_licenses = ["Apache-2.0"],
        confirm_trust_local = true,
        confirm_read_only = true,
        side_effect = "read_only",
        sequence = 1,
        ca_store_path = "ca-store",
      }},
    }},
  ],
  triggers = [],
}}
"#
    );
    std::fs::write(&wf_path, source).expect("write forged output wf");
    let import_out = fixture.lattice_cmd().arg("import").arg(&wf_path).output().expect("import");
    assert!(import_out.status.success(), "import should succeed");
    let run_out = fixture
        .lattice_cmd()
        .args(["run", "--allow-local-effects", "--output", "json", wf_name])
        .output()
        .expect("run");
    assert!(!run_out.status.success(), "forged output ca:// URI must fail closed post-dispatch");
    assert!(
        fixture.repository_root.join("spawn-audit.log").exists(),
        "valid input should have passed pre-dispatch verification and spawned the node"
    );
    let run_store = Store::new(lattice::config::store_path(&fixture.data_dir)).expect("open run store");
    let detail = run_store
        .load_run_details(lattice::engine::RunId(0))
        .expect("load run details")
        .expect("run details present");
    let node = detail.nodes.iter().find(|s| s.node_label == "forge-output-node").expect("node");
    let err_msg = node.error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("output CA verification failed"),
        "expected post-dispatch output CA verification failure, got: {err_msg:?}"
    );
    drop(run_store);

    // LAT-BAO-H3: Post-dispatch ReadOnly CA output verification failure must record
    // OutcomeState::UnknownAfterDispatch and NEVER ObservedFailure.
    {
        use redb::ReadableDatabase as _;
        use redb::ReadableTable as _;
        let db = redb::Database::open(lattice::config::store_path(&fixture.data_dir)).expect("open redb");
        let txn = db.begin_read().expect("begin read");
        let outcomes_table: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("effect_outcomes_v1");
        let table = txn.open_table(outcomes_table).expect("open effect_outcomes_v1");
        let mut saw_unknown_after_dispatch = false;
        let mut saw_observed_failure = false;
        for entry in table.iter().expect("iter outcomes") {
            let (_, value) = entry.expect("entry");
            let event: lattice::engine::effect::authority::AuthorizationOutcomeEvent =
                serde_json::from_slice(value.value()).expect("decode outcome event");
            match event.state {
                lattice::engine::effect::authority::OutcomeState::UnknownAfterDispatch => {
                    saw_unknown_after_dispatch = true;
                }
                lattice::engine::effect::authority::OutcomeState::ObservedFailure => {
                    saw_observed_failure = true;
                }
                _ => {}
            }
        }
        assert!(
            saw_unknown_after_dispatch,
            "LAT-BAO-H3: post-dispatch ReadOnly CA output failure must persist OutcomeState::UnknownAfterDispatch"
        );
        assert!(
            !saw_observed_failure,
            "LAT-BAO-H3: post-dispatch ReadOnly CA output failure must NEVER persist OutcomeState::ObservedFailure"
        );
    }
}

#[test]
fn checkpoint_resume_rejects_corrupted_ca_output_blob() {
    let fixture = CaWorkflowFixture::build();
    let store = LatticeCaBaoStore::open_existing(&fixture.ca_store_dir).expect("open ca store");
    let input_ref = store.put_bytes(b"checkpoint resume input").expect("put input");
    let output_ref = store.put_bytes(b"checkpoint resume output payload").expect("put output");
    let wf_name = "ca-resume-corrupt";
    let wf_path = fixture.write_two_node_ca_workflow(wf_name, &input_ref, &output_ref);
    let import = fixture.lattice_cmd().arg("import").arg(&wf_path).output().expect("import");
    assert!(import.status.success(), "import failed: {}", String::from_utf8_lossy(&import.stderr));
    let run = fixture
        .lattice_cmd()
        .args(["run", wf_name, "--allow-local-effects", "--output", "json"])
        .output()
        .expect("run");
    assert!(run.status.success(), "run failed: {}", String::from_utf8_lossy(&run.stderr));
    let run_json: serde_json::Value = serde_json::from_slice(&run.stdout).expect("run json");
    let run_id = run_json["run_id"].as_u64().expect("run_id");

    let manifest = store.read_manifest(&output_ref.bao_root_blake3).expect("manifest");
    let chunk_path = store.chunk_file_path(&manifest.chunk_content_hashes[0]).expect("chunk path");
    let mut bytes = std::fs::read(&chunk_path).expect("read chunk");
    bytes[0] ^= 0x40;
    std::fs::write(&chunk_path, &bytes).expect("write corrupted chunk");
    std::fs::set_permissions(&chunk_path, std::fs::Permissions::from_mode(0o600)).expect("restore 0600");

    let resume = fixture
        .lattice_cmd()
        .args([
            "run",
            wf_name,
            "--allow-local-effects",
            "--resume",
            &run_id.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("resume");
    assert!(!resume.status.success(), "resume must reject corrupted CA output blobs");
    let combined = format!("{}{}", String::from_utf8_lossy(&resume.stdout), String::from_utf8_lossy(&resume.stderr));
    assert!(
        combined.contains("CA verification failed"),
        "expected checkpoint CA verification diagnostic, got: {combined}"
    );
    let spawn_log = std::fs::read_to_string(fixture.repository_root.join("spawn-audit.log")).expect("spawn log");
    assert_eq!(spawn_log.lines().count(), 2, "corrupted checkpoint resume must not execute nodes");
}

#[test]
fn ca_step_cache_rejects_symlinked_or_broad_step_cache_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().expect("tempdir");
    let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
    let cache = CaStepCache::new(store.clone());
    let input = CaStepKeyInput {
        pack_identity: "b3:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        catalog_identity: "b3:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        type_id: "acme.transform".to_string(),
        type_revision: "b3:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
        method: "compute_summary".to_string(),
        arguments_identity: "b3:4444444444444444444444444444444444444444444444444444444444444444".to_string(),
        input_bao_roots: Vec::new(),
    };
    let entry = cache
        .record_step_output(&input, &serde_json::json!({"ok": true}), Vec::new(), 1_767_000_000)
        .expect("record output");
    let step_cache_dir = store.root().join("step_cache");
    assert!(cache.get_verified_entry(&entry.step_key).expect("lookup").is_some());

    std::fs::set_permissions(&step_cache_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod 0755");
    assert!(matches!(cache.get_verified_entry(&entry.step_key), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(LatticeCaBaoStore::open_existing(store.root()), Err(CaPlaneError::UnsafePath(_))));
    std::fs::set_permissions(&step_cache_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    let outside = tempfile::tempdir().expect("outside dir");
    let entry_name = format!("{}.json", entry.step_key);
    std::fs::copy(step_cache_dir.join(&entry_name), outside.path().join(&entry_name)).expect("copy entry");
    std::fs::remove_dir_all(&step_cache_dir).expect("remove step_cache");
    std::os::unix::fs::symlink(outside.path(), &step_cache_dir).expect("symlink step_cache");
    assert!(matches!(cache.get_verified_entry(&entry.step_key), Err(CaPlaneError::UnsafePath(_))));
    assert!(matches!(LatticeCaBaoStore::open_existing(store.root()), Err(CaPlaneError::UnsafePath(_))));
}

#[test]
fn signed_bundle_export_and_import_enforce_caps_and_reference_closure() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let store_a = LatticeCaBaoStore::open_or_create(dir_a.path().join("ca")).expect("store a");
    let store_b = LatticeCaBaoStore::open_or_create(dir_b.path().join("ca")).expect("store b");
    let cache_a = CaStepCache::new(store_a.clone());
    let cache_b = CaStepCache::new(store_b.clone());
    let signing_key = test_signing_key(13);
    let trusted = vec![signing_key.public_key_hex()];
    let input = CaStepKeyInput {
        pack_identity: "b3:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        catalog_identity: "b3:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        type_id: "acme.transform".to_string(),
        type_revision: "b3:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
        method: "compute_summary".to_string(),
        arguments_identity: "b3:4444444444444444444444444444444444444444444444444444444444444444".to_string(),
        input_bao_roots: Vec::new(),
    };
    let entry = cache_a
        .record_step_output(&input, &serde_json::json!({"value": 1}), Vec::new(), 1_767_000_000)
        .expect("record output");
    let manifest = store_a.read_manifest(&entry.output_json_bao_root).expect("manifest");
    let leaf_hash = manifest.chunk_hashes[0].clone();
    let content_hash = manifest.chunk_content_hashes[0].clone();
    let leaf_only_have = BTreeSet::from([leaf_hash]);
    let bundle = cache_a
        .export_cache_bundle(std::slice::from_ref(&entry.step_key), &leaf_only_have, &signing_key)
        .expect("export");
    assert!(
        bundle.chunks.contains_key(&content_hash),
        "manifest leaf hash in have_chunks must not suppress missing content chunk"
    );
    let duplicate_export =
        cache_a.export_cache_bundle(&[entry.step_key.clone(), entry.step_key.clone()], &BTreeSet::new(), &signing_key);
    assert!(matches!(duplicate_export, Err(CaPlaneError::InvalidBundle(_))));

    cache_b.import_verified_cache_bundle(&bundle, &trusted).expect("import valid signed bundle");
    let baseline_chunks = store_b.list_chunk_hashes().expect("chunks").len();

    let extra_bytes = b"unreferenced chunk bytes";
    let extra_hash = blake3::hash(extra_bytes).to_hex().to_string();
    let mut unreferenced_chunk = bundle.clone();
    unreferenced_chunk
        .chunks
        .insert(extra_hash.clone(), base64::engine::general_purpose::STANDARD.encode(extra_bytes));
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut unreferenced_chunk, &signing_key).expect("re-sign");
    assert!(matches!(
        cache_b.import_verified_cache_bundle(&unreferenced_chunk, &trusted),
        Err(CaPlaneError::InvalidBundle(_))
    ));
    assert_eq!(store_b.list_chunk_hashes().expect("chunks").len(), baseline_chunks);

    let extra_ref = store_a.put_bytes(b"unreferenced manifest data").expect("extra blob");
    let extra_manifest = store_a.read_manifest(&extra_ref.bao_root_blake3).expect("extra manifest");
    let mut unreferenced_manifest = bundle.clone();
    unreferenced_manifest.manifests.insert(extra_ref.bao_root_blake3.clone(), extra_manifest);
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut unreferenced_manifest, &signing_key).expect("re-sign");
    assert!(matches!(
        cache_b.import_verified_cache_bundle(&unreferenced_manifest, &trusted),
        Err(CaPlaneError::InvalidBundle(_))
    ));
    assert_eq!(store_b.list_chunk_hashes().expect("chunks").len(), baseline_chunks);

    let mut oversized_entry = bundle.clone();
    oversized_entry.entries[0].output_artifact_roots = vec!["0".repeat(64); MAX_STEP_ENTRY_BYTES / 64 + 1];
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut oversized_entry, &signing_key).expect("re-sign");
    assert!(matches!(
        cache_b.import_verified_cache_bundle(&oversized_entry, &trusted),
        Err(CaPlaneError::LimitExceeded(_))
    ));
    assert_eq!(store_b.list_chunk_hashes().expect("chunks").len(), baseline_chunks);

    let mut oversized_chunk = bundle.clone();
    oversized_chunk.chunks.insert(extra_hash, "A".repeat(22_000));
    lattice::operation_pack::ca_plane::sign_cache_bundle(&mut oversized_chunk, &signing_key).expect("re-sign");
    assert!(matches!(
        cache_b.import_verified_cache_bundle(&oversized_chunk, &trusted),
        Err(CaPlaneError::LimitExceeded(_))
    ));
    assert_eq!(store_b.list_chunk_hashes().expect("chunks").len(), baseline_chunks);
}

#[test]
fn authority_audit_includes_operation_pack_ca_store_root() {
    let mut workflow = Workflow::new("ca-authority-audit", WorkflowTimestamp::epoch());
    let cfg = pack::OperationPackNodeConfig {
        pack_path: "/tmp/pack".to_string(),
        lock_path: "/tmp/pack.lock.json".to_string(),
        instances_path: "/tmp/instances.ncl".to_string(),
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
        timeout_secs: Some(30),
        sequence: 1,
        ca_store_path: Some("/tmp/ca-store".to_string()),
    };
    let node = workflow.add_operation_pack_node("ca-node", cfg);
    let report = lattice::mcp_server::audit_workflow_authorities(&workflow, Some(&["shell".to_string()]));
    let summary = report.per_node.values().find(|summary| summary.node_id == node.0).expect("node summary");
    assert!(summary.allowed_roots.contains(&"/tmp/pack".to_string()));
    assert!(
        summary.allowed_roots.contains(&"/tmp/ca-store".to_string()),
        "ca_store_path must be reported in authority audit: {:?}",
        summary.allowed_roots
    );
}

#[test]
fn post_open_subdir_chmod_and_symlink_swap_fail_closed_across_reads_and_verifies() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store_root = temp.path().join("ca");
    let created = LatticeCaBaoStore::open_or_create(&store_root).expect("create store");
    let blob_ref = created.put_bytes(b"post-open subdir tamper payload").expect("put blob");

    // Open store while valid (0700 dirs, no symlinks).
    let store = LatticeCaBaoStore::open_existing(&store_root).expect("open existing");
    let doc = serde_json::json!({ "blob": blob_ref.clone() });
    assert_eq!(verify_json_ca_refs(&store, &doc).expect("valid before tamper"), 1);

    // 1. Mutating manifests/ mode to 0755 AFTER open_existing must fail closed in read_manifest &
    //    verify_json_ca_refs.
    let manifests_dir = store_root.join("manifests");
    std::fs::set_permissions(&manifests_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod 0755 manifests");
    assert!(
        matches!(store.read_manifest(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open chmod 0755 on manifests/ must fail closed in read_manifest"
    );
    assert!(
        matches!(verify_json_ca_refs(&store, &doc), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open chmod 0755 on manifests/ must fail closed in verify_json_ca_refs"
    );
    std::fs::set_permissions(&manifests_dir, std::fs::Permissions::from_mode(0o700)).expect("restore 0700 manifests");

    // 2. Swapping manifests/ with a symlink to an external copy AFTER open_existing must fail closed.
    let external_manifests = temp.path().join("external-manifests");
    std::fs::create_dir(&external_manifests).expect("create external manifests dir");
    std::fs::set_permissions(&external_manifests, std::fs::Permissions::from_mode(0o700)).expect("chmod 0700 ext");
    let manifest_name = format!("{}.json", blob_ref.bao_root_blake3);
    std::fs::copy(manifests_dir.join(&manifest_name), external_manifests.join(&manifest_name)).expect("copy manifest");
    std::fs::set_permissions(external_manifests.join(&manifest_name), std::fs::Permissions::from_mode(0o600))
        .expect("chmod 0600 copied manifest");
    std::fs::remove_dir_all(&manifests_dir).expect("remove original manifests");
    std::os::unix::fs::symlink(&external_manifests, &manifests_dir).expect("symlink manifests");
    assert!(
        matches!(store.read_manifest(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open symlink swap on manifests/ must fail closed in read_manifest"
    );
    assert!(
        matches!(verify_json_ca_refs(&store, &doc), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open symlink swap on manifests/ must fail closed in verify_json_ca_refs"
    );

    // Restore real manifests/ dir and test chunks/ post-open chmod + symlink swap too.
    std::fs::remove_file(&manifests_dir).expect("remove manifests symlink");
    std::fs::rename(&external_manifests, &manifests_dir).expect("restore real manifests dir");
    assert_eq!(verify_json_ca_refs(&store, &doc).expect("valid after restore"), 1);

    let chunks_dir = store_root.join("chunks");
    std::fs::set_permissions(&chunks_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod 0755 chunks");
    assert!(
        matches!(store.verify_ref(&blob_ref), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open chmod 0755 on chunks/ must fail closed in verify_ref"
    );
    std::fs::set_permissions(&chunks_dir, std::fs::Permissions::from_mode(0o700)).expect("restore 0700 chunks");

    let external_chunks = temp.path().join("external-chunks");
    std::fs::rename(&chunks_dir, &external_chunks).expect("move chunks out");
    std::os::unix::fs::symlink(&external_chunks, &chunks_dir).expect("symlink chunks");
    assert!(
        matches!(store.verify_ref(&blob_ref), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open symlink swap on chunks/ must fail closed in verify_ref"
    );
    assert!(
        matches!(verify_json_ca_refs(&store, &doc), Err(CaPlaneError::UnsafePath(_))),
        "LAT-BAO-H2: post-open symlink swap on chunks/ must fail closed in verify_json_ca_refs"
    );
}

#[test]
fn shift_left_ca_plane_security_invariants_guardrail() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store_a = LatticeCaBaoStore::open_or_create(temp.path().join("ca-a")).expect("store a");
    let store_b = LatticeCaBaoStore::open_or_create(temp.path().join("ca-b")).expect("store b");
    let cache_a = CaStepCache::new(store_a.clone());
    let cache_b = CaStepCache::new(store_b.clone());
    let signing_key = test_signing_key(29);
    let trusted = vec![signing_key.public_key_hex()];

    // 1. LAT-BAO-M1: Case-insensitive CA:// / Ca:// / cA:// smuggling must fail closed.
    let valid_blob = store_a.put_bytes(b"smuggling check payload").expect("put valid blob");
    for smuggled in [
        format!("CA://{}", valid_blob.bao_root_blake3),
        format!("Ca://{}", valid_blob.bao_root_blake3),
        format!("cA://{}", valid_blob.bao_root_blake3),
        "CA://not-hex".to_string(),
    ] {
        let doc = serde_json::json!({ "uri": smuggled });
        assert!(
            matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidCaUri(_))),
            "LAT-BAO-M1: non-lowercase ca:// URI scheme smuggling must fail closed"
        );
        assert!(
            matches!(verify_json_ca_refs(&store_a, &doc), Err(CaPlaneError::InvalidCaUri(_))),
            "LAT-BAO-M1: verify_json_ca_refs must reject non-lowercase ca:// smuggling"
        );
    }

    // 2. LAT-BAO-M1: Partial {"bao_root_blake3": ...} objects must be rejected without
    // false-positiving on valid CaBlobManifest or EvidenceBaoManifest objects.
    let partial_only_root = serde_json::json!({ "bao_root_blake3": valid_blob.bao_root_blake3 });
    assert!(
        matches!(extract_ca_refs(&partial_only_root), Err(CaPlaneError::InvalidBlobRef(_))),
        "LAT-BAO-M1: partial bao_root_blake3 object must fail closed"
    );
    let partial_fake_schema = serde_json::json!({
        "schema": "fake.schema.v1",
        "bao_root_blake3": valid_blob.bao_root_blake3,
    });
    assert!(
        matches!(extract_ca_refs(&partial_fake_schema), Err(CaPlaneError::InvalidBlobRef(_))),
        "LAT-BAO-M1: fake schema field must not bypass partial bao_root_blake3 rejection"
    );

    let valid_ca_manifest = store_a.read_manifest(&valid_blob.bao_root_blake3).expect("read manifest");
    let ca_manifest_doc = serde_json::json!({ "manifest": valid_ca_manifest });
    assert_eq!(extract_ca_refs(&ca_manifest_doc).expect("valid CaBlobManifest must not false-positive").len(), 0);

    let sample_bytes = b"evidence bao manifest sample payload";
    let valid_evidence_manifest = serde_json::json!({
        "evidence_manifest": {
            "total_bytes": sample_bytes.len() as u64,
            "chunk_bytes": u64::from(BAO_CHUNK_BYTES_U32),
            "content_blake3": blake3::hash(sample_bytes).to_hex().to_string(),
            "bao_root_blake3": compute_canonical_bao_root_hex(sample_bytes),
            "chunk_hashes": compute_bao_chunk_hashes(sample_bytes),
        }
    });
    assert_eq!(
        extract_ca_refs(&valid_evidence_manifest)
            .expect("valid EvidenceBaoManifest must not false-positive")
            .len(),
        0
    );
    let forged_evidence_manifest = serde_json::json!({
        "evidence_manifest": {
            "total_bytes": sample_bytes.len() as u64,
            "chunk_bytes": u64::from(BAO_CHUNK_BYTES_U32),
            "content_blake3": blake3::hash(sample_bytes).to_hex().to_string(),
            "bao_root_blake3": "0".repeat(64),
            "chunk_hashes": compute_bao_chunk_hashes(sample_bytes),
        }
    });
    assert!(
        matches!(extract_ca_refs(&forged_evidence_manifest), Err(CaPlaneError::InvalidBlobRef(_))),
        "LAT-BAO-M1: tampered EvidenceBaoManifest must fail closed"
    );

    // 3. LAT-BAO-L4: Upfront proof.siblings.len() > 64 cap in verify_inclusion_proof.
    let oversized_siblings = vec![
        BaoProofSibling {
            tree_level: 0,
            pair_index: 0,
            is_left_sibling: false,
            sibling_hash_blake3: "0".repeat(64),
        };
        MAX_INCLUSION_PROOF_SIBLINGS + 1
    ];
    let oversized_proof = BaoInclusionProof {
        bao_root_blake3: valid_blob.bao_root_blake3.clone(),
        total_bytes: valid_blob.total_bytes,
        chunk_count: 1,
        chunk_index: 0,
        siblings: oversized_siblings,
    };
    assert!(
        matches!(
            verify_inclusion_proof(&oversized_proof, b"smuggling check payload"),
            Err(CaPlaneError::InvalidProof(_))
        ),
        "LAT-BAO-L4: inclusion proof with > 64 siblings must fail closed upfront"
    );

    // 4. LAT-BAO-L1: Empty-blob manifest with mismatched content_blake3 must fail read_manifest.
    let empty_manifest_bad_content = CaBlobManifest {
        schema: CA_MANIFEST_SCHEMA.to_string(),
        bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
        content_blake3: "0".repeat(64),
        total_bytes: 0,
        chunk_bytes: BAO_CHUNK_BYTES_U32,
        chunk_hashes: Vec::new(),
        chunk_content_hashes: Vec::new(),
    };
    let empty_manifest_path = store_a.root().join("manifests").join(format!("{EMPTY_BAO_ROOT_BLAKE3}.json"));
    std::fs::write(&empty_manifest_path, serde_json::to_vec(&empty_manifest_bad_content).expect("json"))
        .expect("write bad empty manifest");
    std::fs::set_permissions(&empty_manifest_path, std::fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    assert!(
        matches!(store_a.read_manifest(EMPTY_BAO_ROOT_BLAKE3), Err(CaPlaneError::InvalidManifest(_))),
        "LAT-BAO-L1: empty manifest with content_blake3 != EMPTY_CONTENT_BLAKE3 must fail closed"
    );
    std::fs::remove_file(&empty_manifest_path).expect("cleanup bad empty manifest");

    // 5. LAT-BAO-M2: Stale PID temp file collision must not break atomic writes.
    let stale_payload = b"pid collision resilience payload";
    let expected_root = compute_canonical_bao_root_hex(stale_payload);
    let stale_tmp =
        store_a.root().join("manifests").join(format!(".tmp.{}.0.{expected_root}.json", std::process::id()));
    std::fs::write(&stale_tmp, b"stale temp file").expect("seed stale temp");
    std::fs::set_permissions(&stale_tmp, std::fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    let written_ref = store_a.put_bytes(stale_payload).expect("random temp file must bypass stale PID temp file");
    assert_eq!(written_ref.bao_root_blake3, expected_root);

    // 6. LAT-BAO-C1: Existing step_cache/<step_key>.json cannot be overwritten with a conflicting
    // root (both on bundle import and local put_entry), and output_json_bao_root is decoded as
    // JSON with all embedded ca:// / BaoBlobRef verified on import.
    let key_input = CaStepKeyInput {
        pack_identity: "b3:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        catalog_identity: "b3:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        type_id: "acme.guardrail".to_string(),
        type_revision: "b3:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
        method: "run".to_string(),
        arguments_identity: "b3:4444444444444444444444444444444444444444444444444444444444444444".to_string(),
        input_bao_roots: Vec::new(),
    };
    let original_entry = cache_a
        .record_step_output(&key_input, &serde_json::json!({ "ok": 1 }), Vec::new(), 1_767_000_000)
        .expect("record original entry");
    let valid_bundle = cache_a
        .export_cache_bundle(std::slice::from_ref(&original_entry.step_key), &BTreeSet::new(), &signing_key)
        .expect("export valid bundle");
    cache_b.import_verified_cache_bundle(&valid_bundle, &trusted).expect("initial import");
    // Re-importing identical roots is idempotent.
    cache_b.import_verified_cache_bundle(&valid_bundle, &trusted).expect("idempotent re-import");

    // Conflicting root from the SAME trusted signer must be refused fail-closed!
    let conflicting_store = LatticeCaBaoStore::open_or_create(temp.path().join("ca-conflict")).expect("conflict store");
    let conflicting_cache = CaStepCache::new(conflicting_store.clone());
    let conflicting_entry = conflicting_cache
        .record_step_output(&key_input, &serde_json::json!({ "ok": 2 }), Vec::new(), 1_767_000_001)
        .expect("record conflicting entry");
    assert_eq!(conflicting_entry.step_key, original_entry.step_key);
    assert_ne!(conflicting_entry.output_json_bao_root, original_entry.output_json_bao_root);
    let conflicting_bundle = conflicting_cache
        .export_cache_bundle(std::slice::from_ref(&conflicting_entry.step_key), &BTreeSet::new(), &signing_key)
        .expect("export conflicting bundle");
    let chunks_before = store_b.list_chunk_hashes().expect("chunks before conflict").len();
    assert!(
        matches!(
            cache_b.import_verified_cache_bundle(&conflicting_bundle, &trusted),
            Err(CaPlaneError::VerificationFailed(_))
        ),
        "LAT-BAO-C1: trusted bundle must not overwrite existing step_key with conflicting root"
    );
    assert_eq!(
        store_b.list_chunk_hashes().expect("chunks after conflict").len(),
        chunks_before,
        "conflicting bundle import must leave zero new chunks on disk"
    );
    assert_eq!(
        cache_b
            .get_verified_entry(&original_entry.step_key)
            .expect("read original")
            .expect("still present")
            .output_json_bao_root,
        original_entry.output_json_bao_root
    );

    // Local put_entry must also refuse conflicting root for existing step_key.
    let alt_local_blob = store_b.put_bytes(br#"{"ok":3}"#).expect("put alt json");
    let alt_local_entry = CaStepCacheEntry {
        step_key: original_entry.step_key.clone(),
        output_json_bao_root: alt_local_blob.bao_root_blake3,
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 1_767_000_002,
    };
    assert!(
        matches!(cache_b.put_entry(&alt_local_entry), Err(CaPlaneError::VerificationFailed(_))),
        "LAT-BAO-C1: local put_entry must refuse overwriting existing step_key with conflicting root"
    );

    // Bundle whose output_json_bao_root is non-JSON must fail closed on import with zero pollution.
    let store_c = LatticeCaBaoStore::open_or_create(temp.path().join("ca-c")).expect("store c");
    let cache_c = CaStepCache::new(store_c.clone());
    let non_json_ref = store_a.put_bytes(b"not valid json {{{").expect("put non-json");
    let non_json_manifest = store_a.read_manifest(&non_json_ref.bao_root_blake3).expect("non-json manifest");
    let non_json_chunk_hash = non_json_manifest.chunk_content_hashes[0].clone();
    let non_json_chunk_bytes =
        std::fs::read(store_a.chunk_file_path(&non_json_chunk_hash).expect("path")).expect("chunk");
    let mut non_json_bundle = valid_bundle.clone();
    non_json_bundle.entries[0].step_key = "a".repeat(64);
    non_json_bundle.entries[0].output_json_bao_root = non_json_ref.bao_root_blake3.clone();
    non_json_bundle.manifests.clear();
    non_json_bundle.manifests.insert(non_json_ref.bao_root_blake3.clone(), non_json_manifest);
    non_json_bundle.chunks.clear();
    non_json_bundle
        .chunks
        .insert(non_json_chunk_hash, base64::engine::general_purpose::STANDARD.encode(&non_json_chunk_bytes));
    sign_cache_bundle(&mut non_json_bundle, &signing_key).expect("sign non-json bundle");
    assert!(
        matches!(
            cache_c.import_verified_cache_bundle(&non_json_bundle, &trusted),
            Err(CaPlaneError::InvalidBundle(_))
        ),
        "LAT-BAO-C1: non-JSON output_json_bao_root must fail closed on import"
    );
    assert!(store_c.list_chunk_hashes().expect("chunks").is_empty());

    // Bundle whose output_json_bao_root embeds a missing ca:// URI must fail closed on import.
    let dangling_json = format!(r#"{{"dangling":"ca://{}"}}"#, "f".repeat(64));
    let dangling_ref = store_a.put_bytes(dangling_json.as_bytes()).expect("put dangling json");
    let dangling_manifest = store_a.read_manifest(&dangling_ref.bao_root_blake3).expect("dangling manifest");
    let dangling_chunk_hash = dangling_manifest.chunk_content_hashes[0].clone();
    let dangling_chunk_bytes =
        std::fs::read(store_a.chunk_file_path(&dangling_chunk_hash).expect("path")).expect("chunk");
    let mut dangling_bundle = valid_bundle;
    dangling_bundle.entries[0].step_key = "b".repeat(64);
    dangling_bundle.entries[0].output_json_bao_root = dangling_ref.bao_root_blake3.clone();
    dangling_bundle.manifests.clear();
    dangling_bundle.manifests.insert(dangling_ref.bao_root_blake3.clone(), dangling_manifest);
    dangling_bundle.chunks.clear();
    dangling_bundle
        .chunks
        .insert(dangling_chunk_hash, base64::engine::general_purpose::STANDARD.encode(&dangling_chunk_bytes));
    sign_cache_bundle(&mut dangling_bundle, &signing_key).expect("sign dangling bundle");
    assert!(
        matches!(cache_c.import_verified_cache_bundle(&dangling_bundle, &trusted), Err(CaPlaneError::NotFound(_))),
        "LAT-BAO-C1: output_json_bao_root embedding unverified ca:// URI must fail closed on import"
    );
    assert!(store_c.list_chunk_hashes().expect("chunks").is_empty());
}

#[test]
fn pass2_write_once_put_entry_and_concurrent_conflict_guardrail() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
    let cache = CaStepCache::new(store.clone());

    let out_a = store.put_bytes(br#"{"v":"alpha"}"#).expect("put a");
    let out_b = store.put_bytes(br#"{"v":"beta"}"#).expect("put b");
    let step_key = "a".repeat(64);

    let first = CaStepCacheEntry {
        step_key: step_key.clone(),
        output_json_bao_root: out_a.bao_root_blake3.clone(),
        output_artifact_roots: vec![out_a.bao_root_blake3.clone()],
        recorded_at_unix_secs: 1_767_100_000,
    };
    cache.put_entry(&first).expect("initial put_entry");

    // Re-putting identical roots with a different timestamp must be idempotent and MUST NOT
    // mutate recorded_at_unix_secs on disk.
    let same_roots_later = CaStepCacheEntry {
        recorded_at_unix_secs: 1_767_999_999,
        ..first.clone()
    };
    cache.put_entry(&same_roots_later).expect("idempotent put_entry");
    let stored = cache.get_verified_entry(&step_key).expect("read").expect("present");
    assert_eq!(
        stored.recorded_at_unix_secs, 1_767_100_000,
        "LAT2-M1: idempotent put_entry must preserve original recorded_at_unix_secs"
    );

    // Concurrent racing put_entry calls with conflicting roots on a fresh key:
    // exactly one must succeed and the other must fail closed with VerificationFailed.
    let race_key = "b".repeat(64);
    let entry_a = CaStepCacheEntry {
        step_key: race_key.clone(),
        output_json_bao_root: out_a.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 10,
    };
    let entry_b = CaStepCacheEntry {
        step_key: race_key.clone(),
        output_json_bao_root: out_b.bao_root_blake3.clone(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 20,
    };
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let cache_1 = cache.clone();
    let cache_2 = cache.clone();
    let b1 = std::sync::Arc::clone(&barrier);
    let b2 = std::sync::Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        cache_1.put_entry(&entry_a)
    });
    let t2 = std::thread::spawn(move || {
        b2.wait();
        cache_2.put_entry(&entry_b)
    });
    let r1 = t1.join().expect("join t1");
    let r2 = t2.join().expect("join t2");
    match (&r1, &r2) {
        (Ok(()), Err(CaPlaneError::VerificationFailed(_))) | (Err(CaPlaneError::VerificationFailed(_)), Ok(())) => {}
        other => panic!("LAT2-M1: expected exactly one Ok and one VerificationFailed, got {other:?}"),
    }
    let winner = cache.get_verified_entry(&race_key).expect("verify winner").expect("winner exists");
    assert!(
        winner.output_json_bao_root == out_a.bao_root_blake3 || winner.output_json_bao_root == out_b.bao_root_blake3
    );
}

#[test]
fn pass2_verify_cache_bundle_signature_rejects_caps_allowlist_and_sig_before_hashing() {
    let trusted_key = test_signing_key(41);
    let untrusted_key = test_signing_key(42);
    let trusted = vec![trusted_key.public_key_hex()];

    let dummy_sig = |signer_hex: String| CaCacheBundleSignature {
        schema: CA_CACHE_BUNDLE_SIGNATURE_SCHEMA.to_string(),
        bundle_blake3: "1".repeat(64), // intentionally NOT matching payload hash!
        signature_alg: CA_CACHE_BUNDLE_SIGNATURE_ALG.to_string(),
        signer_pubkey_hex: signer_hex,
        ed25519_signature_hex: "0".repeat(128),
    };

    // 1. Oversized entries count with untrusted signer must fail on cap (LimitExceeded) BEFORE hashing
    //    or signature verification.
    let dummy_entry = CaStepCacheEntry {
        step_key: "0".repeat(64),
        output_json_bao_root: EMPTY_BAO_ROOT_BLAKE3.to_string(),
        output_artifact_roots: Vec::new(),
        recorded_at_unix_secs: 0,
    };
    let oversized_entries_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: vec![dummy_entry.clone(); MAX_BUNDLE_ENTRIES + 1],
        manifests: BTreeMap::new(),
        chunks: BTreeMap::new(),
        signature: dummy_sig(untrusted_key.public_key_hex()),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_entries_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT2-M2: oversized entries count must fail on LimitExceeded before hashing"
    );

    // 2. Oversized manifests count with untrusted signer must fail on cap (LimitExceeded).
    let dummy_manifest = CaBlobManifest {
        schema: CA_MANIFEST_SCHEMA.to_string(),
        bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
        content_blake3: EMPTY_CONTENT_BLAKE3.to_string(),
        total_bytes: 0,
        chunk_bytes: BAO_CHUNK_BYTES_U32,
        chunk_hashes: Vec::new(),
        chunk_content_hashes: Vec::new(),
    };
    let mut oversized_manifests = BTreeMap::new();
    for i in 0..=MAX_BUNDLE_MANIFESTS {
        oversized_manifests.insert(format!("{i:064x}"), dummy_manifest.clone());
    }
    let oversized_manifests_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: oversized_manifests,
        chunks: BTreeMap::new(),
        signature: dummy_sig(untrusted_key.public_key_hex()),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_manifests_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT2-M2: oversized manifests count must fail on LimitExceeded before hashing"
    );

    // 3. Oversized chunks count with untrusted signer must fail on cap (LimitExceeded).
    let mut oversized_chunks = BTreeMap::new();
    for i in 0..=MAX_BUNDLE_CHUNKS {
        oversized_chunks.insert(format!("{i:064x}"), String::new());
    }
    let oversized_chunks_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::new(),
        chunks: oversized_chunks,
        signature: dummy_sig(untrusted_key.public_key_hex()),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_chunks_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT2-M2: oversized chunks count must fail on LimitExceeded before hashing"
    );

    // 4. Untrusted signer with non-matching bundle_blake3 must fail on allowlist BEFORE hashing.
    let untrusted_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: vec![dummy_entry.clone(); 64],
        manifests: BTreeMap::new(),
        chunks: BTreeMap::new(),
        signature: dummy_sig(untrusted_key.public_key_hex()),
    };
    let err = verify_cache_bundle_signature(&untrusted_bundle, &trusted).expect_err("untrusted signer must fail");
    assert!(
        matches!(&err, CaPlaneError::VerificationFailed(msg) if msg.contains("allowlist")),
        "LAT2-M2: untrusted signer must fail on allowlist before hashing payload, got {err:?}"
    );

    // 5. Trusted signer with bogus Ed25519 signature over a huge bundle whose bundle_blake3 does NOT
    //    match payload must fail fast on Ed25519 verification BEFORE hashing the payload.
    let huge_bogus_sig_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: vec![dummy_entry; MAX_BUNDLE_ENTRIES],
        manifests: BTreeMap::new(),
        chunks: BTreeMap::new(),
        signature: dummy_sig(trusted_key.public_key_hex()),
    };
    let err = verify_cache_bundle_signature(&huge_bogus_sig_bundle, &trusted).expect_err("bogus Ed25519 sig must fail");
    assert!(
        matches!(&err, CaPlaneError::VerificationFailed(msg) if msg.contains("Ed25519")),
        "LAT2-M2: bogus Ed25519 signature must fail on signature check before payload hashing, got {err:?}"
    );
}

#[test]
fn pass2_get_verified_entry_deduplicates_artifact_roots() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
    let cache = CaStepCache::new(store.clone());

    let output_ref = store.put_bytes(br#"{"ok":true}"#).expect("put output");
    let artifact_ref = store.put_bytes(b"shared artifact bytes").expect("put artifact");

    let mut repeated_roots = Vec::with_capacity(200);
    for _ in 0..100 {
        repeated_roots.push(output_ref.bao_root_blake3.clone());
        repeated_roots.push(artifact_ref.bao_root_blake3.clone());
    }
    let step_key = "c".repeat(64);
    let entry = CaStepCacheEntry {
        step_key: step_key.clone(),
        output_json_bao_root: output_ref.bao_root_blake3.clone(),
        output_artifact_roots: repeated_roots,
        recorded_at_unix_secs: 42,
    };
    cache.put_entry(&entry).expect("put entry with repeated artifact roots");

    let verified = cache.get_verified_entry(&step_key).expect("get verified").expect("present");
    assert_eq!(verified.output_artifact_roots.len(), 200);

    // Tampering a distinct artifact's manifest on disk must still fail closed.
    let artifact_manifest = store.root().join("manifests").join(format!("{}.json", artifact_ref.bao_root_blake3));
    std::fs::remove_file(&artifact_manifest).expect("remove artifact manifest");
    assert!(
        matches!(cache.get_verified_entry(&step_key), Err(CaPlaneError::NotFound(_))),
        "LAT2-M3: missing distinct artifact root must still fail closed"
    );
}

#[test]
fn pass2_ca_uri_whitespace_control_bom_and_inclusion_proof_geometry_guardrail() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
    let blob = store.put_bytes(b"guardrail payload").expect("put");

    // LAT2-L3: Leading whitespace, control characters, and BOM before ca:// / CA:// must fail closed.
    for smuggled in [
        format!(" ca://{}", blob.bao_root_blake3),
        format!("\tca://{}", blob.bao_root_blake3),
        format!("\nca://{}", blob.bao_root_blake3),
        format!("\u{feff}ca://{}", blob.bao_root_blake3),
        format!("\u{0000}ca://{}", blob.bao_root_blake3),
        format!(" \u{feff}\tCA://{}", blob.bao_root_blake3),
        " \u{feff}ca://not-a-digest".to_string(),
    ] {
        let doc = serde_json::json!({ "uri": smuggled });
        assert!(
            matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidCaUri(_))),
            "LAT2-L3: leading whitespace/control/BOM before ca:// must fail closed in extract_ca_refs"
        );
        assert!(
            matches!(verify_json_ca_refs(&store, &doc), Err(CaPlaneError::InvalidCaUri(_))),
            "LAT2-L3: leading whitespace/control/BOM before ca:// must fail closed in verify_json_ca_refs"
        );
    }

    // LAT2-L4: Structurally bogus BaoInclusionProof embedded in JSON must fail closed, while
    // genuine BaoInclusionProof objects (including odd-chunk promote-unpaired trees) still pass.
    let multi_chunk: Vec<u8> = (0..(BAO_CHUNK_BYTES * 3 - 17)).map(|i| (i & 0xff) as u8).collect();
    let genuine_proof_0 = build_inclusion_proof_from_bytes(&multi_chunk, 0).expect("proof 0");
    let genuine_proof_2 = build_inclusion_proof_from_bytes(&multi_chunk, 2).expect("proof 2 (unpaired promotion)");
    let valid_doc = serde_json::json!({
        "proof_0": genuine_proof_0,
        "proof_2": genuine_proof_2,
    });
    assert_eq!(
        extract_ca_refs(&valid_doc).expect("valid BaoInclusionProof objects must not false-positive").len(),
        0
    );

    // Bogus proof 1: 1-chunk blob with an unexpected trailing sibling.
    let extra_sibling_proof = BaoInclusionProof {
        bao_root_blake3: blob.bao_root_blake3.clone(),
        total_bytes: blob.total_bytes,
        chunk_count: 1,
        chunk_index: 0,
        siblings: vec![BaoProofSibling {
            tree_level: 0,
            pair_index: 0,
            is_left_sibling: false,
            sibling_hash_blake3: "0".repeat(64),
        }],
    };
    assert!(
        matches!(
            extract_ca_refs(&serde_json::json!({ "proof": extra_sibling_proof })),
            Err(CaPlaneError::InvalidBlobRef(_))
        ),
        "LAT2-L4: BaoInclusionProof with trailing sibling must be rejected when embedded in JSON"
    );

    // Bogus proof 2: missing sibling step for multi-chunk blob.
    let mut missing_sibling = genuine_proof_0.clone();
    missing_sibling.siblings.pop();
    assert!(
        matches!(
            extract_ca_refs(&serde_json::json!({ "proof": missing_sibling })),
            Err(CaPlaneError::InvalidBlobRef(_))
        ),
        "LAT2-L4: BaoInclusionProof with missing sibling must be rejected when embedded in JSON"
    );

    // Bogus proof 3: wrong tree_level / pair_index / is_left_sibling.
    let mut wrong_level = genuine_proof_0.clone();
    wrong_level.siblings[0].tree_level = 7;
    assert!(
        matches!(extract_ca_refs(&serde_json::json!({ "proof": wrong_level })), Err(CaPlaneError::InvalidBlobRef(_))),
        "LAT2-L4: BaoInclusionProof with wrong tree_level must be rejected when embedded in JSON"
    );

    let mut wrong_side = genuine_proof_0.clone();
    wrong_side.siblings[0].is_left_sibling = !wrong_side.siblings[0].is_left_sibling;
    assert!(
        matches!(extract_ca_refs(&serde_json::json!({ "proof": wrong_side })), Err(CaPlaneError::InvalidBlobRef(_))),
        "LAT2-L4: BaoInclusionProof with wrong is_left_sibling must be rejected when embedded in JSON"
    );

    let mut wrong_pair = genuine_proof_0;
    wrong_pair.siblings[0].pair_index = 99;
    assert!(
        matches!(extract_ca_refs(&serde_json::json!({ "proof": wrong_pair })), Err(CaPlaneError::InvalidBlobRef(_))),
        "LAT2-L4: BaoInclusionProof with wrong pair_index must be rejected when embedded in JSON"
    );
}

#[test]
fn pass2_special_mode_bits_rejected_fail_closed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store_root = temp.path().join("ca");
    let store = LatticeCaBaoStore::open_or_create(&store_root).expect("create store");
    let cache = CaStepCache::new(store.clone());

    let blob_ref = store.put_bytes(br#"{"mode":"check"}"#).expect("put blob");
    let step_key = "d".repeat(64);
    cache
        .put_entry(&CaStepCacheEntry {
            step_key: step_key.clone(),
            output_json_bao_root: blob_ref.bao_root_blake3.clone(),
            output_artifact_roots: Vec::new(),
            recorded_at_unix_secs: 1,
        })
        .expect("put entry");

    // 1. Setuid (0o4600) and sticky (0o1600) bits on manifest file must fail closed.
    let manifest_path = store_root.join("manifests").join(format!("{}.json", blob_ref.bao_root_blake3));
    for bad_file_mode in [0o4600u32, 0o2600u32, 0o1600u32] {
        std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(bad_file_mode))
            .expect("chmod special file mode");
        assert!(
            matches!(store.read_manifest(&blob_ref.bao_root_blake3), Err(CaPlaneError::UnsafePath(_))),
            "LAT2-L5: file mode {bad_file_mode:04o} must fail closed in read_manifest"
        );
    }
    std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600)).expect("restore 0600");

    // 2. Setgid (0o2700) and sticky (0o1700) bits on step_cache/ and manifests/ dirs must fail closed.
    let step_cache_dir = store_root.join("step_cache");
    for bad_dir_mode in [0o2700u32, 0o1700u32] {
        std::fs::set_permissions(&step_cache_dir, std::fs::Permissions::from_mode(bad_dir_mode))
            .expect("chmod special dir mode");
        assert!(
            matches!(cache.get_verified_entry(&step_key), Err(CaPlaneError::UnsafePath(_))),
            "LAT2-L5: subdir mode {bad_dir_mode:04o} must fail closed in get_verified_entry"
        );
    }
    std::fs::set_permissions(&step_cache_dir, std::fs::Permissions::from_mode(0o700)).expect("restore 0700");

    // 3. Setgid (0o2700) and sticky (0o1700) bits on store root itself must fail closed.
    for bad_dir_mode in [0o2700u32, 0o1700u32] {
        std::fs::set_permissions(&store_root, std::fs::Permissions::from_mode(bad_dir_mode))
            .expect("chmod special root mode");
        assert!(
            matches!(LatticeCaBaoStore::open_existing(&store_root), Err(CaPlaneError::UnsafePath(_))),
            "LAT2-L5: root dir mode {bad_dir_mode:04o} must fail closed in open_existing"
        );
    }
    std::fs::set_permissions(&store_root, std::fs::Permissions::from_mode(0o700)).expect("restore root 0700");
}

#[test]
fn pass3_verify_cache_bundle_signature_pre_hash_bounds_reject_replayed_sig_oversized_payload() {
    let trusted_key = test_signing_key(51);
    let trusted = vec![trusted_key.public_key_hex()];

    // Construct and sign a valid trusted bundle, then replay its valid Ed25519 signature onto
    // mutated bundles to verify pre-hash per-element structural size bounds trigger BEFORE hashing.
    let mut valid_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::new(),
        chunks: BTreeMap::new(),
        signature: CaCacheBundleSignature {
            schema: CA_CACHE_BUNDLE_SIGNATURE_SCHEMA.to_string(),
            bundle_blake3: String::new(),
            signature_alg: CA_CACHE_BUNDLE_SIGNATURE_ALG.to_string(),
            signer_pubkey_hex: String::new(),
            ed25519_signature_hex: String::new(),
        },
    };
    sign_cache_bundle(&mut valid_bundle, &trusted_key).expect("sign baseline bundle");
    verify_cache_bundle_signature(&valid_bundle, &trusted).expect("baseline bundle verifies");
    let replayed_sig = valid_bundle.signature.clone();

    // 1. Replaying valid trusted signature onto chunks.len() == 1 with oversized base64 string must
    //    fail fast with LimitExceeded (NOT VerificationFailed from payload hash mismatch!).
    let max_chunk_b64 = BAO_CHUNK_BYTES.div_ceil(3) * 4;
    let oversized_chunk_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::new(),
        chunks: BTreeMap::from([("a".repeat(64), "A".repeat(max_chunk_b64 + 4))]),
        signature: replayed_sig.clone(),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_chunk_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT3-M1: replayed valid signature with oversized single chunk base64 must fail fast with LimitExceeded"
    );

    // 2. Cumulative base64 bytes exceeding MAX_BUNDLE_TOTAL_BYTES.div_ceil(3) * 4 must fail fast.
    let max_total_b64 = MAX_BUNDLE_TOTAL_BYTES.div_ceil(3) * 4;
    let chunks_needed = max_total_b64 / max_chunk_b64 + 1;
    let max_chunk_str = "A".repeat(max_chunk_b64);
    let mut cumulative_chunks = BTreeMap::new();
    for idx in 0..chunks_needed {
        cumulative_chunks.insert(format!("{idx:064x}"), max_chunk_str.clone());
    }
    let cumulative_oversized_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::new(),
        chunks: cumulative_chunks,
        signature: replayed_sig.clone(),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&cumulative_oversized_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT3-M1: cumulative chunk base64 exceeding ceiling must fail fast with LimitExceeded"
    );

    // 3. Non-canonical chunk key must fail fast with InvalidBundle before hashing.
    let bad_chunk_key_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::new(),
        chunks: BTreeMap::from([("NOT-HEX".to_string(), String::new())]),
        signature: replayed_sig.clone(),
    };
    assert!(
        matches!(verify_cache_bundle_signature(&bad_chunk_key_bundle, &trusted), Err(CaPlaneError::InvalidBundle(_))),
        "LAT3-M1: non-canonical chunk key must fail before hashing"
    );

    // 4. Manifest with oversized schema (> 64 bytes) or chunk_hashes.len() > MAX_MANIFEST_CHUNKS must
    //    fail fast with LimitExceeded before hashing.
    let oversized_schema_manifest = CaBlobManifest {
        schema: "s".repeat(65),
        bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
        content_blake3: EMPTY_CONTENT_BLAKE3.to_string(),
        total_bytes: 0,
        chunk_bytes: BAO_CHUNK_BYTES_U32,
        chunk_hashes: Vec::new(),
        chunk_content_hashes: Vec::new(),
    };
    let oversized_schema_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::from([(EMPTY_BAO_ROOT_BLAKE3.to_string(), oversized_schema_manifest)]),
        chunks: BTreeMap::new(),
        signature: replayed_sig.clone(),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_schema_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT3-M1: manifest schema > 64 bytes must fail fast with LimitExceeded"
    );

    let oversized_manifest_chunks = CaBlobManifest {
        schema: CA_MANIFEST_SCHEMA.to_string(),
        bao_root_blake3: EMPTY_BAO_ROOT_BLAKE3.to_string(),
        content_blake3: EMPTY_CONTENT_BLAKE3.to_string(),
        total_bytes: 0,
        chunk_bytes: BAO_CHUNK_BYTES_U32,
        chunk_hashes: vec!["0".repeat(64); MAX_MANIFEST_CHUNKS + 1],
        chunk_content_hashes: Vec::new(),
    };
    let oversized_manifest_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: Vec::new(),
        manifests: BTreeMap::from([(EMPTY_BAO_ROOT_BLAKE3.to_string(), oversized_manifest_chunks)]),
        chunks: BTreeMap::new(),
        signature: replayed_sig.clone(),
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_manifest_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT3-M1: manifest chunk_hashes > MAX_MANIFEST_CHUNKS must fail fast with LimitExceeded"
    );

    // 5. Entry with output_artifact_roots.len() > MAX_STEP_ENTRY_BYTES / 64 must fail fast.
    let oversized_entry_bundle = VerifiedCacheBundle {
        schema: CA_STEP_CACHE_BUNDLE_SCHEMA.to_string(),
        entries: vec![CaStepCacheEntry {
            step_key: "0".repeat(64),
            output_json_bao_root: EMPTY_BAO_ROOT_BLAKE3.to_string(),
            output_artifact_roots: vec!["0".repeat(64); MAX_STEP_ENTRY_BYTES / 64 + 1],
            recorded_at_unix_secs: 0,
        }],
        manifests: BTreeMap::new(),
        chunks: BTreeMap::new(),
        signature: replayed_sig,
    };
    assert!(
        matches!(
            verify_cache_bundle_signature(&oversized_entry_bundle, &trusted),
            Err(CaPlaneError::LimitExceeded(_))
        ),
        "LAT3-M1: oversized entry output_artifact_roots must fail fast with LimitExceeded"
    );
}

#[test]
fn pass3_ca_uri_rejects_unicode_cf_zero_width_and_bidi_obfuscation_while_allowing_prose() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = LatticeCaBaoStore::open_or_create(temp.path().join("ca")).expect("store");
    let blob = store.put_bytes(b"unicode format obfuscation test").expect("put");
    let root = &blob.bao_root_blake3;

    // LAT3-M2: Zero-width, soft hyphen, bidi controls, and invisible format characters before ca://
    // must fail closed in both extract_ca_refs and verify_json_ca_refs.
    for prefix in [
        "\u{200B}",
        "\u{200C}",
        "\u{200D}",
        "\u{2060}",
        "\u{200E}",
        "\u{202E}",
        "\u{00AD}",
        "\u{180E}",
        "\u{034F}",
        "\u{061C}",
        "\u{202A}",
        "\u{206F}",
        " \u{200B}\u{202E}",
    ] {
        for scheme in ["ca://", "CA://"] {
            let smuggled = format!("{prefix}{scheme}{root}");
            let doc = serde_json::json!({ "uri": smuggled });
            assert!(
                matches!(extract_ca_refs(&doc), Err(CaPlaneError::InvalidCaUri(_))),
                "LAT3-M2: prefix {prefix:?} + {scheme} must fail closed in extract_ca_refs"
            );
            assert!(
                matches!(verify_json_ca_refs(&store, &doc), Err(CaPlaneError::InvalidCaUri(_))),
                "LAT3-M2: prefix {prefix:?} + {scheme} must fail closed in verify_json_ca_refs"
            );
        }
    }

    // Normal prose mentioning ca:// mid-sentence must still pass cleanly without false-positive.
    let prose = serde_json::json!({
        "note": format!("See ca://{root} for the artifact"),
        "help": "Use ca://<64-hex> to address blobs",
    });
    assert_eq!(extract_ca_refs(&prose).expect("normal prose must pass").len(), 0);
    assert_eq!(verify_json_ca_refs(&store, &prose).expect("normal prose must verify"), 0);
}

#[test]
fn pass3_concurrent_open_or_create_under_setgid_parent_dir_succeeds_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let setgid_parent = temp.path().join("setgid-parent");
    std::fs::create_dir(&setgid_parent).expect("create setgid parent");
    std::fs::set_permissions(&setgid_parent, std::fs::Permissions::from_mode(0o2755)).expect("chmod 02755 parent");
    let parent_mode = std::fs::metadata(&setgid_parent).expect("parent meta").permissions().mode() & 0o7777;
    assert_eq!(parent_mode, 0o2755, "test parent directory must have setgid bit 0o2755 set");

    for round in 0..8 {
        let root = setgid_parent.join(format!("ca-root-{round}"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(12));
        let mut handles = Vec::new();
        for _ in 0..12 {
            let barrier = std::sync::Arc::clone(&barrier);
            let root = root.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                LatticeCaBaoStore::open_or_create(&root)
            }));
        }
        for handle in handles {
            handle
                .join()
                .expect("thread join")
                .expect("LAT3-M3: concurrent open_or_create under 02755 parent must succeed");
        }
        let root_mode = std::fs::metadata(&root).expect("root meta").permissions().mode() & 0o7777;
        assert_eq!(root_mode, 0o700, "LAT3-M3: published CA root must have exact 0700 mode without setgid bit");
        for subdir in ["chunks", "manifests", "step_cache"] {
            let sub_mode = std::fs::metadata(root.join(subdir)).expect("subdir meta").permissions().mode() & 0o7777;
            assert_eq!(sub_mode, 0o700, "LAT3-M3: subdir {subdir} must have exact 0700 mode");
        }
    }

    // Confirm zero staging temp directories leaked in the setgid parent directory.
    let leftover_tmps: Vec<String> = std::fs::read_dir(&setgid_parent)
        .expect("read setgid parent")
        .filter_map(|entry| {
            let name = entry.expect("entry").file_name().to_string_lossy().into_owned();
            name.starts_with(".tmp.ca-root.").then_some(name)
        })
        .collect();
    assert!(leftover_tmps.is_empty(), "LAT3-M3: staging temp directories must be cleaned up: {leftover_tmps:?}");
}
