use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use lattice::agent_node::ProcessOutput;
use lattice::credentials::EnvironmentCredentialProvider;
use lattice::engine::effect::execution::RunContextProvider as _;
use lattice::engine::effect::standalone;
use lattice::engine::executor::Executor;
use lattice::engine::executor::NodeStatus;
use lattice::engine::executor::RunId;
use lattice::engine::runner;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::headless::local_authority::LocalExactWorkflowAuthorityProvider;
use lattice::mcp_server::SimulationModeKind;
use lattice::mcp_server::SimulationRequest;
use lattice::mcp_server::audit_workflow_authorities;
use lattice::mcp_server::default_lint_hook;
use lattice::mcp_server::default_plan_hook;
use lattice::mcp_server::default_sim_hook;
use lattice::node_kind_provider;
use lattice::operation;
use lattice::operation::runtime::ObservationClass;
use lattice::operation::runtime::mantle;
use lattice::operation::shell::DirectRunRequest;
use lattice::operation::shell::LocalMutationAuthorityProvider;
use lattice::operation::shell::LocalReadOnlyAuthorityProvider;
use lattice::process::core::RuntimeConfig;
use lattice::shift_left::plan::explain_workflow_plan;
use lattice::store::Store;
use lattice::workflow_format::PortableNode;
use lattice::workflow_format::PortableNodeConfig;
use lattice::workflow_format::PortablePort;
use lattice::workflow_format::PortableWorkflow;
use lattice::workflow_format::PortableWorkflowMeta;
use lattice::workflow_format::load_workflow_nickel_file;
use lattice::workflow_format::portable_to_nickel;
use lattice::workflow_format::portable_to_workflow;

const TEST_PUBKEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const WRONG_PUBKEY_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000000";

struct FixedClock(i64);

impl operation::shell::Clock for FixedClock {
    fn observe_epoch_millis(&self) -> i64 {
        self.0
    }
}

struct MantleHarness {
    _dir: tempfile::TempDir,
    repo_root: PathBuf,
    store_dir: PathBuf,
    state_dir: PathBuf,
    admitted_roots: BTreeMap<String, PathBuf>,
    catalog: operation::ValidatedCatalog,
    instance: operation::ValidatedInstance,
    executable: PathBuf,
    executor_identity: String,
    db: Store,
}

impl MantleHarness {
    fn new(executable: PathBuf, include_store_dirs: bool) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_root = dir.path().join("repo");
        let store_dir = dir.path().join("store");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&repo_root).expect("create repo root");
        std::fs::create_dir_all(&store_dir).expect("create store dir");
        std::fs::create_dir_all(&state_dir).expect("create state dir");
        let canonical_exe = std::fs::canonicalize(&executable).expect("canonicalize executable");
        let raw_catalog = mantle::catalog(&canonical_exe).expect("build mantle catalog");
        let executor_identity = raw_catalog.types[0].runtime.executor_identity.clone();
        let target = mantle::MantleTarget {
            repository_root: mantle::AdmittedRoot::parse(repo_root.to_str().expect("repo utf8")).expect("repo root"),
            store_dir: include_store_dirs
                .then(|| mantle::AdmittedRoot::parse(store_dir.to_str().expect("store utf8")).expect("store root")),
            state_dir: include_store_dirs
                .then(|| mantle::AdmittedRoot::parse(state_dir.to_str().expect("state utf8")).expect("state root")),
        };
        let admitted_roots = if include_store_dirs {
            BTreeMap::from([
                ("store".to_string(), store_dir.clone()),
                ("state".to_string(), state_dir.clone()),
            ])
        } else {
            BTreeMap::new()
        };
        let raw_instances = mantle::instance(&raw_catalog, &target).expect("build mantle instance");
        let instance_id = raw_instances.instances[0].id.clone();
        let catalog = operation::catalog::validate(raw_catalog).expect("validate catalog");
        let mut instances = operation::instance::validate(raw_instances, &catalog).expect("validate instances");
        let instance = instances.remove(&instance_id).expect("validated instance");
        let db = Store::new(dir.path().join("lattice.redb")).expect("store");
        Self {
            _dir: dir,
            repo_root,
            store_dir,
            state_dir,
            admitted_roots,
            catalog,
            instance,
            executable: canonical_exe,
            executor_identity,
            db,
        }
    }

    fn plan(
        &self,
        method: &str,
        arguments: BTreeMap<String, serde_json::Value>,
        allow_mutation: bool,
    ) -> Result<operation::InvocationPlan, operation::Error> {
        let runtime = operation::RuntimeFact {
            kind: mantle::MANTLE_RUNTIME_KIND.to_string(),
            key: mantle::MANTLE_RUNTIME_KEY.to_string(),
            executor_identity: self.executor_identity.clone(),
            executable_path: self.executable.to_str().expect("exe utf8").to_string(),
            available: true,
            maximum_bounds: mantle::default_bounds(),
        };
        operation::planning::plan(operation::PlanRequest {
            catalog: &self.catalog,
            instance: &self.instance,
            method,
            arguments,
            expected_catalog_identity: &self.catalog.identity,
            expected_instance_identity: &self.instance.identity,
            runtime,
            policy: operation::CapabilityPolicy {
                allowed: vec![operation::CapabilityClass::ProcessRead],
                allow_mutation,
            },
            preflight: operation::PreflightFacts {
                executable_available: true,
                repository_root_admitted: true,
                credential_references_valid: true,
            },
        })
    }

    fn run_read_only(&self, plan: &operation::InvocationPlan) -> operation::DirectRunResult {
        let authority = LocalReadOnlyAuthorityProvider::new_with_roots(
            &self.catalog,
            &self.instance,
            plan,
            self.admitted_roots.clone(),
        )
        .expect("read-only authority");
        let process = RuntimeConfig::default();
        let credentials = EnvironmentCredentialProvider::from_current_env(&[]);
        operation::shell::run_direct(DirectRunRequest {
            store: &self.db,
            plan,
            authority_provider: &authority,
            process: &process,
            credentials: &credentials,
            clock: &FixedClock(1_700_000_000_000),
            cancellation: None,
        })
        .expect("direct read-only run")
    }

    fn run_mutating(&self, plan: &operation::InvocationPlan) -> operation::DirectRunResult {
        self.run_mutating_in_store(plan, &self.db)
    }

    fn run_mutating_in_store(&self, plan: &operation::InvocationPlan, db: &Store) -> operation::DirectRunResult {
        let authority = LocalMutationAuthorityProvider::new_with_roots(
            &self.catalog,
            &self.instance,
            plan,
            self.admitted_roots.clone(),
        )
        .expect("mutation authority");
        let process = RuntimeConfig::default();
        let credentials = EnvironmentCredentialProvider::from_current_env(&[]);
        operation::shell::run_direct(DirectRunRequest {
            store: db,
            plan,
            authority_provider: &authority,
            process: &process,
            credentials: &credentials,
            clock: &FixedClock(1_700_000_000_001),
            cancellation: None,
        })
        .expect("direct mutating run")
    }
}

fn fixture_executable() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("builtins/operations/mantle-workspace-fixture"))
        .expect("mantle fixture executable")
}

fn args(pairs: &[(&str, serde_json::Value)]) -> BTreeMap<String, serde_json::Value> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
}

fn resolve_host_mantle_binary() -> PathBuf {
    let primary = mantle::resolve_executable(None).expect("mantle executable on host");
    let supports_all = std::process::Command::new(&primary)
        .args(["verify", "--help"])
        .output()
        .is_ok_and(|output| output.status.success());
    if supports_all {
        return primary;
    }
    if let Some(home_dir) = home::home_dir() {
        let local_bin = home_dir.join(".local/bin/mantle");
        if let Ok(resolved) = mantle::validate_executable_file(&local_bin) {
            return resolved;
        }
    }
    primary
}

