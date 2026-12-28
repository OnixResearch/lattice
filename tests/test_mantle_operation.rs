use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use lattice::agent_node::ProcessOutput;
use lattice::credentials::EnvironmentCredentialProvider;
use lattice::engine::runner;
use lattice::engine::workflow::NodeConfig;
use lattice::operation;
use lattice::operation::runtime::ObservationClass;
use lattice::operation::runtime::mantle;
use lattice::operation::shell::DirectRunRequest;
use lattice::operation::shell::LocalMutationAuthorityProvider;
use lattice::operation::shell::LocalReadOnlyAuthorityProvider;
use lattice::process::core::RuntimeConfig;
use lattice::shift_left::plan::explain_workflow_plan;
use lattice::store::Store;
use lattice::workflow_format::load_workflow_nickel_file;

struct FixedClock(i64);

impl operation::shell::Clock for FixedClock {
    fn observe_epoch_millis(&self) -> i64 {
        self.0
    }
}

struct MantleHarness {
    _dir: tempfile::TempDir,
    repo_root: PathBuf,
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
        let raw_instances = mantle::instance(&raw_catalog, &target).expect("build mantle instance");
        let instance_id = raw_instances.instances[0].id.clone();
        let catalog = operation::catalog::validate(raw_catalog).expect("validate catalog");
        let mut instances = operation::instance::validate(raw_instances, &catalog).expect("validate instances");
        let instance = instances.remove(&instance_id).expect("validated instance");
        let db = Store::new(dir.path().join("lattice.redb")).expect("store");
        Self {
            _dir: dir,
            repo_root,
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
        let authority =
            LocalReadOnlyAuthorityProvider::new(&self.catalog, &self.instance, plan).expect("read-only authority");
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
        let authority =
            LocalMutationAuthorityProvider::new(&self.catalog, &self.instance, plan).expect("mutation authority");
        let process = RuntimeConfig::default();
        let credentials = EnvironmentCredentialProvider::from_current_env(&[]);
        operation::shell::run_direct(DirectRunRequest {
            store: &self.db,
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
    assert_eq!(output["derivation_digest"], "/mantle/store/fixture-target.drv");
    assert!(output["blake3"].as_str().expect("blake3").starts_with("b3:"));
    assert!(output["receipt"].is_object());
    assert!(output["receipt_blake3"].as_str().expect("receipt_blake3").starts_with("b3:"));
}

#[test]
fn fixture_executes_all_read_only_mantle_methods_with_deterministic_receipts() {
    let harness = MantleHarness::new(fixture_executable(), false);

    let eval_plan = harness.plan("eval", args(&[("path", serde_json::json!("mantle.ncl"))]), false).expect("eval plan");
    let eval_res = harness.run_read_only(&eval_plan);
    assert_eq!(eval_res.record.state, operation::RunState::Completed);
    let eval_out = eval_res.output.expect("eval output");
    assert_eq!(eval_out["method"], "eval");
    assert_eq!(eval_out["value_kind"], "object");
    assert_eq!(eval_out["value"]["evaluated"], true);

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
    assert_eq!(verify_store.output.expect("store verify output")["verified"], true);

    let verify_bin_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("binary")),
                ("target_path", serde_json::json!("bin/app")),
            ]),
            false,
        )
        .expect("verify binary plan");
    let verify_bin = harness.run_read_only(&verify_bin_plan);
    assert_eq!(verify_bin.record.state, operation::RunState::Completed);
    let bin_out = verify_bin.output.expect("binary verify output");
    assert_eq!(bin_out["target_kind"], "binary");
    assert_eq!(bin_out["verified"], true);

    let raw_output = ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"status":"ok","evaluated":true}"#.to_vec(),
        stderr: Vec::new(),
    };
    let obs_first = mantle::observe(&eval_plan, &raw_output);
    let obs_second = mantle::observe(&eval_plan, &raw_output);
    assert_eq!(obs_first.output_identity, obs_second.output_identity);
    assert_eq!(
        obs_first.output.as_ref().expect("first")["receipt_blake3"],
        obs_second.output.as_ref().expect("second")["receipt_blake3"]
    );
}