#[test]
fn authored_catalog_registers_mantle_workspace_with_exact_identities() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture_exe = fixture_executable();
    let expected_executor_id = operation::identity::executor_file(&fixture_exe).expect("fixture executor id");
    let expected_type = mantle::operation_type(&expected_executor_id).expect("expected mantle type");

    let catalog = operation::format::load_catalog(&root.join("builtins/operations/catalog.ncl"))
        .expect("authored catalog must load");
    let actual = &catalog.types[mantle::MANTLE_TYPE_ID].definition;
    assert_eq!(actual.runtime.executor_identity, expected_executor_id);
    assert_eq!(actual.revision, expected_type.revision);
    assert!(mantle::type_is_supported(actual));
    assert!(runner::builtin_runtime_registry().contains(&runner::RuntimeBinding {
        kind: mantle::MANTLE_RUNTIME_KIND.to_string(),
        key: mantle::MANTLE_RUNTIME_KEY.to_string(),
    }));
}

#[test]
fn read_only_authority_rejects_build_while_explicit_mutation_authority_permits_it() {
    let harness = MantleHarness::new(fixture_executable(), false);
    std::fs::write(harness.repo_root.join("pkg.ncl"), "{ name = \"fixture\" }\n").expect("write pkg.ncl");
    let build_args = args(&[("target", serde_json::json!("pkg.ncl"))]);

    let denied = harness
        .plan("build", build_args.clone(), false)
        .expect_err("read-only policy must reject mantle build");
    let operation::Error::Diagnostics(diagnostics) = denied else {
        panic!("expected diagnostics for denied build plan");
    };
    assert!(diagnostics.iter().any(|diag| diag.code == operation::DiagnosticCode::CapabilityDenied));

    let admitted_build = harness.plan("build", build_args, true).expect("mutation policy admits mantle build");
    assert!(mantle::is_mutating_plan(&admitted_build));
    assert!(
        LocalReadOnlyAuthorityProvider::new(&harness.catalog, &harness.instance, &admitted_build).is_err(),
        "LocalReadOnlyAuthorityProvider must reject mantle build"
    );

    let result = harness.run_mutating(&admitted_build);
    assert_eq!(result.record.state, operation::RunState::Completed);
    let output = result.output.expect("build output");
    assert_eq!(output["method"], "build");
    assert_eq!(output["store_path"], "/mantle/store/fixture-target-out");
    assert_eq!(output["store_paths"], serde_json::json!(["/mantle/store/fixture-target-out"]));
    assert_eq!(output["outputs"].as_array().expect("outputs array").len(), 1);
    assert_eq!(output["derivation_digest"], "/mantle/store/fixture-target.drv");
    assert!(output.get("blake3").is_none(), "must not emit misleading wall-clock blake3 field");
    assert!(output["receipt"].is_object());
    assert!(output["receipt_blake3"].as_str().expect("receipt_blake3").starts_with("b3:"));
}

#[test]
fn fixture_executes_all_read_only_mantle_methods_with_deterministic_receipts() {
    let harness = MantleHarness::new(fixture_executable(), true);
    std::fs::write(harness.repo_root.join("mantle.ncl"), "{ ok = true }\n").expect("write mantle.ncl");
    std::fs::write(harness.repo_root.join("Cargo.lock"), "version = 4\n").expect("write Cargo.lock");
    std::fs::create_dir_all(harness.repo_root.join("bin")).expect("create bin dir");
    std::fs::write(harness.repo_root.join("bin/app"), b"stub").expect("write bin/app");
    // Pre-existing initialized state dir required for read-only store verify.
    std::fs::write(harness.state_dir.join("pathinfo.redb"), b"stub-db").expect("write pathinfo.redb");
    std::fs::write(harness.state_dir.join("signing-key"), b"stub-key").expect("write signing-key");

    let eval_plan = harness.plan("eval", args(&[("path", serde_json::json!("mantle.ncl"))]), false).expect("eval plan");
    let eval_res = harness.run_read_only(&eval_plan);
    assert_eq!(eval_res.record.state, operation::RunState::Completed);
    let eval_out = eval_res.output.expect("eval output");
    assert_eq!(eval_out["method"], "eval");
    assert_eq!(eval_out["value_kind"], "object");
    assert_eq!(eval_out["value"]["evaluated"], true);
    assert!(eval_out["value_json"].as_str().expect("value_json").contains("\"evaluated\":true"));

    let eval_scalar_plan = harness
        .plan(
            "eval",
            args(&[
                ("path", serde_json::json!("mantle.ncl")),
                ("field", serde_json::json!("version")),
            ]),
            false,
        )
        .expect("scalar eval plan");
    let eval_scalar = harness.run_read_only(&eval_scalar_plan);
    assert_eq!(eval_scalar.record.state, operation::RunState::Completed);
    let scalar_out = eval_scalar.output.expect("scalar output");
    assert_eq!(scalar_out["value_kind"], "string");
    assert_eq!(scalar_out["value_json"], "\"0.1.0\"");

    let search_plan = harness
        .plan("search", args(&[("query", serde_json::json!("rg")), ("limit", serde_json::json!(5))]), false)
        .expect("search plan");
    let search_res = harness.run_read_only(&search_plan);
    assert_eq!(search_res.record.state, operation::RunState::Completed);
    let search_out = search_res.output.expect("search output");
    assert_eq!(search_out["hit_count"], 1);

    let doctor_plan = harness.plan("doctor", args(&[]), false).expect("doctor plan");
    let doctor_res = harness.run_read_only(&doctor_plan);
    assert_eq!(doctor_res.record.state, operation::RunState::Completed);
    let doctor_out = doctor_res.output.expect("doctor output");
    assert_eq!(doctor_out["ok"], true);
    assert_eq!(doctor_out["checks_count"], 1);

    let sbom_cdx_plan = harness
        .plan(
            "sbom",
            args(&[
                ("lockfile", serde_json::json!("Cargo.lock")),
                ("format", serde_json::json!("cyclonedx")),
            ]),
            false,
        )
        .expect("sbom cyclonedx plan");
    let sbom_cdx = harness.run_read_only(&sbom_cdx_plan);
    assert_eq!(sbom_cdx.record.state, operation::RunState::Completed);
    let cdx_out = sbom_cdx.output.expect("cyclonedx output");
    assert_eq!(cdx_out["format"], "cyclonedx");
    assert_eq!(cdx_out["spec_version"], "1.5");
    assert_eq!(cdx_out["component_count"], 1);

    let sbom_spdx_plan = harness
        .plan(
            "sbom",
            args(&[
                ("lockfile", serde_json::json!("Cargo.lock")),
                ("format", serde_json::json!("spdx")),
            ]),
            false,
        )
        .expect("sbom spdx plan");
    let sbom_spdx = harness.run_read_only(&sbom_spdx_plan);
    assert_eq!(sbom_spdx.record.state, operation::RunState::Completed);
    let spdx_out = sbom_spdx.output.expect("spdx output");
    assert_eq!(spdx_out["format"], "spdx");
    assert_eq!(spdx_out["spec_version"], "SPDX-2.3");

    let verify_store_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("/mantle/store/fixture-pkg")),
            ]),
            false,
        )
        .expect("verify store plan");
    let verify_store = harness.run_read_only(&verify_store_plan);
    assert_eq!(verify_store.record.state, operation::RunState::Completed);
    let verify_store_out = verify_store.output.expect("store verify output");
    assert_eq!(verify_store_out["verified"], true);
    assert_eq!(verify_store_out["checked"], 1);
    assert_eq!(verify_store_out["mismatches"], 0);

    let verify_missing_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("/mantle/store/nonexistent-pkg")),
            ]),
            false,
        )
        .expect("verify missing store plan");
    let verify_missing = harness.run_read_only(&verify_missing_plan);
    assert_eq!(verify_missing.record.state, operation::RunState::Failed);
    let missing_out = verify_missing.output.expect("missing store output");
    assert_eq!(missing_out["verified"], false);
    assert_eq!(missing_out["checked"], 0);

    let verify_bin_ok_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("binary")),
                ("target_path", serde_json::json!("bin/app")),
                ("trusted_pubkeys", serde_json::json!([TEST_PUBKEY_HEX])),
            ]),
            false,
        )
        .expect("verify binary plan");
    let verify_bin_ok = harness.run_read_only(&verify_bin_ok_plan);
    assert_eq!(verify_bin_ok.record.state, operation::RunState::Completed);
    let bin_out = verify_bin_ok.output.expect("binary verify output");
    assert_eq!(bin_out["target_kind"], "binary");
    assert_eq!(bin_out["verified"], true);

    let verify_bin_untrusted_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("binary")),
                ("target_path", serde_json::json!("bin/app")),
            ]),
            false,
        )
        .expect("verify binary without pubkey plan");
    let verify_bin_untrusted = harness.run_read_only(&verify_bin_untrusted_plan);
    assert_eq!(verify_bin_untrusted.record.state, operation::RunState::Failed);
    assert_eq!(verify_bin_untrusted.output.expect("untrusted bin output")["verified"], false);
}

#[test]
fn observation_covers_high1_high2_low1_medium1_medium2_medium3_invariants() {
    let harness = MantleHarness::new(fixture_executable(), false);
    let eval_plan = harness.plan("eval", args(&[("path", serde_json::json!("mantle.ncl"))]), false).expect("eval plan");

    // Nonzero exit, malformed JSON, top-level overclaim, plaintext secret value all fail closed.
    let nonzero = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(1),
        stdout: br#"{"ok":true}"#.to_vec(),
        stderr: b"failed".to_vec(),
    });
    assert_eq!(nonzero.class, ObservationClass::DeterministicFailure);
    assert!(nonzero.output.is_none());

    let malformed = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: b"{not valid json".to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(malformed.class, ObservationClass::DeterministicFailure);

    let overclaim = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"release_ready":true}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(overclaim.class, ObservationClass::DeterministicFailure);

    let secret = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"api_key":"leaked"}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(secret.class, ObservationClass::DeterministicFailure);

    // MEDIUM-2: scalar, array, and Nickel schema keys (`secret_env`, `credential_bindings`) pass;
    // oversized eval output (> 64 KiB) fails closed instead of silently omitting `value`.
    let scalar_obs = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#""0.1.0""#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(scalar_obs.class, ObservationClass::Completed);
    let scalar_val = scalar_obs.output.expect("scalar output");
    assert_eq!(scalar_val["value_kind"], "string");
    assert_eq!(scalar_val["value_json"], "\"0.1.0\"");

    let array_obs = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"[1,2,3]"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(array_obs.class, ObservationClass::Completed);
    assert_eq!(array_obs.output.expect("array output")["value_json"], "[1,2,3]");

    let schema_keys_obs = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"configs":[{"secret_env":[],"credential_bindings":[]}]}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(schema_keys_obs.class, ObservationClass::Completed);

    let huge = format!("{{\"blob\":\"{}\"}}", "x".repeat(70_000));
    let oversized_obs = mantle::observe(&eval_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: huge.into_bytes(),
        stderr: Vec::new(),
    });
    assert_eq!(oversized_obs.class, ObservationClass::DeterministicFailure);

    // HIGH-1 & LOW-1: real split stdout/stderr, checked == 0 fails closed, >4096 OK lines succeeds.
    let verify_store_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!("/mantle/store/pkg")),
            ]),
            false,
        )
        .expect("store verify plan");

    let split_ok = mantle::observe(&verify_store_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: b"OK abc-pkg  trusted_signatures=1/1\n".to_vec(),
        stderr: b"1 checked, 0 mismatches\n".to_vec(),
    });
    assert_eq!(split_ok.class, ObservationClass::Completed);
    let split_out = split_ok.output.expect("split store output");
    assert_eq!(split_out["verified"], true);
    assert_eq!(split_out["checked"], 1);

    let zero_checked = mantle::observe(&verify_store_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: Vec::new(),
        stderr: b"0 checked, 0 mismatches\n".to_vec(),
    });
    assert_eq!(zero_checked.class, ObservationClass::DeterministicFailure);
    let zero_out = zero_checked.output.expect("zero checked structured output");
    assert_eq!(zero_out["verified"], false);
    assert_eq!(zero_out["checked"], 0);

    let mismatch_lines = mantle::observe(&verify_store_plan, &ProcessOutput {
        status_code: Some(1),
        stdout: b"MISSING abc-pkg\n".to_vec(),
        stderr: b"1 checked, 1 mismatches\n".to_vec(),
    });
    assert_eq!(mismatch_lines.class, ObservationClass::DeterministicFailure);
    let mismatch_out = mismatch_lines.output.expect("mismatch structured output");
    assert_eq!(mismatch_out["verified"], false);
    assert_eq!(mismatch_out["mismatches"], 1);

    // LOW-1: 5000 OK lines must not truncate before trailing summary line.
    let mut five_thousand_ok = String::new();
    for idx in 0..5_000_u32 {
        five_thousand_ok.push_str(&format!("OK entry-{idx:04}  trusted_signatures=1/1\n"));
    }
    let many_lines = mantle::observe(&verify_store_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: five_thousand_ok.into_bytes(),
        stderr: b"5000 checked, 0 mismatches\n".to_vec(),
    });
    assert_eq!(many_lines.class, ObservationClass::Completed);
    let many_out = many_lines.output.expect("5000 lines output");
    assert_eq!(many_out["checked"], 5_000);
    assert_eq!(many_out["verified"], true);

    // HIGH-2: binary verify supports ELF64 & non-ELF64 JSON, fails closed whenever verified != true.
    let verify_bin_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("binary")),
                ("target_path", serde_json::json!("bin/app")),
                ("trusted_pubkeys", serde_json::json!([TEST_PUBKEY_HEX])),
            ]),
            false,
        )
        .expect("bin verify plan");
    let unsigned_elf = mantle::observe(&verify_bin_plan, &ProcessOutput {
        status_code: Some(1),
        stdout: br#"{"header":{"format":"Elf64"},"verification":{"elf_path":"app","verified":false,"failure_reasons":["missing note"]}}"#.to_vec(),
        stderr: br#"{"error":"failed","code":1}"#.to_vec(),
    });
    assert_eq!(unsigned_elf.class, ObservationClass::DeterministicFailure);
    assert_eq!(unsigned_elf.output.expect("unsigned elf output")["verified"], false);

    let wasm_bin = mantle::observe(&verify_bin_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"binary":"/repo/tiny.wasm","header":{"format":"Wasm","arch_hint":"wasm32"},"verified":false,"note":"non-elf"}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(wasm_bin.class, ObservationClass::DeterministicFailure);
    let wasm_out = wasm_bin.output.expect("wasm structured output");
    assert_eq!(wasm_out["verified"], false);
    assert_eq!(wasm_out["checked"], 1);

    // MEDIUM-1: doctor exit 3 with ok:false preserves structured checks report while failing closed.
    let doctor_plan = harness.plan("doctor", args(&[]), false).expect("doctor plan");
    let doctor_exit3 = mantle::observe(&doctor_plan, &ProcessOutput {
        status_code: Some(3),
        stdout: br#"{"schema":"crunch-doctor-report-v1","profile":"build","ok":false,"checks":[{"id":"store-dir","status":"failed","summary":"/nix/store not writable"}]}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(doctor_exit3.class, ObservationClass::DeterministicFailure);
    let doc_out = doctor_exit3.output.expect("doctor exit 3 must attach structured report");
    assert_eq!(doc_out["ok"], false);
    assert_eq!(doc_out["checks_count"], 1);

    // MEDIUM-3: multi-output deterministic build receipt excludes timing/cached/log_file.
    let build_plan =
        harness.plan("build", args(&[("target", serde_json::json!("pkg.ncl"))]), true).expect("build plan");
    let cold_build = mantle::observe(&build_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"schema":"crunch-build-report-v1","sandbox_timing":{"execution_ms":912},"counts":{"succeeded_total":1,"built_total":1,"cached_total":0,"failed_total":0},"outcomes":[{"drv_key":"/mantle/store/a.drv","label":"multi","cached":false,"log_file":"/tmp/cold.log","outputs":[{"name":"dev","path":"/mantle/store/aaa-dev"},{"name":"out","path":"/mantle/store/aaa-out"}]}],"failed":[]}"#.to_vec(),
        stderr: Vec::new(),
    });
    let cached_build = mantle::observe(&build_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"schema":"crunch-build-report-v1","sandbox_timing":{"execution_ms":1},"counts":{"succeeded_total":1,"built_total":0,"cached_total":1,"failed_total":0},"outcomes":[{"drv_key":"/mantle/store/a.drv","label":"multi","cached":true,"log_file":null,"outputs":[{"name":"out","path":"/mantle/store/aaa-out"},{"name":"dev","path":"/mantle/store/aaa-dev"}]}],"failed":[]}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(cold_build.class, ObservationClass::Completed);
    assert_eq!(cached_build.class, ObservationClass::Completed);
    assert_eq!(cold_build.output_identity, cached_build.output_identity);
    let cold_out = cold_build.output.expect("cold build out");
    let cached_out = cached_build.output.expect("cached build out");
    assert_eq!(cold_out["receipt_blake3"], cached_out["receipt_blake3"]);
    assert_eq!(cold_out["store_paths"], serde_json::json!(["/mantle/store/aaa-dev", "/mantle/store/aaa-out"]));
    assert_eq!(cold_out["outputs"].as_array().expect("outputs").len(), 2);
}