#[test]
fn observation_fails_closed_on_nonzero_exit_malformed_json_and_prohibited_fields() {
    let harness = MantleHarness::new(fixture_executable(), false);
    let eval_plan = harness.plan("eval", args(&[("path", serde_json::json!("mantle.ncl"))]), false).expect("eval plan");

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
    assert!(malformed.output.is_none());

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
    let ok_lines = mantle::observe(&verify_store_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: b"OK abc-pkg  trusted_signatures=1/1\n1 checked, 0 mismatches\n".to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(ok_lines.class, ObservationClass::Completed);
    assert_eq!(ok_lines.output.expect("store lines")["verified"], true);

    let bad_lines = mantle::observe(&verify_store_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: b"MISSING abc-pkg\n1 checked, 1 mismatches\n".to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(bad_lines.class, ObservationClass::DeterministicFailure);

    let build_plan =
        harness.plan("build", args(&[("target", serde_json::json!("pkg.ncl"))]), true).expect("build plan");
    let failed_build = mantle::observe(&build_plan, &ProcessOutput {
        status_code: Some(0),
        stdout: br#"{"schema":"crunch-build-report-v1","counts":{"succeeded_total":0,"built_total":0,"cached_total":0,"failed_total":1},"outcomes":[],"failed":["x"]}"#.to_vec(),
        stderr: Vec::new(),
    });
    assert_eq!(failed_build.class, ObservationClass::DeterministicFailure);
}

#[test]
fn workflow_nickel_helpers_import_validate_and_audit_authorities() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    let contract_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts/workflow.ncl");
    let fixture_exe = fixture_executable();
    let repo_lit = serde_json::to_string(repo.to_str().expect("repo utf8")).expect("repo literal");
    let exe_lit = serde_json::to_string(fixture_exe.to_str().expect("exe utf8")).expect("exe literal");

    let workflow_ncl = format!(
        r#"let W = import {contract:?} in
let pin = {{ mantle_operation = {{ executable = {exe_lit} }} }} in
{{
  meta = {{
    name = "mantle-native-dag",
    description = "All six Mantle native operation helpers in one DAG",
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
    (W.mantle_doctor_config 0 {repo_lit}) & pin,
    (W.mantle_eval_config 1 {repo_lit} "mantle.ncl") & pin,
    (W.mantle_search_config 2 {repo_lit} "ripgrep" 10) & pin,
    (W.mantle_sbom_config 3 {repo_lit} "Cargo.lock" "cyclonedx") & pin,
    (W.mantle_verify_config 4 {repo_lit} "binary" "bin/app") & pin,
    (W.mantle_build_config 5 {repo_lit} "pkg.ncl") & pin,
  ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let wf_path = dir.path().join("mantle-dag.ncl");
    std::fs::write(&wf_path, &workflow_ncl).expect("write workflow");
    let workflow = load_workflow_nickel_file(&wf_path).expect("import mantle workflow");
    assert_eq!(workflow.graph.node_count(), 6);

    let plan = explain_workflow_plan(&workflow);
    assert_eq!(plan.node_count, 6);
    for (node_name, authorities) in &plan.required_authorities {
        let is_build = node_name.contains("build");
        assert!(authorities.contains(&"typed_operation".to_string()));
        assert!(authorities.contains(&"local_shell".to_string()));
        assert_eq!(
            authorities.contains(&"local_mutation".to_string()),
            is_build,
            "node {node_name} mutation authority mismatch: {authorities:?}"
        );
    }

    for node in workflow.graph.nodes() {
        let Some(NodeConfig::Operation(op_plan)) = workflow.node_config(node.id) else {
            panic!("expected operation node config for {}", node.label);
        };
        assert_eq!(op_plan.type_id, mantle::MANTLE_TYPE_ID);
        assert!(mantle::uses_runtime(op_plan));
    }

    let runner_build = runner::build_runner_plan(&workflow);
    assert!(runner_build.diagnostics.is_empty(), "unexpected runner diagnostics: {:?}", runner_build.diagnostics);
    let runner_plan = runner_build.plan.as_ref().expect("runner plan");
    let binding_diags = runner::validate_runtime_bindings(runner_plan, &runner::builtin_runtime_registry());
    assert!(binding_diags.is_empty(), "unexpected runtime binding diagnostics: {binding_diags:?}");

    let denied_build_ncl = format!(
        r#"let W = import {contract:?} in
{{
  meta = {{ name = "denied-build", description = "Build without allow_mutation fails closed" }},
  nodes = [ {{ id = 0, label = "build" }} ],
  edges = [],
  configs = [
    {{
      node_id = 0,
      kind = "operation",
      mantle_operation = {{
        method = "build",
        repository_root = {repo_lit},
        arguments = {{ target = "pkg.ncl" }},
        executable = {exe_lit},
        allow_mutation = false,
      }},
    }},
  ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let denied_path = dir.path().join("denied-build.ncl");
    std::fs::write(&denied_path, denied_build_ncl).expect("write denied build");
    assert!(
        load_workflow_nickel_file(&denied_path).is_err(),
        "build with allow_mutation=false must fail closed on import"
    );

    let traversal_ncl = format!(
        r#"let W = import {contract:?} in
{{
  meta = {{ name = "bad-eval", description = "Path traversal fails closed" }},
  nodes = [ {{ id = 0, label = "eval" }} ],
  edges = [],
  configs = [
    (W.mantle_eval_config 0 {repo_lit} "../escape.ncl") & {{ mantle_operation = {{ executable = {exe_lit} }} }},
  ],
}} | W.Workflow
"#,
        contract = contract_path.to_str().expect("contract utf8"),
    );
    let traversal_path = dir.path().join("bad-eval.ncl");
    std::fs::write(&traversal_path, traversal_ncl).expect("write bad eval");
    assert!(
        load_workflow_nickel_file(&traversal_path).is_err(),
        "eval path traversal must fail closed on import"
    );
}

fn resolve_host_mantle_binary() -> PathBuf {
    let primary = mantle::resolve_executable(None).expect("mantle executable on host");
    let supports_search = std::process::Command::new(&primary)
        .args(["search", "--help"])
        .output()
        .is_ok_and(|output| output.status.success());
    if supports_search {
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
fn real_mantle_binary_executes_eval_doctor_search_sbom_verify_and_build() {
    let real_mantle = resolve_host_mantle_binary();
    let harness = MantleHarness::new(real_mantle.clone(), true);

    std::fs::write(harness.repo_root.join("sample.ncl"), "{ ok = true, count = 42 }\n").expect("write sample.ncl");
    std::fs::write(
        harness.repo_root.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"mantle-op-smoke\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.lock");
    std::fs::write(
        harness.repo_root.join("drv.ncl"),
        "{\n  name = \"lattice-mantle-op-smoke\",\n  system = \"x86_64-linux\",\n  builder = \"/bin/sh\",\n  args = [\"-c\", \"echo ok > $out\"],\n}\n",
    )
    .expect("write drv.ncl");
    std::fs::copy(&real_mantle, harness.repo_root.join("mantle-copy")).expect("copy binary into repo");

    let eval_plan = harness
        .plan("eval", args(&[("path", serde_json::json!("sample.ncl"))]), false)
        .expect("real eval plan");
    let eval_res = harness.run_read_only(&eval_plan);
    assert_eq!(eval_res.record.state, operation::RunState::Completed);
    let eval_out = eval_res.output.expect("real eval output");
    assert_eq!(eval_out["value"]["count"], 42);
    assert_eq!(eval_out["value"]["ok"], true);

    let doctor_plan = harness.plan("doctor", args(&[]), false).expect("real doctor plan");
    let doctor_res = harness.run_read_only(&doctor_plan);
    assert_eq!(doctor_res.record.state, operation::RunState::Completed);
    let doctor_out = doctor_res.output.expect("real doctor output");
    assert_eq!(doctor_out["ok"], true);
    assert_eq!(doctor_out["schema"], "crunch-doctor-report-v1");

    let search_plan = harness
        .plan("search", args(&[("query", serde_json::json!("rg")), ("limit", serde_json::json!(2))]), false)
        .expect("real search plan");
    let search_res = harness.run_read_only(&search_plan);
    assert_eq!(search_res.record.state, operation::RunState::Completed);
    let search_out = search_res.output.expect("real search output");
    assert!(search_out["hit_count"].as_u64().expect("hit_count") <= 2);

    let sbom_plan = harness
        .plan(
            "sbom",
            args(&[
                ("lockfile", serde_json::json!("Cargo.lock")),
                ("format", serde_json::json!("cyclonedx")),
            ]),
            false,
        )
        .expect("real sbom plan");
    let sbom_res = harness.run_read_only(&sbom_plan);
    assert_eq!(sbom_res.record.state, operation::RunState::Completed);
    let sbom_out = sbom_res.output.expect("real sbom output");
    assert_eq!(sbom_out["spec_version"], "1.5");
    assert!(sbom_out["component_count"].as_u64().expect("component_count") >= 1);

    let build_plan = harness
        .plan("build", args(&[("target", serde_json::json!("drv.ncl"))]), true)
        .expect("real build plan");
    assert!(LocalReadOnlyAuthorityProvider::new(&harness.catalog, &harness.instance, &build_plan).is_err());
    let build_res = harness.run_mutating(&build_plan);
    assert_eq!(build_res.record.state, operation::RunState::Completed);
    let build_out = build_res.output.expect("real build output");
    let built_store_path = build_out["store_path"].as_str().expect("store_path").to_string();
    assert!(Path::new(&built_store_path).exists(), "built store path must exist on disk");
    assert!(build_out["derivation_digest"].as_str().expect("drv").ends_with(".drv"));
    assert!(build_out["blake3"].as_str().expect("blake3").starts_with("b3:"));

    let store_verify_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("store")),
                ("target_path", serde_json::json!(built_store_path)),
            ]),
            false,
        )
        .expect("real store verify plan");
    let store_verify_res = harness.run_read_only(&store_verify_plan);
    assert_eq!(store_verify_res.record.state, operation::RunState::Completed);
    let store_verify_out = store_verify_res.output.expect("real store verify output");
    assert_eq!(store_verify_out["target_kind"], "store");
    assert_eq!(store_verify_out["verified"], true);
    assert_eq!(store_verify_out["mismatches"], 0);

    let bin_verify_plan = harness
        .plan(
            "verify",
            args(&[
                ("target_kind", serde_json::json!("binary")),
                ("target_path", serde_json::json!("mantle-copy")),
            ]),
            false,
        )
        .expect("real binary verify plan");
    let bin_verify_res = harness.run_read_only(&bin_verify_plan);
    assert_eq!(bin_verify_res.record.state, operation::RunState::Completed);
    let bin_verify_out = bin_verify_res.output.expect("real binary verify output");
    assert_eq!(bin_verify_out["target_kind"], "binary");
    assert_eq!(bin_verify_out["checked"], 1);
}