#[test]
fn workflow_security_boundaries_close_high3_high4_medium4_low3_nit1() {
    let dir = tempfile::tempdir().expect("tempdir");
    let contract_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts/workflow.ncl");
    // MEDIUM-4: nonexistent CI path must import, lint --strict, plan, and sim with ZERO host I/O!
    let nonexistent_repo = "/nonexistent/ci/workspace/path";
    let repo_lit = serde_json::to_string(nonexistent_repo).expect("repo literal");

    let workflow_ncl = format!(
        r#"let W = import {contract:?} in
{{
  meta = {{
    name = "mantle-native-dag",
    description = "All six Mantle native operation helpers in one DAG with NIT-1 default overrides",
  }},
  nodes = [
    {{ id = 0, label = "doctor", output_ports = [{{ id = 10, label = "output", type_tag = "json" }}] }},
    {{ id = 1, label = "eval", input_ports = [{{ id = 11, label = "input", type_tag = "json" }}], output_ports = [{{ id = 20, label = "output", type_tag = "json" }}] }},
    {{ id = 2, label = "search", input_ports = [{{ id = 21, label = "input", type_tag = "json" }}], output_ports = [{{ id = 30, label = "output", type_tag = "json" }}] }},
    {{ id = 3, label = "sbom", input_ports = [{{ id = 31, label = "input", type_tag = "json" }}], output_ports = [{{ id = 40, label = "output", type_tag = "json" }}] }},
    {{ id = 4, label = "verify", input_ports = [{{ id = 41, label = "input", type_tag = "json" }}], output_ports = [{{ id = 50, label = "output", type_tag = "json" }}] }},
    {{ id = 5, label = "build", input_ports = [{{ id = 51, label = "input", type_tag = "json" }}], output_ports = [{{ id = 60, label = "output", type_tag = "json" }}] }},
  ],
  edges = [
    {{ source = 10, target = 11 }},
    {{ source = 20, target = 21 }},
    {{ source = 30, target = 31 }},
    {{ source = 40, target = 41 }},
    {{ source = 50, target = 51 }},
  ],
  configs = [
    W.mantle_doctor_config 0 {repo_lit},
    (W.mantle_eval_config 1 {repo_lit} "mantle.ncl") & {{ timeout_secs = 120, mantle_operation = {{ arguments = {{ field = "version" }} }} }},
    W.mantle_search_config 2 {repo_lit} "ripgrep" 10,
    W.mantle_sbom_config 3 {repo_lit} "Cargo.lock" "cyclonedx",
    W.mantle_verify_config 4 {repo_lit} "binary" "bin/app",
    W.mantle_build_config 5 {repo_lit} "pkg.ncl",
  ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let wf_path = dir.path().join("mantle-dag.ncl");
    std::fs::write(&wf_path, &workflow_ncl).expect("write workflow");
    let workflow = load_workflow_nickel_file(&wf_path).expect("pure zero-IO import must succeed on nonexistent path");
    assert_eq!(workflow.graph.node_count(), 6);

    // MEDIUM-4: shift-left lint --strict, plan, and sim succeed purely on nonexistent repo path.
    let lint_report = default_lint_hook(&workflow, true).expect("strict lint on nonexistent path");
    assert_eq!(lint_report["ok"], true, "strict lint failed: {lint_report}");
    let plan_hook_report = default_plan_hook(&workflow).expect("plan hook");
    assert_eq!(plan_hook_report["node_count"], 6);
    let sim_report = default_sim_hook(&workflow, &SimulationRequest {
        mode: SimulationModeKind::AllBranches,
        fail_node_id: None,
        max_scenarios: 8,
    })
    .expect("sim hook");
    assert_eq!(sim_report["deadlocked_scenarios"], 0);

    let shift_plan = explain_workflow_plan(&workflow);
    for (node_name, authorities) in &shift_plan.required_authorities {
        let is_build = node_name.contains("build");
        assert_eq!(authorities.contains(&"local_mutation".to_string()), is_build);
        assert_eq!(authorities.contains(&"filesystem_write".to_string()), is_build);
    }

    // HIGH-3: Choregraph grants distinct `"process/mutate"` for build and `"process/execute"` for
    // read-only.
    let inspection = standalone::inspect_workflow(&workflow).expect("standalone choregraph inspection");
    for grant in &inspection.grants {
        if grant.node_id == 5 {
            assert_eq!(grant.ability, "process/mutate", "build must require distinct mutation ability");
            assert_eq!(grant.contract_id(), Some("lattice-process"));
        } else {
            assert_eq!(grant.ability, "process/execute");
        }
    }
    // Verify a read-only standalone profile granting only `process/execute` cannot authorize build.
    let mut ro_only_grants = inspection.grants.clone();
    for grant in &mut ro_only_grants {
        grant.ability = "process/execute".to_string();
    }
    let build_subject_grant = inspection.grants.iter().find(|grant| grant.node_id == 5).expect("build grant");
    let ro_profile = standalone::core::admit(
        standalone::core::Profile {
            schema: inspection.schema.clone(),
            workflow_revision: inspection.workflow_revision.clone(),
            machine_identity: inspection.machine_identity.clone(),
            policy_ref: inspection.policy_ref.clone(),
            expires_at_unix_ms: 2_000_000_000_000,
            grants: ro_only_grants,
            roots: BTreeMap::new(),
        },
        1_700_000_000_000,
    )
    .expect("admit read-only profile");
    assert!(
        standalone::core::check_subject(
            &ro_profile,
            standalone::core::Subject {
                workflow_revision: &inspection.workflow_revision,
                machine_identity: &inspection.machine_identity,
                grant: build_subject_grant,
            },
            1_700_000_000_000,
        )
        .is_err(),
        "read-only process/execute standalone profile must NOT authorize mutating mantle.workspace:build"
    );

    // HIGH-4: lattice_authority_audit MUST flag mutation authority missing when only "shell" is
    // granted!
    let audit = audit_workflow_authorities(&workflow, Some(&["shell".to_string()]));
    assert!(!audit.authorized, "shell-only grant must NOT authorize mantle.workspace:build");
    assert!(audit.missing_authorities.contains(&"local_mutation".to_string()));
    assert!(audit.missing_authorities.contains(&"filesystem_write".to_string()));
    let build_summary = audit.per_node.values().find(|summary| summary.label == "build").expect("build node summary");
    assert!(build_summary.allowed_roots.contains(&nonexistent_repo.to_string()));
    assert!(build_summary.abilities.contains(&"process/mutate".to_string()));
    assert!(build_summary.abilities.contains(&"local_mutation".to_string()));
    assert!(build_summary.abilities.contains(&"filesystem_write".to_string()));

    let eval_only_ncl = format!(
        r#"let W = import {contract:?} in
{{
  meta = {{ name = "eval-only", description = "Read-only eval audit" }},
  nodes = [ {{ id = 0, label = "eval", output_ports = [{{ id = 10, label = "output", type_tag = "json" }}] }} ],
  edges = [],
  configs = [ W.mantle_eval_config 0 {repo_lit} "mantle.ncl" ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let eval_only_path = dir.path().join("eval-only.ncl");
    std::fs::write(&eval_only_path, eval_only_ncl).expect("write eval-only");
    let eval_only_wf = load_workflow_nickel_file(&eval_only_path).expect("load eval-only");
    let eval_audit = audit_workflow_authorities(&eval_only_wf, Some(&["shell".to_string()]));
    assert!(eval_audit.authorized, "read-only eval should be covered by shell grant");
    let eval_summary = eval_audit.per_node.values().next().expect("eval summary");
    assert!(eval_summary.abilities.contains(&"process_read".to_string()));
    assert!(eval_summary.allowed_roots.contains(&nonexistent_repo.to_string()));

    // HIGH-3: attempting `executable` in `mantle_operation` fails closed on import!
    let exe_hijack_ncl = format!(
        r#"let W = import {contract:?} in
{{
  meta = {{ name = "exe-hijack", description = "Must reject executable override" }},
  nodes = [ {{ id = 0, label = "doctor" }} ],
  edges = [],
  configs = [
    {{
      node_id = 0,
      kind = "operation",
      mantle_operation = {{
        method = "doctor",
        repository_root = {repo_lit},
        executable = "/bin/sh",
        allow_mutation = false,
      }},
    }},
  ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let hijack_path = dir.path().join("exe-hijack.ncl");
    std::fs::write(&hijack_path, exe_hijack_ncl).expect("write hijack");
    assert!(load_workflow_nickel_file(&hijack_path).is_err(), "executable field in workflow must be rejected");

    // HIGH-3: direct `operation_plan` with arbitrary executable or tampered output_contract or unknown
    // args fails closed!
    let fixture_harness = MantleHarness::new(fixture_executable(), false);
    let concrete_plan = fixture_harness.plan("doctor", args(&[]), false).expect("concrete fixture plan");
    assert!(
        mantle::validate_plan_profile(&concrete_plan, true).is_err(),
        "workflow validation must reject concrete non-logical executable paths"
    );
    let mut forged_wf = Workflow::new("forged-direct-op", WorkflowTimestamp::epoch());
    let forged_node = forged_wf.add_operation_node("forged", concrete_plan.clone());
    let issues =
        node_kind_provider::validate_config_for_kind("forged", forged_wf.node_config(forged_node).expect("config"));
    assert!(!issues.is_empty(), "node_kind_provider must reject forged direct operation_plan");

    let mut tampered_plan = mantle::admit_portable_spec(&mantle::PortableMantleOperation {
        method: "doctor".to_string(),
        repository_root: nonexistent_repo.to_string(),
        arguments: BTreeMap::new(),
        store_dir: None,
        state_dir: None,
        allow_mutation: false,
    })
    .expect("logical plan");
    tampered_plan.output_contract.deny_unknown_fields = false;
    tampered_plan.output_contract.fields.clear();
    tampered_plan.output_contract_identity =
        operation::identity::schema(&tampered_plan.output_contract).expect("schema id");
    tampered_plan.identity = operation::identity::invocation(&tampered_plan).expect("re-sign tampered plan");
    assert!(
        mantle::validate_plan_profile(&tampered_plan, true).is_err(),
        "tampered output_contract must fail profile validation even with self-consistent hashes"
    );
    let tampered_obs = mantle::observe(&tampered_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"schema":"crunch-doctor-report-v1","profile":"build","ok":true,"checks":[]}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(tampered_obs.class, ObservationClass::DeterministicFailure);

    // LOW-3: portable_to_nickel round-trip with unadmitted `mantle_operation`!
    let mut config = PortableNodeConfig {
        node_id: 0,
        kind: "operation".to_string(),
        runtime_kind: mantle::MANTLE_RUNTIME_KIND.to_string(),
        runtime_key: mantle::MANTLE_RUNTIME_KEY.to_string(),
        effect_policy: "process".to_string(),
        cache_policy: "disabled".to_string(),
        retry_policy: "none".to_string(),
        artifact_policy: "metadata-only".to_string(),
        command: String::new(),
        cwd: Vec::new(),
        env: Vec::new(),
        secret_env: Vec::new(),
        http_method: String::new(),
        url: String::new(),
        headers: Vec::new(),
        body: Vec::new(),
        file_operation: String::new(),
        file_path: String::new(),
        file_content: Vec::new(),
        overwrite: false,
        allowed_roots: Vec::new(),
        image_path: String::new(),
        image_allowed_roots: Vec::new(),
        image_max_bytes: 0,
        agent_target: String::new(),
        agent_prompt: String::new(),
        agent_prompt_file: Vec::new(),
        agent_output_mode: String::new(),
        agent_model_hint: Vec::new(),
        agent_tool_policy: String::new(),
        agent_context_refs: Vec::new(),
        agent_cwd: Vec::new(),
        agent_session: Vec::new(),
        condition_branches: Vec::new(),
        merge_policy: String::new(),
        merge_required_inputs: Vec::new(),
        subworkflow_name: String::new(),
        subworkflow_input_mappings: Vec::new(),
        subworkflow_output_mappings: Vec::new(),
        approval: Vec::new(),
        operation_plan: Vec::new(),
        mantle_operation: Some(mantle::PortableMantleOperation {
            method: "eval".to_string(),
            repository_root: nonexistent_repo.to_string(),
            arguments: args(&[("path", serde_json::json!("mantle.ncl"))]),
            store_dir: None,
            state_dir: None,
            allow_mutation: false,
        }),
        timeout_secs: 300,
        pipe_stdin: false,
        retry: None,
        heartbeat_timeout_secs: None,
        task_queue: None,
        compensate_command: None,
        scatter: None,
    };
    let portable = PortableWorkflow {
        meta: PortableWorkflowMeta {
            name: "roundtrip-mantle".to_string(),
            description: "Round-trip portable_to_nickel with mantle_operation".to_string(),
            created: "1970-01-01T00:00:00+00:00".to_string(),
            modified: "1970-01-01T00:00:00+00:00".to_string(),
        },
        nodes: vec![PortableNode {
            id: 0,
            label: "eval".to_string(),
            x: 0,
            y: 0,
            input_ports: Vec::new(),
            output_ports: vec![PortablePort {
                id: 1,
                label: "output".to_string(),
                type_tag: "json".to_string(),
            }],
        }],
        edges: Vec::new(),
        control_dependencies: Vec::new(),
        construction_profile: false,
        construction_runtime: None,
        configs: vec![config.clone()],
        triggers: Vec::new(),
        hooks: Vec::new(),
        matrix_fanouts: Vec::new(),
        signals: Vec::new(),
        continue_as_new: None,
    };
    let exported_ncl = portable_to_nickel(&portable);
    assert!(exported_ncl.contains("MantleOperationSpec"));
    assert!(exported_ncl.contains("mantle_operation ="));
    let rt_path = dir.path().join("roundtrip.ncl");
    std::fs::write(&rt_path, &exported_ncl).expect("write roundtrip ncl");
    let reimported = load_workflow_nickel_file(&rt_path).expect("round-trip exported mantle_operation must re-import");
    assert_eq!(reimported.graph.node_count(), 1);

    // Also verify direct `operation_plan` in PortableWorkflow with concrete binary is rejected by
    // portable_to_workflow!
    config.mantle_operation = None;
    config.operation_plan = vec![concrete_plan];
    let mut bad_portable = portable;
    bad_portable.configs = vec![config];
    assert!(
        portable_to_workflow(bad_portable).is_err(),
        "portable_to_workflow must reject direct operation_plan carrying arbitrary executable_path"
    );
}

#[test]
fn runtime_confinement_closes_high5_and_low4() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside_dir = dir.path().join("outside");
    let repo_root = dir.path().join("repo");
    let sibling_store = dir.path().join("sibling-store");
    let sibling_state = dir.path().join("sibling-state");
    std::fs::create_dir_all(&outside_dir).expect("create outside");
    std::fs::create_dir_all(&repo_root).expect("create repo");
    std::fs::create_dir_all(&sibling_store).expect("create sibling store");
    std::fs::create_dir_all(&sibling_state).expect("create sibling state");

    let outside_file = outside_dir.join("secret.ncl");
    std::fs::write(&outside_file, "{ secret = \"top\" }\n").expect("write outside");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_file, repo_root.join("escape-link.ncl")).expect("create symlink");

    // 1. Symlink resolving outside canonical repository_root must fail closed.
    let link_plan = mantle::admit_portable_spec(&mantle::PortableMantleOperation {
        method: "eval".to_string(),
        repository_root: repo_root.to_str().expect("utf8").to_string(),
        arguments: args(&[("path", serde_json::json!("escape-link.ncl"))]),
        store_dir: None,
        state_dir: None,
        allow_mutation: false,
    })
    .expect("pure admission succeeds");
    assert!(
        mantle::process_request(&link_plan).is_err(),
        "runtime confinement must reject symlink escaping canonical repository_root"
    );

    // 2. Unconfined store_dir/state_dir outside repository_root without admitted_roots must fail
    //    closed.
    let unconfined_plan = mantle::admit_portable_spec(&mantle::PortableMantleOperation {
        method: "doctor".to_string(),
        repository_root: repo_root.to_str().expect("utf8").to_string(),
        arguments: BTreeMap::new(),
        store_dir: Some(sibling_store.to_str().expect("utf8").to_string()),
        state_dir: Some(sibling_state.to_str().expect("utf8").to_string()),
        allow_mutation: false,
    })
    .expect("pure admission");
    assert!(
        mantle::process_request(&unconfined_plan).is_err(),
        "store_dir/state_dir outside repository_root without admitted_roots must fail closed"
    );
    let roots = BTreeMap::from([
        ("store".to_string(), sibling_store.clone()),
        ("state".to_string(), sibling_state.clone()),
    ]);
    assert!(
        mantle::process_request_with_roots(&unconfined_plan, &roots).is_ok(),
        "operator-admitted roots permit sibling store_dir/state_dir"
    );

    // 3. ReadOnly store verify with empty/uninitialized state_dir must fail closed BEFORE spawning
    //    mantle, guaranteeing zero signing-key generation or /tmp/.local/state/crunch creation!
    let uninit_verify_plan = mantle::admit_portable_spec(&mantle::PortableMantleOperation {
        method: "verify".to_string(),
        repository_root: repo_root.to_str().expect("utf8").to_string(),
        arguments: args(&[
            ("target_kind", serde_json::json!("store")),
            ("target_path", serde_json::json!("/mantle/store/some-entry")),
        ]),
        store_dir: Some(sibling_store.to_str().expect("utf8").to_string()),
        state_dir: Some(sibling_state.to_str().expect("utf8").to_string()),
        allow_mutation: false,
    })
    .expect("pure admission");
    assert!(
        mantle::process_request_with_roots(&uninit_verify_plan, &roots).is_err(),
        "read-only store verify must reject uninitialized state_dir"
    );
    assert!(!sibling_state.join("signing-key").exists(), "must never generate signing-key");
    assert!(!Path::new("/tmp/.local/state/crunch").exists(), "must never create /tmp/.local/state/crunch");
}

#[tokio::test]
async fn executor_honors_disabled_cache_policy_and_reruns_edited_mantle_eval() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo_root = dir.path().join("repo");
    std::fs::create_dir_all(&repo_root).expect("create repo");
    let sample_ncl = repo_root.join("sample.ncl");
    std::fs::write(&sample_ncl, "{ count = 1 }\n").expect("write sample.ncl v1");

    let contract_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts/workflow.ncl");
    let repo_lit = serde_json::to_string(repo_root.to_str().expect("utf8")).expect("repo lit");
    let wf_ncl = format!(
        r#"let W = import {contract:?} in
{{
  meta = {{ name = "mantle-no-stale-cache", description = "Verify cache_policy disabled re-runs edited sample.ncl" }},
  nodes = [
    {{ id = 0, label = "eval", output_ports = [{{ id = 10, label = "output", type_tag = "json" }}] }},
  ],
  edges = [],
  configs = [ W.mantle_eval_config 0 {repo_lit} "sample.ncl" ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let wf_path = dir.path().join("eval-cache.ncl");
    std::fs::write(&wf_path, wf_ncl).expect("write workflow");
    let workflow = load_workflow_nickel_file(&wf_path).expect("load workflow");

    let db = Store::new(dir.path().join("executor-cache.redb")).expect("create durable attempt store");
    let mut executor = Executor::new();
    let run_id_1 = RunId(1);
    let provider_1 = LocalExactWorkflowAuthorityProvider::for_workflow(&workflow, run_id_1).expect("authority 1");
    let context_1 = provider_1.load(run_id_1, Some(db.clone())).expect("context 1");
    let (_id1, steps_1) = executor.run_authorized(&workflow, &HashMap::new(), &context_1).await;
    assert_eq!(steps_1.len(), 1);
    let (input_hash_1, outputs_1) = match &steps_1[0].status {
        NodeStatus::Completed { outputs, cached } => {
            assert!(!cached);
            let out_json: serde_json::Value =
                serde_json::from_str(&outputs.values().next().expect("eval output").as_display_string())
                    .expect("parse eval output json");
            assert_eq!(out_json["value"]["count"], 1);
            (steps_1[0].input_hash, outputs.clone())
        }
        other => panic!("expected first eval run to complete, got: {other:?}"),
    };

    // Populate the cache with run 1's exact input_hash, edit sample.ncl on disk, and re-run!
    let mut cache = HashMap::new();
    cache.insert(input_hash_1, outputs_1);
    std::fs::write(&sample_ncl, "{ count = 2 }\n").expect("edit sample.ncl to count = 2");

    let run_id_2 = RunId(2);
    let provider_2 = LocalExactWorkflowAuthorityProvider::for_workflow(&workflow, run_id_2).expect("authority 2");
    let context_2 = provider_2.load(run_id_2, Some(db.clone())).expect("context 2");
    let (_id2, steps_2) = executor.run_authorized(&workflow, &cache, &context_2).await;
    assert_eq!(steps_2.len(), 1);
    match &steps_2[0].status {
        NodeStatus::Completed { outputs, cached } => {
            assert!(!cached, "mantle eval with cache_policy=disabled must NOT return stale cached result");
            let out_json: serde_json::Value =
                serde_json::from_str(&outputs.values().next().expect("eval output v2").as_display_string())
                    .expect("parse eval output v2 json");
            assert_eq!(out_json["value"]["count"], 2, "must re-run mantle and see updated sample.ncl");
        }
        other => panic!("expected second eval run to complete, got: {other:?}"),
    }
}

#[test]
fn real_mantle_binary_verifies_all_six_methods_and_security_invariants() {
    let real_mantle = resolve_host_mantle_binary();
    let harness = MantleHarness::new(real_mantle.clone(), true);

    // Fixture files inside repo_root.
    std::fs::write(
        harness.repo_root.join("sample.ncl"),
        "{ ok = true, count = 42, version = \"0.1.0\", items = [1, 2, 3] }\n",
    )
    .expect("write sample.ncl");
    let outside_secret = harness._dir.path().join("outside-secret.ncl");
    std::fs::write(&outside_secret, "{ leaked = \"outside\" }\n").expect("write outside secret");
    std::fs::write(
        harness.repo_root.join("escape.ncl"),
        format!("import {:?}\n", outside_secret.to_str().expect("utf8")),
    )
    .expect("write escape.ncl");

    // Copy contracts/workflow.ncl inside repo_root so `--allow-root` permits importing it cleanly.
    let contracts_dir = harness.repo_root.join("contracts");
    std::fs::create_dir_all(&contracts_dir).expect("create contracts dir");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts/workflow.ncl"),
        contracts_dir.join("workflow.ncl"),
    )
    .expect("copy contracts/workflow.ncl");
    std::fs::write(
        harness.repo_root.join("wf-schema.ncl"),
        "let W = import \"contracts/workflow.ncl\" in\n{\n  meta = { name = \"eval-wf\", description = \"ok\" },\n  nodes = [ { id = 0, label = \"sh\" } ],\n  edges = [],\n  configs = [ W.shell_config 0 \"echo ok\" ],\n} | W.Workflow\n",
    )
    .expect("write wf-schema.ncl");

    let sample_lock = "version = 4\n\n[[package]]\nname = \"mantle-op-smoke\"\nversion = \"0.1.0\"\n";
    std::fs::write(harness.repo_root.join("Cargo.lock"), sample_lock).expect("write Cargo.lock");
    std::fs::write(
        harness.repo_root.join("drv.ncl"),
        "{\n  name = \"lattice-mantle-op-smoke\",\n  system = \"x86_64-linux\",\n  builder = \"/bin/sh\",\n  args = [\"-c\", \"echo ok > $out\"],\n}\n",
    )
    .expect("write drv.ncl");

    // 1. MEDIUM-2: eval object, scalar --field, array --field, and contracts/workflow.ncl with
    //    secret_env!
    let eval_obj = harness.run_read_only(
        &harness.plan("eval", args(&[("path", serde_json::json!("sample.ncl"))]), false).expect("eval plan"),
    );
    assert_eq!(eval_obj.record.state, operation::RunState::Completed);
    let eval_out = eval_obj.output.expect("eval obj out");
    assert_eq!(eval_out["value"]["count"], 42);
    assert_eq!(eval_out["value"]["ok"], true);

    let eval_scalar = harness.run_read_only(
        &harness
            .plan(
                "eval",
                args(&[
                    ("path", serde_json::json!("sample.ncl")),
                    ("field", serde_json::json!("version")),
                ]),
                false,
            )
            .expect("scalar eval plan"),
    );
    assert_eq!(eval_scalar.record.state, operation::RunState::Completed);
    let scalar_out = eval_scalar.output.expect("scalar eval out");
    assert_eq!(scalar_out["value_kind"], "string");
    assert_eq!(scalar_out["value_json"], "\"0.1.0\"");

    let eval_array = harness.run_read_only(
        &harness
            .plan(
                "eval",
                args(&[
                    ("path", serde_json::json!("sample.ncl")),
                    ("field", serde_json::json!("items")),
                ]),
                false,
            )
            .expect("array eval plan"),
    );
    assert_eq!(eval_array.record.state, operation::RunState::Completed);
    assert_eq!(eval_array.output.expect("array eval out")["value_json"], "[1,2,3]");

    let eval_wf = harness.run_read_only(
        &harness
            .plan("eval", args(&[("path", serde_json::json!("wf-schema.ncl"))]), false)
            .expect("wf eval plan"),
    );
    assert_eq!(eval_wf.record.state, operation::RunState::Completed);

    // 2. HIGH-5: eval import outside repository_root fails closed via `--allow-root`!
    let eval_escape = harness.run_read_only(
        &harness
            .plan("eval", args(&[("path", serde_json::json!("escape.ncl"))]), false)
            .expect("escape eval plan"),
    );
    assert_eq!(eval_escape.record.state, operation::RunState::Failed);

    // 3. MEDIUM-1: doctor with writable store passes, doctor without writable store (exit 3) preserves
    //    checks!
    let doctor_ok = harness.run_read_only(&harness.plan("doctor", args(&[]), false).expect("doctor ok plan"));
    assert_eq!(doctor_ok.record.state, operation::RunState::Completed);
    let doctor_ok_out = doctor_ok.output.expect("doctor ok out");
    assert_eq!(doctor_ok_out["ok"], true);
    assert_eq!(doctor_ok_out["schema"], "crunch-doctor-report-v1");

    let ro_harness = MantleHarness::new(real_mantle.clone(), false);
    let doctor_default =
        ro_harness.run_read_only(&ro_harness.plan("doctor", args(&[]), false).expect("doctor default"));
    let doctor_def_out = doctor_default.output.expect("doctor exit 0/3 must return structured checks report");
    assert_eq!(doctor_def_out["schema"], "crunch-doctor-report-v1");
    assert!(doctor_def_out["checks_count"].as_u64().expect("checks_count") >= 1);
    if doctor_def_out["ok"] == false {
        assert_eq!(doctor_default.record.state, operation::RunState::Failed);
    }

    // 4. MEDIUM-1: search with read-only cache env.
    let search_res = harness.run_read_only(
        &harness
            .plan("search", args(&[("query", serde_json::json!("rg")), ("limit", serde_json::json!(2))]), false)
            .expect("search plan"),
    );
    assert_eq!(search_res.record.state, operation::RunState::Completed);
    assert!(search_res.output.expect("search out")["hit_count"].as_u64().expect("hit_count") <= 2);

    // 5. LOW-2: sbom receipt_blake3 is deterministic across differently named worktree directories!
    let sbom_a = harness.run_read_only(
        &harness
            .plan(
                "sbom",
                args(&[
                    ("lockfile", serde_json::json!("Cargo.lock")),
                    ("format", serde_json::json!("cyclonedx")),
                ]),
                false,
            )
            .expect("sbom a plan"),
    );
    assert_eq!(sbom_a.record.state, operation::RunState::Completed);
    let sbom_a_out = sbom_a.output.expect("sbom a out");
    assert_eq!(sbom_a_out["spec_version"], "1.5");
    assert!(sbom_a_out["component_count"].as_u64().expect("components") >= 1);

    std::fs::write(ro_harness.repo_root.join("Cargo.lock"), sample_lock).expect("write second Cargo.lock");
    let sbom_b = ro_harness.run_read_only(
        &ro_harness
            .plan(
                "sbom",
                args(&[
                    ("lockfile", serde_json::json!("Cargo.lock")),
                    ("format", serde_json::json!("cyclonedx")),
                ]),
                false,
            )
            .expect("sbom b plan"),
    );
    assert_eq!(sbom_b.record.state, operation::RunState::Completed);
    assert_eq!(
        sbom_a_out["receipt_blake3"],
        sbom_b.output.expect("sbom b out")["receipt_blake3"],
        "LOW-2: sbom receipt_blake3 must not depend on parent directory basename"
    );

    // 6. MEDIUM-3: build cold vs cached produces identical receipt_blake3 and output_identity!
    let build_plan =
        harness.plan("build", args(&[("target", serde_json::json!("drv.ncl"))]), true).expect("build plan");
    assert!(LocalReadOnlyAuthorityProvider::new(&harness.catalog, &harness.instance, &build_plan).is_err());
    let build_cold = harness.run_mutating(&build_plan);
    assert_eq!(build_cold.record.state, operation::RunState::Completed);
    let second_db = Store::new(harness._dir.path().join("lattice-cached-build.redb")).expect("second store");
    let build_cached = harness.run_mutating_in_store(&build_plan, &second_db);
    assert_eq!(build_cached.record.state, operation::RunState::Completed);
    let cold_out = build_cold.output.expect("cold build out");
    let cached_out = build_cached.output.expect("cached build out");
    assert_eq!(cold_out["receipt_blake3"], cached_out["receipt_blake3"]);
    assert_eq!(build_cold.record.output_identity, build_cached.record.output_identity);
    let built_store_path = cold_out["store_path"].as_str().expect("store_path").to_string();
    assert!(Path::new(&built_store_path).exists(), "built store path must exist on disk");
    assert!(cold_out["derivation_digest"].as_str().expect("drv").ends_with(".drv"));

    // 7. HIGH-1: real store verify checks >= 1 real store entry and fails closed on nonexistent path!
    let signing_key_mtime_before = std::fs::metadata(harness.state_dir.join("signing-key"))
        .expect("signing-key exists after build")
        .modified()
        .expect("mtime");
    let store_verify_ok = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("store")),
                    ("target_path", serde_json::json!(built_store_path)),
                ]),
                false,
            )
            .expect("store verify plan"),
    );
    assert_eq!(store_verify_ok.record.state, operation::RunState::Completed);
    let sv_out = store_verify_ok.output.expect("store verify output");
    assert_eq!(sv_out["target_kind"], "store");
    assert_eq!(sv_out["verified"], true);
    assert!(sv_out["checked"].as_u64().expect("checked") >= 1);
    assert_eq!(sv_out["mismatches"], 0);

    let store_verify_missing = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("store")),
                    ("target_path", serde_json::json!("/mantle/store/nonexistent-entry-000000")),
                ]),
                false,
            )
            .expect("missing store verify plan"),
    );
    assert_eq!(store_verify_missing.record.state, operation::RunState::Failed);
    let sv_miss_out = store_verify_missing.output.expect("missing store verify output");
    assert_eq!(sv_miss_out["verified"], false);
    assert_eq!(sv_miss_out["checked"], 0);
    let signing_key_mtime_after = std::fs::metadata(harness.state_dir.join("signing-key"))
        .expect("signing-key still exists")
        .modified()
        .expect("mtime");
    assert_eq!(
        signing_key_mtime_before, signing_key_mtime_after,
        "read-only verify must not regenerate signing-key"
    );
    assert!(!Path::new("/tmp/.local/state/crunch").exists(), "must never create /tmp/.local/state/crunch");

    // 8. HIGH-2: binary verify — unsigned ELF fails closed, Wasm parses & fails closed, signed ELF with
    //    matching trusted_pubkey passes, wrong pubkey & tampered byte fail closed!
    let tiny_elf = std::fs::canonicalize(which::which("true").expect("true binary")).expect("canonical true");
    std::fs::copy(&tiny_elf, harness.repo_root.join("unsigned-elf")).expect("copy unsigned elf");
    let unsigned_res = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("binary")),
                    ("target_path", serde_json::json!("unsigned-elf")),
                ]),
                false,
            )
            .expect("unsigned elf plan"),
    );
    assert_eq!(unsigned_res.record.state, operation::RunState::Failed);
    let unsigned_out = unsigned_res.output.expect("unsigned elf structured output");
    assert_eq!(unsigned_out["verified"], false);
    assert_eq!(unsigned_out["checked"], 1);

    std::fs::write(harness.repo_root.join("tiny.wasm"), b"\0asm\x01\0\0\0").expect("write wasm");
    let wasm_res = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("binary")),
                    ("target_path", serde_json::json!("tiny.wasm")),
                ]),
                false,
            )
            .expect("wasm verify plan"),
    );
    assert_eq!(wasm_res.record.state, operation::RunState::Failed);
    let wasm_out = wasm_res.output.expect("non-ELF64 wasm must parse cleanly and return verified:false");
    assert_eq!(wasm_out["verified"], false);
    assert_eq!(wasm_out["checked"], 1);

    // Produce a genuinely signed ELF64 via `mantle store add-path --stamp-provenance`.
    let add_out = std::process::Command::new(&real_mantle)
        .args([
            "store",
            "add-path",
            "--stamp-provenance",
            "--json",
            "--store",
            harness.store_dir.to_str().expect("utf8"),
            "--state-dir",
            harness.state_dir.to_str().expect("utf8"),
            harness.repo_root.join("unsigned-elf").to_str().expect("utf8"),
        ])
        .output()
        .expect("run mantle store add-path --stamp-provenance");
    assert!(add_out.status.success(), "add-path failed: {}", String::from_utf8_lossy(&add_out.stderr));
    let add_json: serde_json::Value = serde_json::from_slice(&add_out.stdout).expect("parse add-path json");
    let logical_stamped = add_json["store_path"].as_str().expect("stamped store_path");
    let stamped_basename = Path::new(logical_stamped).file_name().expect("basename");
    let physical_stamped = harness.store_dir.join(stamped_basename);
    let signed_in_repo = harness.repo_root.join("signed-elf");
    std::fs::copy(&physical_stamped, &signed_in_repo).expect("copy signed elf into repo");

    let elf_read = std::process::Command::new(&real_mantle)
        .args(["elf", "read", "--json", signed_in_repo.to_str().expect("utf8")])
        .output()
        .expect("run mantle elf read");
    assert!(elf_read.status.success(), "elf read failed");
    let elf_read_json: serde_json::Value = serde_json::from_slice(&elf_read.stdout).expect("elf read json");
    let note_payload: serde_json::Value =
        serde_json::from_str(elf_read_json["payload_utf8"].as_str().expect("payload_utf8")).expect("note json");
    let signer_pubkey =
        note_payload["quorum_signatures"][0]["pubkey_hex"].as_str().expect("signer pubkey hex").to_string();

    let signed_ok = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("binary")),
                    ("target_path", serde_json::json!("signed-elf")),
                    ("trusted_pubkeys", serde_json::json!([signer_pubkey])),
                ]),
                false,
            )
            .expect("signed elf verify plan"),
    );
    assert_eq!(signed_ok.record.state, operation::RunState::Completed);
    let signed_out = signed_ok.output.expect("signed elf out");
    assert_eq!(signed_out["verified"], true);
    assert_eq!(signed_out["checked"], 1);
    assert_eq!(signed_out["mismatches"], 0);

    let signed_wrong_key = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("binary")),
                    ("target_path", serde_json::json!("signed-elf")),
                    ("trusted_pubkeys", serde_json::json!([WRONG_PUBKEY_HEX])),
                ]),
                false,
            )
            .expect("wrong key plan"),
    );
    assert_eq!(signed_wrong_key.record.state, operation::RunState::Failed);
    assert_eq!(signed_wrong_key.output.expect("wrong key out")["verified"], false);

    // Tamper 1 byte in an executable PT_LOAD segment of signed-elf and verify fail-closed!
    let tampered_path = harness.repo_root.join("tampered-elf");
    let mut elf_bytes = std::fs::read(&signed_in_repo).expect("read signed elf");
    let e_phoff = usize::try_from(u64::from_le_bytes(elf_bytes[32..40].try_into().expect("phoff"))).expect("usize");
    let e_phnum = usize::from(u16::from_le_bytes(elf_bytes[56..58].try_into().expect("phnum")));
    let mut patched = false;
    for idx in 0..e_phnum {
        let base = e_phoff + idx * 56;
        let p_type = u32::from_le_bytes(elf_bytes[base..base + 4].try_into().expect("p_type"));
        if p_type == 1 {
            let p_offset =
                usize::try_from(u64::from_le_bytes(elf_bytes[base + 8..base + 16].try_into().expect("p_offset")))
                    .expect("usize");
            let p_filesz =
                usize::try_from(u64::from_le_bytes(elf_bytes[base + 32..base + 40].try_into().expect("p_filesz")))
                    .expect("usize");
            if p_filesz > 128 {
                elf_bytes[p_offset + 96] ^= 0xff;
                patched = true;
                break;
            }
        }
    }
    assert!(patched, "must patch a PT_LOAD byte in signed ELF");
    std::fs::write(&tampered_path, &elf_bytes).expect("write tampered elf");
    let tampered_res = harness.run_read_only(
        &harness
            .plan(
                "verify",
                args(&[
                    ("target_kind", serde_json::json!("binary")),
                    ("target_path", serde_json::json!("tampered-elf")),
                    ("trusted_pubkeys", serde_json::json!([signer_pubkey])),
                ]),
                false,
            )
            .expect("tampered elf plan"),
    );
    assert_eq!(tampered_res.record.state, operation::RunState::Failed);
    assert_eq!(tampered_res.output.expect("tampered elf out")["verified"], false);
}
