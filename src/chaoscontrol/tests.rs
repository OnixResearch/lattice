use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use super::Error;
use super::METHOD;
use super::REPEATABILITY_GATE_METHOD;
use super::REPEATABILITY_GATE_SCHEMA;
use super::RUNTIME_KEY;
use super::RUNTIME_KIND;
use super::SUMMARY_SCHEMA;
use super::TYPE_ID;
use super::route;
use super::worker;

struct Fixture {
    _root: tempfile::TempDir,
    repo_root: PathBuf,
    executable: PathBuf,
    kernel: PathBuf,
    kernel_blake3: String,
    initrd: PathBuf,
    initrd_blake3: String,
    output_dir: PathBuf,
    catalog_path: PathBuf,
    instances_path: PathBuf,
}

fn raw_blake3(bytes: &[u8]) -> String {
    format!("b3:{}", blake3::hash(bytes).to_hex())
}

fn nickel_literal(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(key, val)| format!("{} = {}", serde_json::to_string(key).unwrap(), nickel_literal(val)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        serde_json::Value::Array(values) => {
            format!("[{}]", values.iter().map(nickel_literal).collect::<Vec<_>>().join(","))
        }
        other => other.to_string(),
    }
}

fn write_executable(path: &Path) {
    std::fs::write(path, b"#!/bin/sh\nexit 0\n").expect("write executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod executable");
    }
}

fn make_fixture() -> Fixture {
    let root = tempfile::tempdir().expect("tempdir");
    let repo_root = root.path().join("repo");
    std::fs::create_dir(&repo_root).expect("repo dir");
    let executable = root.path().join("chaoscontrol-explore");
    write_executable(&executable);
    let kernel = root.path().join("vmlinux");
    let kernel_bytes = b"fake-deterministic-kernel-image";
    std::fs::write(&kernel, kernel_bytes).expect("kernel");
    let initrd = root.path().join("initrd.cpio");
    let initrd_bytes = b"fake-deterministic-initrd-archive";
    std::fs::write(&initrd, initrd_bytes).expect("initrd");
    let output_dir = root.path().join("run-output");

    let catalog = route::catalog(&executable).expect("catalog");
    let instances = route::instance(&catalog, &repo_root).expect("instance");
    let catalog_path = root.path().join("catalog.ncl");
    let instances_path = root.path().join("instances.ncl");
    std::fs::write(&catalog_path, nickel_literal(&serde_json::to_value(&catalog).expect("catalog json")))
        .expect("write catalog");
    std::fs::write(&instances_path, nickel_literal(&serde_json::to_value(&instances).expect("instances json")))
        .expect("write instances");

    Fixture {
        _root: root,
        repo_root,
        executable,
        kernel,
        kernel_blake3: raw_blake3(kernel_bytes),
        initrd,
        initrd_blake3: raw_blake3(initrd_bytes),
        output_dir,
        catalog_path,
        instances_path,
    }
}

fn valid_arguments_json(fixture: &Fixture) -> serde_json::Value {
    serde_json::json!({
        "branches": 4,
        "initrd": fixture.initrd.to_str().unwrap(),
        "initrd_blake3": fixture.initrd_blake3,
        "kernel": fixture.kernel.to_str().unwrap(),
        "kernel_blake3": fixture.kernel_blake3,
        "min_assertion_exercise": 2,
        "mode": "hybrid",
        "output_dir": fixture.output_dir.to_str().unwrap(),
        "quantum": 1000,
        "random_faults": true,
        "rounds": 10,
        "seed": 42,
        "ticks": 5000,
        "vms": 2,
    })
}

fn admit_fixture_plan(fixture: &Fixture, arguments: &serde_json::Value) -> crate::operation::InvocationPlan {
    crate::operation::cli::admit_plan(crate::operation::cli::PlanInput {
        catalog_path: &fixture.catalog_path,
        instances_path: &fixture.instances_path,
        instance_id: "chaoscontrol-explore",
        method: METHOD,
        arguments_json: &arguments.to_string(),
        executable_path: &fixture.executable,
    })
    .expect("admit plan")
}

fn clean_summary(fixture: &Fixture) -> serde_json::Value {
    serde_json::json!({
        "assertion_catalog_status": "accepted",
        "assertion_floor_failures": 0,
        "assertions_failed": 0,
        "assertions_passed": 12,
        "assertions_total": 12,
        "assertions_unexercised": 0,
        "bugs_found": 0,
        "collision_safe_assertion_evidence": true,
        "distinct_failing_assertions": 0,
        "exit_code": 0,
        "exploration_mode": "hybrid",
        "frontier_policy": "coverage_guided",
        "initrd_blake3": fixture.initrd_blake3,
        "kernel_blake3": fixture.kernel_blake3,
        "liveness_gaps_count": 0,
        "min_assertion_exercise": 2,
        "non_claims": [
            "bounded exploration proves absence of bugs only within explored schedules"
        ],
        "num_vms": 2,
        "outcome": "clean",
        "random_faults": true,
        "rounds_completed": 10,
        "schema": SUMMARY_SCHEMA,
        "seed": 42,
        "total_branches": 40,
        "total_edges": 1280
    })
}

fn process_output(status_code: Option<i32>, stdout: Vec<u8>) -> crate::agent_node::ProcessOutput {
    crate::agent_node::ProcessOutput {
        status_code,
        stdout,
        stderr: Vec::new(),
    }
}

fn revalidate_mutated_catalog(
    mut catalog: crate::operation::Catalog,
) -> Result<crate::operation::ValidatedCatalog, crate::operation::Error> {
    let definition = &mut catalog.types[0];
    definition.revision = crate::operation::identity::type_revision(definition).expect("revision");
    crate::operation::catalog::validate(catalog)
}

#[test]
fn canonical_catalog_passes_admission_and_requirements_validate() {
    let fixture = make_fixture();
    assert!(route::requirements().validate().is_ok());

    let catalog = route::catalog(&fixture.executable).expect("catalog");
    let validated = crate::operation::catalog::validate(catalog.clone()).expect("validate canonical catalog");
    assert!(validated.types.contains_key(TYPE_ID));

    let instances = route::instance(&catalog, &fixture.repo_root).expect("instance");
    let validated_instances = crate::operation::instance::validate(instances, &validated).expect("validate instance");
    assert!(validated_instances.contains_key("chaoscontrol-explore"));
}

#[test]
fn catalog_admission_rejects_mutated_capabilities_methods_requirements_and_bounds() {
    let fixture = make_fixture();
    let base = route::catalog(&fixture.executable).expect("catalog");

    let mut mutated_caps = base.clone();
    mutated_caps.types[0].capabilities.push(crate::operation::model::CapabilityClass::FileRead);
    assert!(revalidate_mutated_catalog(mutated_caps).is_err());

    let mut mutated_method_name = base.clone();
    mutated_method_name.types[0].methods[0].name = "explore".to_string();
    assert!(revalidate_mutated_catalog(mutated_method_name).is_err());

    let mut mutated_side_effect = base.clone();
    mutated_side_effect.types[0].methods[0].side_effect = crate::operation::model::SideEffectClass::Mutation;
    assert!(revalidate_mutated_catalog(mutated_side_effect).is_err());

    let mut mutated_network = base.clone();
    mutated_network.types[0].execution_requirements.network =
        crate::operation::backend::NetworkPosture::NetworkAllowlisted;
    assert!(revalidate_mutated_catalog(mutated_network).is_err());

    let mut mutated_bounds = base.clone();
    mutated_bounds.types[0].bounds.timeout_seconds = 120;
    assert!(revalidate_mutated_catalog(mutated_bounds).is_err());

    let mut mutated_creds = base;
    mutated_creds.types[0].credential_bindings.push(crate::operation::model::CredentialBinding {
        name: "extra".to_string(),
        required: false,
        allow_field: false,
    });
    assert!(revalidate_mutated_catalog(mutated_creds).is_err());
}

#[test]
fn process_request_builds_exact_argv_and_creates_private_output_dir() {
    let fixture = make_fixture();
    let mut args = valid_arguments_json(&fixture);
    args["bootstrap_budget"] = serde_json::json!(2048);
    args["max_frontier"] = serde_json::json!(64);
    args["memory_mb"] = serde_json::json!(512);
    args["extra_cmdline"] = serde_json::json!("console=ttyS0 panic=1");

    let plan = admit_fixture_plan(&fixture, &args);
    let request = worker::process_request(&plan).expect("process request");

    assert_eq!(request.program, fixture.executable.to_str().unwrap());
    assert_eq!(request.cwd.as_deref(), fixture.repo_root.to_str());
    assert!(request.env.is_empty());
    assert!(request.stdin.is_empty());
    assert_eq!(request.timeout_secs, route::BOUNDS.timeout_seconds);
    assert_eq!(request.output_limit_bytes, route::BOUNDS.output_bytes);
    assert_eq!(request.args, vec![
        "run",
        "--kernel",
        fixture.kernel.to_str().unwrap(),
        "--initrd",
        fixture.initrd.to_str().unwrap(),
        "--output",
        fixture.output_dir.to_str().unwrap(),
        "--seed",
        "42",
        "--vms",
        "2",
        "--rounds",
        "10",
        "--branches",
        "4",
        "--ticks",
        "5000",
        "--quantum",
        "1000",
        "--mode",
        "hybrid",
        "--min-assertion-exercise",
        "2",
        "--random-faults",
        "true",
        "--bootstrap-budget",
        "2048",
        "--max-frontier",
        "64",
        "--memory-mb",
        "512",
        "--extra-cmdline",
        "console=ttyS0 panic=1",
        "--json",
    ]);

    let metadata = std::fs::symlink_metadata(&fixture.output_dir).expect("output_dir created");
    assert!(metadata.is_dir());
    assert!(!metadata.file_type().is_symlink());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }
}

#[test]
fn process_request_omits_optional_flags_when_absent() {
    let fixture = make_fixture();
    let mut args = valid_arguments_json(&fixture);
    args["random_faults"] = serde_json::json!(false);
    args.as_object_mut().unwrap().remove("kernel_blake3");
    args.as_object_mut().unwrap().remove("initrd_blake3");

    let plan = admit_fixture_plan(&fixture, &args);
    let request = worker::process_request(&plan).expect("process request");

    assert!(!request.args.iter().any(|arg| arg == "--bootstrap-budget"));
    assert!(!request.args.iter().any(|arg| arg == "--max-frontier"));
    assert!(!request.args.iter().any(|arg| arg == "--memory-mb"));
    assert!(!request.args.iter().any(|arg| arg == "--extra-cmdline"));
    let rf_pos = request.args.iter().position(|arg| arg == "--random-faults").unwrap();
    assert_eq!(request.args[rf_pos + 1], "false");
    assert_eq!(request.args.last().map(String::as_str), Some("--json"));
}

#[cfg(unix)]
#[test]
fn process_request_refuses_symlinks_for_kernel_initrd_and_output_dir() {
    let fixture = make_fixture();

    let kernel_link = fixture._root.path().join("kernel.link");
    std::os::unix::fs::symlink(&fixture.kernel, &kernel_link).expect("symlink kernel");
    let mut args = valid_arguments_json(&fixture);
    args["kernel"] = serde_json::json!(kernel_link.to_str().unwrap());
    let plan = admit_fixture_plan(&fixture, &args);
    assert_eq!(worker::process_request(&plan), Err(Error::ArtifactUnavailable));

    let initrd_link = fixture._root.path().join("initrd.link");
    std::os::unix::fs::symlink(&fixture.initrd, &initrd_link).expect("symlink initrd");
    let mut args = valid_arguments_json(&fixture);
    args["initrd"] = serde_json::json!(initrd_link.to_str().unwrap());
    let plan = admit_fixture_plan(&fixture, &args);
    assert_eq!(worker::process_request(&plan), Err(Error::ArtifactUnavailable));

    let real_out = fixture._root.path().join("real-out");
    std::fs::create_dir(&real_out).expect("real out");
    let out_link = fixture._root.path().join("out.link");
    std::os::unix::fs::symlink(&real_out, &out_link).expect("symlink out");
    let mut args = valid_arguments_json(&fixture);
    args["output_dir"] = serde_json::json!(out_link.to_str().unwrap());
    let plan = admit_fixture_plan(&fixture, &args);
    assert_eq!(worker::process_request(&plan), Err(Error::UnsafeOutputDir));
}

#[test]
fn process_request_refuses_blake3_mismatch_and_traversal_and_invalid_ranges() {
    let fixture = make_fixture();

    let wrong_digest = raw_blake3(b"different-bytes");
    let mut bad_kernel_hash = valid_arguments_json(&fixture);
    bad_kernel_hash["kernel_blake3"] = serde_json::json!(wrong_digest);
    let plan = admit_fixture_plan(&fixture, &bad_kernel_hash);
    assert_eq!(worker::process_request(&plan), Err(Error::IdentityMismatch));

    let mut bad_initrd_hash = valid_arguments_json(&fixture);
    bad_initrd_hash["initrd_blake3"] = serde_json::json!(raw_blake3(b"other-initrd"));
    let plan = admit_fixture_plan(&fixture, &bad_initrd_hash);
    assert_eq!(worker::process_request(&plan), Err(Error::IdentityMismatch));

    let traversal_cases = [
        ("output_dir", serde_json::json!(format!("{}/../escape", fixture.repo_root.display()))),
        ("output_dir", serde_json::json!("relative/output")),
        ("kernel", serde_json::json!("relative/vmlinux")),
        ("vms", serde_json::json!(0)),
        ("vms", serde_json::json!(9)),
        ("rounds", serde_json::json!(0)),
        ("rounds", serde_json::json!(10_001)),
        ("branches", serde_json::json!(0)),
        ("branches", serde_json::json!(65)),
        ("ticks", serde_json::json!(0)),
        ("quantum", serde_json::json!(0)),
        ("min_assertion_exercise", serde_json::json!(1_001)),
        ("bootstrap_budget", serde_json::json!(99)),
        ("bootstrap_budget", serde_json::json!(1_000_001)),
        ("max_frontier", serde_json::json!(0)),
        ("max_frontier", serde_json::json!(513)),
        ("memory_mb", serde_json::json!(63)),
        ("memory_mb", serde_json::json!(1_025)),
        ("mode", serde_json::json!("unknown-mode")),
        ("seed", serde_json::json!(-1)),
        ("extra_cmdline", serde_json::json!("ok\ninjected")),
        ("extra_cmdline", serde_json::json!("a".repeat(513))),
        ("kernel_blake3", serde_json::json!("sha256:0000")),
    ];

    for (key, bad_value) in traversal_cases {
        let mut args = valid_arguments_json(&fixture);
        args[key] = bad_value;
        let plan = admit_fixture_plan(&fixture, &args);
        assert_eq!(
            worker::process_request(&plan),
            Err(Error::InvalidArguments),
            "expected InvalidArguments for key {key}"
        );
    }
}

#[test]
fn observe_accepts_clean_summary_and_computes_output_identity() {
    let fixture = make_fixture();
    let plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));
    let summary = clean_summary(&fixture);
    let stdout = serde_json::to_vec(&summary).expect("encode summary");

    let observation = worker::observe(&plan, &process_output(Some(0), stdout));
    assert_eq!(observation.class, crate::operation::runtime::ObservationClass::Completed);
    assert_eq!(observation.output, Some(summary.clone()));
    let expected_identity =
        crate::operation::identity::hash_value(crate::operation::runtime::OUTPUT_IDENTITY_DOMAIN, &summary)
            .expect("hash");
    assert_eq!(observation.output_identity, Some(expected_identity));
    assert!(observation.redacted);
}

#[test]
fn observe_fails_closed_on_nonzero_exit_tampered_summary_and_malformed_json() {
    let fixture = make_fixture();
    let plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));
    let clean_bytes = serde_json::to_vec(&clean_summary(&fixture)).expect("encode");

    for exit_code in [Some(1), Some(2), Some(3), None] {
        let obs = worker::observe(&plan, &process_output(exit_code, clean_bytes.clone()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "exit_code={exit_code:?} must fail"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }

    let malformed = worker::observe(&plan, &process_output(Some(0), b"{not-json".to_vec()));
    assert_eq!(malformed.class, crate::operation::runtime::ObservationClass::DeterministicFailure);

    type SummaryMutation = fn(&mut serde_json::Value);
    let mutations: [(&str, SummaryMutation); 16] = [
        ("bugs_found=1", |v| v["bugs_found"] = serde_json::json!(1)),
        ("distinct_failing_assertions=1", |v| {
            v["distinct_failing_assertions"] = serde_json::json!(1);
        }),
        ("liveness_gaps_count=1", |v| {
            v["liveness_gaps_count"] = serde_json::json!(1);
        }),
        ("assertion_floor_failures=1", |v| {
            v["assertion_floor_failures"] = serde_json::json!(1);
        }),
        ("assertions_failed=1", |v| {
            v["assertions_failed"] = serde_json::json!(1);
        }),
        ("assertions_total=0", |v| {
            v["assertions_total"] = serde_json::json!(0);
        }),
        ("collision_safe=false", |v| {
            v["collision_safe_assertion_evidence"] = serde_json::json!(false);
        }),
        ("catalog_status=rejected", |v| {
            v["assertion_catalog_status"] = serde_json::json!("rejected");
        }),
        ("exit_code=1", |v| v["exit_code"] = serde_json::json!(1)),
        ("outcome=failed", |v| v["outcome"] = serde_json::json!("failed")),
        ("wrong schema", |v| {
            v["schema"] = serde_json::json!("chaoscontrol.run-summary.v0");
        }),
        ("mismatched kernel_blake3", |v| {
            v["kernel_blake3"] = serde_json::json!(raw_blake3(b"other-kernel"));
        }),
        ("mismatched initrd_blake3", |v| {
            v["initrd_blake3"] = serde_json::json!(raw_blake3(b"other-initrd"));
        }),
        ("missing initrd_blake3 when pinned", |v| {
            v.as_object_mut().unwrap().remove("initrd_blake3");
        }),
        ("prohibited overclaim field", |v| {
            v["production_ready"] = serde_json::json!(true);
        }),
        ("missing required field", |v| {
            v.as_object_mut().unwrap().remove("seed");
        }),
    ];

    for (label, mutate) in mutations {
        let mut doc = clean_summary(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "tampered case '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }
}

#[test]
fn operation_plan_runtime_dispatch_and_workflow_dag_admission_succeed() {
    let fixture = make_fixture();
    let plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));

    assert_eq!(plan.type_id, TYPE_ID);
    assert_eq!(plan.runtime.kind, RUNTIME_KIND);
    assert_eq!(plan.runtime.key, RUNTIME_KEY);

    let credentials = crate::credentials::EnvironmentCredentialProvider::from_current_env(&[]);
    let prepared =
        crate::operation::runtime::prepare_process_request(&plan, &credentials, None).expect("prepare_process_request");
    assert_eq!(prepared.process.program, fixture.executable.to_str().unwrap());
    assert_eq!(prepared.process.args.first().map(String::as_str), Some("run"));

    let stdout = serde_json::to_vec(&clean_summary(&fixture)).expect("encode");
    let observed = crate::operation::runtime::classify_process_output(
        &plan,
        process_output(Some(0), stdout),
        &prepared.secret_values,
        None,
    )
    .expect("classify_process_output");
    assert_eq!(observed.class, crate::operation::runtime::ObservationClass::Completed);
    assert!(observed.output_identity.is_some());

    let (workflow, node_id) =
        crate::operation::promotion::workflow_for_plan(&plan, "chaoscontrol-smoke").expect("workflow_for_plan");
    let build = crate::engine::runner::build_runner_plan(&workflow);
    assert!(build.diagnostics.is_empty(), "build diagnostics: {:?}", build.diagnostics);
    let runner_plan = build.plan.expect("runner plan");
    assert_eq!(runner_plan.nodes.len(), 1);
    assert_eq!(runner_plan.nodes[0].id, node_id.0);
    assert_eq!(runner_plan.nodes[0].kind, "Operation");
    assert_eq!(runner_plan.nodes[0].runtime.kind, RUNTIME_KIND);
    assert_eq!(runner_plan.nodes[0].runtime.key, RUNTIME_KEY);

    assert!(matches!(
        crate::engine::runner::admit_runner_plan(&runner_plan),
        crate::engine::runner::RunnerAdmission::Accepted { .. }
    ));
    let binding_diags = crate::engine::runner::validate_runtime_bindings(
        &runner_plan,
        &crate::engine::runner::builtin_runtime_registry(),
    );
    assert!(binding_diags.is_empty(), "binding diagnostics: {binding_diags:?}");
    let policy_diags = crate::engine::runner::validate_runtime_policies(&runner_plan);
    assert!(policy_diags.is_empty(), "policy diagnostics: {policy_diags:?}");

    let validation = crate::workflow_validation::validate_workflow(&workflow);
    assert!(validation.is_empty(), "workflow validation diagnostics: {validation:?}");

    let defaults_map: BTreeMap<String, serde_json::Value> =
        serde_json::from_value(valid_arguments_json(&fixture)).expect("defaults map");
    let mut instances_with_defaults =
        route::instance(&route::catalog(&fixture.executable).unwrap(), &fixture.repo_root).unwrap();
    instances_with_defaults.instances[0].method_defaults.insert(METHOD.to_string(), defaults_map);
    let defaults_instances_path = fixture._root.path().join("instances-defaults.ncl");
    std::fs::write(&defaults_instances_path, nickel_literal(&serde_json::to_value(&instances_with_defaults).unwrap()))
        .expect("write instances with defaults");

    let plan_from_defaults = crate::operation::cli::admit_plan(crate::operation::cli::PlanInput {
        catalog_path: &fixture.catalog_path,
        instances_path: &defaults_instances_path,
        instance_id: "chaoscontrol-explore",
        method: METHOD,
        arguments_json: r#"{"seed": 99}"#,
        executable_path: &fixture.executable,
    })
    .expect("admit plan merging method_defaults and --arguments-json");
    assert_eq!(plan_from_defaults.arguments["seed"], serde_json::json!(99));
    assert_eq!(plan_from_defaults.arguments["vms"], serde_json::json!(2));
}

#[test]
fn plan_chaoscontrol_cli_matches_file_based_plan_and_fails_closed() {
    #[derive(clap::Parser)]
    struct TestCli {
        #[command(flatten)]
        args: crate::operation::cli::CommandArgs,
    }

    let fixture = make_fixture();
    let arguments = valid_arguments_json(&fixture);
    let expected_plan = admit_fixture_plan(&fixture, &arguments);

    let parsed = <TestCli as clap::Parser>::try_parse_from([
        "operation",
        "plan-chaoscontrol",
        "--executable",
        fixture.executable.to_str().unwrap(),
        "--repository-root",
        fixture.repo_root.to_str().unwrap(),
        "--arguments-json",
        &arguments.to_string(),
    ])
    .expect("parse plan-chaoscontrol args");
    let crate::operation::cli::Command::PlanChaoscontrol(plan_args) = parsed.args.command else {
        panic!("expected PlanChaoscontrol command");
    };

    let one_shot_plan = crate::operation::cli::admit_chaoscontrol_plan(&plan_args).expect("admit_chaoscontrol_plan");
    assert_eq!(one_shot_plan, expected_plan);

    let (workflow, _) =
        crate::operation::promotion::workflow_for_plan(&one_shot_plan, "chaoscontrol-one-shot").expect("promote");
    assert!(crate::workflow_validation::validate_workflow(&workflow).is_empty());

    let relative_root = crate::operation::cli::PlanChaoscontrolArgs {
        executable: fixture.executable.clone(),
        repository_root: PathBuf::from("relative/repo"),
        method: METHOD.to_string(),
        arguments_json: arguments.to_string(),
    };
    assert!(crate::operation::cli::admit_chaoscontrol_plan(&relative_root).is_err());

    let missing_args = crate::operation::cli::PlanChaoscontrolArgs {
        executable: fixture.executable.clone(),
        repository_root: fixture.repo_root.clone(),
        method: METHOD.to_string(),
        arguments_json: "{}".to_string(),
    };
    assert!(crate::operation::cli::admit_chaoscontrol_plan(&missing_args).is_err());

    let mut invalid_range = arguments.clone();
    invalid_range["vms"] = serde_json::json!(9);
    let bad_vms = crate::operation::cli::PlanChaoscontrolArgs {
        executable: fixture.executable.clone(),
        repository_root: fixture.repo_root.clone(),
        method: METHOD.to_string(),
        arguments_json: invalid_range.to_string(),
    };
    assert!(crate::operation::cli::admit_chaoscontrol_plan(&bad_vms).is_err());

    let non_exec = fixture._root.path().join("not-exec");
    std::fs::write(&non_exec, b"not executable").expect("write non-exec");
    let bad_exec = crate::operation::cli::PlanChaoscontrolArgs {
        executable: non_exec,
        repository_root: fixture.repo_root.clone(),
        method: METHOD.to_string(),
        arguments_json: arguments.to_string(),
    };
    assert!(crate::operation::cli::admit_chaoscontrol_plan(&bad_exec).is_err());

    #[cfg(unix)]
    {
        let repo_link = fixture._root.path().join("repo.link");
        std::os::unix::fs::symlink(&fixture.repo_root, &repo_link).expect("symlink repo");
        let symlink_root = crate::operation::cli::PlanChaoscontrolArgs {
            executable: fixture.executable.clone(),
            repository_root: repo_link,
            method: METHOD.to_string(),
            arguments_json: arguments.to_string(),
        };
        assert!(crate::operation::cli::admit_chaoscontrol_plan(&symlink_root).is_err());
    }
}

fn valid_repeatability_arguments_json(fixture: &Fixture) -> serde_json::Value {
    serde_json::json!({
        "bootstrap_budget": 5000,
        "branches": 4,
        "initrd": fixture.initrd.to_str().unwrap(),
        "initrd_blake3": fixture.initrd_blake3,
        "kernel": fixture.kernel.to_str().unwrap(),
        "kernel_blake3": fixture.kernel_blake3,
        "mode": "hybrid",
        "output_root": fixture.output_dir.to_str().unwrap(),
        "quantum": 1000,
        "random_faults": true,
        "rounds": 3,
        "seed": 42,
        "ticks": 2000,
        "vms": 2,
        "workload": "none",
    })
}

fn admit_repeatability_fixture_plan(
    fixture: &Fixture,
    arguments: &serde_json::Value,
) -> crate::operation::InvocationPlan {
    crate::operation::cli::admit_plan(crate::operation::cli::PlanInput {
        catalog_path: &fixture.catalog_path,
        instances_path: &fixture.instances_path,
        instance_id: "chaoscontrol-explore",
        method: REPEATABILITY_GATE_METHOD,
        arguments_json: &arguments.to_string(),
        executable_path: &fixture.executable,
    })
    .expect("admit repeatability plan")
}

fn clean_repeatability_receipt(fixture: &Fixture) -> serde_json::Value {
    serde_json::json!({
        "schema": REPEATABILITY_GATE_SCHEMA,
        "config": {
            "kernel": fixture.kernel.to_str().unwrap(),
            "initrd": fixture.initrd.to_str().unwrap(),
            "workload": "none",
            "extra_cmdline": "",
            "seed": 42,
            "rounds": 3,
            "branches": 4,
            "ticks": 2000,
            "bootstrap_budget": 5000,
            "vms": 2,
            "quantum": 1000,
            "mode": "hybrid",
            "random_faults": true
        },
        "first": {
            "output": format!("{}/none-first", fixture.output_dir.display()),
            "checkpoint_digest": raw_blake3(b"checkpoint-first"),
            "rounds": 3,
            "branches": 12,
            "operational_rounds": 0,
            "unavailable_rounds": 0
        },
        "second": {
            "output": format!("{}/none-second", fixture.output_dir.display()),
            "checkpoint_digest": raw_blake3(b"checkpoint-second"),
            "rounds": 3,
            "branches": 12,
            "operational_rounds": 0,
            "unavailable_rounds": 0
        },
        "verdict": {
            "verdict": "match"
        },
        "non_claims": [
            "The receipt compares two bounded runs of one recorded configuration."
        ]
    })
}

#[test]
fn catalog_declares_canonical_sorted_methods_and_rejects_dropping_one() {
    let fixture = make_fixture();
    let catalog = route::catalog(&fixture.executable).expect("catalog");
    let method_names: Vec<&str> = catalog.types[0].methods.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(method_names, vec![REPEATABILITY_GATE_METHOD, METHOD]);

    let mut dropped = catalog.clone();
    dropped.types[0].methods.pop();
    assert!(revalidate_mutated_catalog(dropped).is_err());

    let mut swapped = catalog;
    swapped.types[0].methods.swap(0, 1);
    assert!(revalidate_mutated_catalog(swapped).is_err());
}

#[test]
fn repeatability_gate_process_request_builds_exact_argv_and_refuses_existing_receipt() {
    let fixture = make_fixture();
    let mut args = valid_repeatability_arguments_json(&fixture);
    args["max_frontier"] = serde_json::json!(64);
    args["memory_mb"] = serde_json::json!(512);
    args["extra_cmdline"] = serde_json::json!("raft_bug=none");

    let plan = admit_repeatability_fixture_plan(&fixture, &args);
    let request = worker::process_request(&plan).expect("repeatability process request");
    let expected_receipt = format!("{}/repeatability-receipt.json", fixture.output_dir.display());

    assert_eq!(request.program, fixture.executable.to_str().unwrap());
    assert_eq!(request.cwd.as_deref(), fixture.repo_root.to_str());
    assert!(request.env.is_empty());
    assert!(request.stdin.is_empty());
    assert_eq!(request.args, vec![
        "repeatability-gate",
        "--kernel",
        fixture.kernel.to_str().unwrap(),
        "--initrd",
        fixture.initrd.to_str().unwrap(),
        "--workload",
        "none",
        "--output-root",
        fixture.output_dir.to_str().unwrap(),
        "--receipt",
        &expected_receipt,
        "--seed",
        "42",
        "--vms",
        "2",
        "--rounds",
        "3",
        "--branches",
        "4",
        "--ticks",
        "2000",
        "--quantum",
        "1000",
        "--mode",
        "hybrid",
        "--bootstrap-budget",
        "5000",
        "--random-faults",
        "true",
        "--max-frontier",
        "64",
        "--memory-mb",
        "512",
        "--extra-cmdline",
        "raft_bug=none",
        "--json",
    ]);

    let metadata = std::fs::symlink_metadata(&fixture.output_dir).expect("output_root created");
    assert!(metadata.is_dir());
    assert!(!metadata.file_type().is_symlink());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    // Pre-existing receipt file must be refused fail-closed.
    std::fs::write(&expected_receipt, b"{}").expect("write existing receipt");
    assert_eq!(worker::process_request(&plan), Err(Error::UnsafeOutputDir));

    // Symlink at receipt path (even dangling) must also be refused fail-closed.
    #[cfg(unix)]
    {
        std::fs::remove_file(&expected_receipt).expect("remove receipt");
        std::os::unix::fs::symlink("/nonexistent/target", &expected_receipt).expect("symlink receipt");
        assert_eq!(worker::process_request(&plan), Err(Error::UnsafeOutputDir));
    }
}

#[test]
fn repeatability_gate_process_request_omits_optional_extra_cmdline_and_rejects_bad_args() {
    let fixture = make_fixture();
    let mut args = valid_repeatability_arguments_json(&fixture);
    args["random_faults"] = serde_json::json!(false);
    let plan = admit_repeatability_fixture_plan(&fixture, &args);
    let request = worker::process_request(&plan).expect("repeatability process request");
    assert!(!request.args.iter().any(|arg| arg == "--max-frontier"));
    assert!(!request.args.iter().any(|arg| arg == "--memory-mb"));
    assert!(!request.args.iter().any(|arg| arg == "--extra-cmdline"));
    let rf_pos = request.args.iter().position(|arg| arg == "--random-faults").unwrap();
    assert_eq!(request.args[rf_pos + 1], "false");
    assert_eq!(request.args.last().map(String::as_str), Some("--json"));

    let bad_cases = [
        ("workload", serde_json::json!("")),
        ("workload", serde_json::json!("..")),
        ("workload", serde_json::json!("bad/slash")),
        ("workload", serde_json::json!("bad space")),
        ("workload", serde_json::json!("a".repeat(129))),
        ("output_root", serde_json::json!("relative/root")),
        ("output_root", serde_json::json!("/tmp/../escape")),
        ("bootstrap_budget", serde_json::json!(99)),
        ("max_frontier", serde_json::json!(0)),
        ("max_frontier", serde_json::json!(513)),
        ("memory_mb", serde_json::json!(63)),
        ("memory_mb", serde_json::json!(1_025)),
        ("mode", serde_json::json!("bogus")),
    ];
    for (key, bad_val) in bad_cases {
        let mut mutated = valid_repeatability_arguments_json(&fixture);
        mutated[key] = bad_val;
        let plan = admit_repeatability_fixture_plan(&fixture, &mutated);
        assert_eq!(worker::process_request(&plan), Err(Error::InvalidArguments), "key={key}");
    }
}

#[test]
fn repeatability_gate_observe_accepts_clean_match_and_fails_closed_on_divergence_or_operational_rounds() {
    let fixture = make_fixture();
    let plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));
    let receipt = clean_repeatability_receipt(&fixture);
    let stdout = serde_json::to_vec(&receipt).expect("encode receipt");

    let obs = worker::observe(&plan, &process_output(Some(0), stdout.clone()));
    assert_eq!(obs.class, crate::operation::runtime::ObservationClass::Completed);
    assert_eq!(obs.output, Some(receipt.clone()));
    let expected_identity =
        crate::operation::identity::hash_value(crate::operation::runtime::OUTPUT_IDENTITY_DOMAIN, &receipt)
            .expect("hash");
    assert_eq!(obs.output_identity, Some(expected_identity));
    assert!(obs.redacted);

    // Non-zero or missing exit status fails closed even with clean JSON.
    for exit_code in [Some(1), Some(2), Some(3), None] {
        let failed = worker::observe(&plan, &process_output(exit_code, stdout.clone()));
        assert_eq!(
            failed.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "exit_code={exit_code:?} must fail"
        );
        assert!(failed.output.is_none());
        assert!(failed.output_identity.is_none());
    }

    // Malformed JSON fails closed.
    let malformed = worker::observe(&plan, &process_output(Some(0), b"{bad".to_vec()));
    assert_eq!(malformed.class, crate::operation::runtime::ObservationClass::DeterministicFailure);

    type ReceiptMutation = fn(&mut serde_json::Value);
    let mutations: [(&str, ReceiptMutation); 15] = [
        ("wrong schema", |v| v["schema"] = serde_json::json!("chaoscontrol.explorer-repeatability-gate.v0")),
        ("verdict mismatch", |v| {
            v["verdict"] =
                serde_json::json!({"verdict": "mismatch", "round": 1, "branch": 0, "reason": "branch-digest"});
        }),
        ("verdict round-count-mismatch", |v| {
            v["verdict"] = serde_json::json!({"verdict": "round-count-mismatch", "first": 3, "second": 2});
        }),
        ("verdict operational", |v| {
            v["verdict"] = serde_json::json!({"verdict": "operational", "round": 1, "reason": "watchdog-firings"});
        }),
        ("verdict unavailable", |v| {
            v["verdict"] = serde_json::json!({"verdict": "unavailable", "round": 1});
        }),
        ("verdict raw string instead of tagged object", |v| {
            v["verdict"] = serde_json::json!("match");
        }),
        ("first.rounds == 0", |v| {
            v["first"]["rounds"] = serde_json::json!(0);
            v["second"]["rounds"] = serde_json::json!(0);
        }),
        ("first.rounds != second.rounds", |v| {
            v["second"]["rounds"] = serde_json::json!(2);
        }),
        ("first.operational_rounds > 0", |v| {
            v["first"]["operational_rounds"] = serde_json::json!(1);
        }),
        ("second.operational_rounds > 0", |v| {
            v["second"]["operational_rounds"] = serde_json::json!(1);
        }),
        ("first.unavailable_rounds > 0", |v| {
            v["first"]["unavailable_rounds"] = serde_json::json!(1);
        }),
        ("second.unavailable_rounds > 0", |v| {
            v["second"]["unavailable_rounds"] = serde_json::json!(1);
        }),
        ("invalid checkpoint_digest", |v| {
            v["first"]["checkpoint_digest"] = serde_json::json!("sha256:bad");
        }),
        ("mismatched config workload", |v| {
            v["config"]["workload"] = serde_json::json!("other");
        }),
        ("prohibited overclaim field", |v| {
            v["production_ready"] = serde_json::json!(true);
        }),
    ];

    for (label, mutate) in mutations {
        let mut doc = clean_repeatability_receipt(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "tampered repeatability receipt '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
    }
}

#[test]
fn plan_chaoscontrol_cli_supports_repeatability_gate_and_rejects_unknown_method() {
    #[derive(clap::Parser)]
    struct TestCli {
        #[command(flatten)]
        args: crate::operation::cli::CommandArgs,
    }

    let fixture = make_fixture();
    let arguments = valid_repeatability_arguments_json(&fixture);
    let expected_plan = admit_repeatability_fixture_plan(&fixture, &arguments);

    let parsed = <TestCli as clap::Parser>::try_parse_from([
        "operation",
        "plan-chaoscontrol",
        "--executable",
        fixture.executable.to_str().unwrap(),
        "--repository-root",
        fixture.repo_root.to_str().unwrap(),
        "--method",
        REPEATABILITY_GATE_METHOD,
        "--arguments-json",
        &arguments.to_string(),
    ])
    .expect("parse plan-chaoscontrol --method repeatability_gate");
    let crate::operation::cli::Command::PlanChaoscontrol(plan_args) = parsed.args.command else {
        panic!("expected PlanChaoscontrol command");
    };
    assert_eq!(plan_args.method, REPEATABILITY_GATE_METHOD);

    let one_shot_plan = crate::operation::cli::admit_chaoscontrol_plan(&plan_args).expect("admit repeatability plan");
    assert_eq!(one_shot_plan, expected_plan);

    let credentials = crate::credentials::EnvironmentCredentialProvider::from_current_env(&[]);
    let prepared = crate::operation::runtime::prepare_process_request(&one_shot_plan, &credentials, None)
        .expect("prepare repeatability request");
    assert_eq!(prepared.process.args.first().map(String::as_str), Some("repeatability-gate"));

    let stdout = serde_json::to_vec(&clean_repeatability_receipt(&fixture)).expect("encode receipt");
    let observed = crate::operation::runtime::classify_process_output(
        &one_shot_plan,
        process_output(Some(0), stdout),
        &prepared.secret_values,
        None,
    )
    .expect("classify repeatability output");
    assert_eq!(observed.class, crate::operation::runtime::ObservationClass::Completed);

    let (workflow, _) = crate::operation::promotion::workflow_for_plan(&one_shot_plan, "chaoscontrol-repeatability")
        .expect("promote repeatability");
    assert!(crate::workflow_validation::validate_workflow(&workflow).is_empty());

    let unknown_method = crate::operation::cli::PlanChaoscontrolArgs {
        executable: fixture.executable.clone(),
        repository_root: fixture.repo_root.clone(),
        method: "unknown_method".to_string(),
        arguments_json: arguments.to_string(),
    };
    assert!(crate::operation::cli::admit_chaoscontrol_plan(&unknown_method).is_err());
}

#[test]
fn observe_fails_closed_on_summary_parameter_divergence_and_allows_stricter_floor() {
    let fixture = make_fixture();
    let plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));

    type SummaryMutation = fn(&mut serde_json::Value);
    let divergent_cases: [(&str, SummaryMutation); 8] = [
        ("mismatched seed", |v| v["seed"] = serde_json::json!(43)),
        ("downgraded rounds_completed", |v| v["rounds_completed"] = serde_json::json!(9)),
        ("overshot rounds_completed", |v| v["rounds_completed"] = serde_json::json!(11)),
        ("mismatched num_vms", |v| v["num_vms"] = serde_json::json!(1)),
        ("mismatched exploration_mode", |v| {
            v["exploration_mode"] = serde_json::json!("fault-schedule");
        }),
        ("mismatched random_faults", |v| v["random_faults"] = serde_json::json!(false)),
        ("downgraded min_assertion_exercise", |v| {
            v["min_assertion_exercise"] = serde_json::json!(1);
        }),
        ("unexercised assertions under non-zero exercise floor", |v| {
            v["assertions_passed"] = serde_json::json!(11);
            v["assertions_unexercised"] = serde_json::json!(1);
        }),
    ];

    for (label, mutate) in divergent_cases {
        let mut doc = clean_summary(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "divergent summary case '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }

    // A summary reporting a stricter min_assertion_exercise floor than requested is accepted.
    let mut stricter = clean_summary(&fixture);
    stricter["min_assertion_exercise"] = serde_json::json!(3);
    let stricter_obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&stricter).unwrap()));
    assert_eq!(stricter_obs.class, crate::operation::runtime::ObservationClass::Completed);

    // When min_assertion_exercise == 0 is admitted, unexercised assertions are permitted
    // provided assertion accounting sums to assertions_total and at least one assertion passed.
    let mut zero_floor_args = valid_arguments_json(&fixture);
    zero_floor_args["min_assertion_exercise"] = serde_json::json!(0);
    let zero_floor_plan = admit_fixture_plan(&fixture, &zero_floor_args);
    let mut unexercised_ok = clean_summary(&fixture);
    unexercised_ok["min_assertion_exercise"] = serde_json::json!(0);
    unexercised_ok["assertions_passed"] = serde_json::json!(10);
    unexercised_ok["assertions_unexercised"] = serde_json::json!(2);
    let zero_floor_obs =
        worker::observe(&zero_floor_plan, &process_output(Some(0), serde_json::to_vec(&unexercised_ok).unwrap()));
    assert_eq!(zero_floor_obs.class, crate::operation::runtime::ObservationClass::Completed);
}

#[test]
fn observe_fails_closed_on_corrupted_assertion_accounting() {
    let fixture = make_fixture();
    let mut zero_floor_args = valid_arguments_json(&fixture);
    zero_floor_args["min_assertion_exercise"] = serde_json::json!(0);
    let plan = admit_fixture_plan(&fixture, &zero_floor_args);

    type SummaryMutation = fn(&mut serde_json::Value);
    let accounting_cases: [(&str, SummaryMutation); 5] = [
        ("zero passed with nonzero total and zero unexercised", |v| {
            v["min_assertion_exercise"] = serde_json::json!(0);
            v["assertions_total"] = serde_json::json!(10);
            v["assertions_passed"] = serde_json::json!(0);
            v["assertions_failed"] = serde_json::json!(0);
            v["assertions_unexercised"] = serde_json::json!(0);
        }),
        ("zero passed even when unexercised equals total", |v| {
            v["min_assertion_exercise"] = serde_json::json!(0);
            v["assertions_total"] = serde_json::json!(10);
            v["assertions_passed"] = serde_json::json!(0);
            v["assertions_failed"] = serde_json::json!(0);
            v["assertions_unexercised"] = serde_json::json!(10);
        }),
        ("passed plus unexercised less than total", |v| {
            v["min_assertion_exercise"] = serde_json::json!(0);
            v["assertions_total"] = serde_json::json!(12);
            v["assertions_passed"] = serde_json::json!(9);
            v["assertions_failed"] = serde_json::json!(0);
            v["assertions_unexercised"] = serde_json::json!(2);
        }),
        ("passed plus unexercised greater than total", |v| {
            v["min_assertion_exercise"] = serde_json::json!(0);
            v["assertions_total"] = serde_json::json!(12);
            v["assertions_passed"] = serde_json::json!(12);
            v["assertions_failed"] = serde_json::json!(0);
            v["assertions_unexercised"] = serde_json::json!(2);
        }),
        ("overflowing assertion sum", |v| {
            v["min_assertion_exercise"] = serde_json::json!(0);
            v["assertions_total"] = serde_json::json!(u64::MAX);
            v["assertions_passed"] = serde_json::json!(u64::MAX);
            v["assertions_failed"] = serde_json::json!(0);
            v["assertions_unexercised"] = serde_json::json!(1);
        }),
    ];

    for (label, mutate) in accounting_cases {
        let mut doc = clean_summary(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "corrupted assertion accounting case '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }
}

#[test]
fn repeatability_gate_observe_fails_closed_on_config_and_branch_divergence() {
    let fixture = make_fixture();
    let plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));

    type ReceiptMutation = fn(&mut serde_json::Value);
    let divergent_cases: [(&str, ReceiptMutation); 11] = [
        ("first.branches == 0", |v| {
            v["first"]["branches"] = serde_json::json!(0);
            v["second"]["branches"] = serde_json::json!(0);
        }),
        ("first.branches != second.branches", |v| {
            v["second"]["branches"] = serde_json::json!(11);
        }),
        ("mismatched config.seed", |v| v["config"]["seed"] = serde_json::json!(43)),
        ("mismatched config.rounds", |v| v["config"]["rounds"] = serde_json::json!(2)),
        ("mismatched config.branches", |v| v["config"]["branches"] = serde_json::json!(2)),
        ("mismatched config.ticks", |v| v["config"]["ticks"] = serde_json::json!(1000)),
        ("mismatched config.bootstrap_budget", |v| {
            v["config"]["bootstrap_budget"] = serde_json::json!(4000);
        }),
        ("mismatched config.vms", |v| v["config"]["vms"] = serde_json::json!(1)),
        ("mismatched config.quantum", |v| v["config"]["quantum"] = serde_json::json!(500)),
        ("mismatched config.mode", |v| v["config"]["mode"] = serde_json::json!("input-tree")),
        ("mismatched config.random_faults", |v| {
            v["config"]["random_faults"] = serde_json::json!(false);
        }),
    ];

    for (label, mutate) in divergent_cases {
        let mut doc = clean_repeatability_receipt(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "divergent repeatability receipt '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }

    // Legacy receipts omitting optional quantum/mode/random_faults fields remain accepted.
    let mut legacy = clean_repeatability_receipt(&fixture);
    let config = legacy["config"].as_object_mut().expect("config object");
    config.remove("quantum");
    config.remove("mode");
    config.remove("random_faults");
    let legacy_obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&legacy).unwrap()));
    assert_eq!(legacy_obs.class, crate::operation::runtime::ObservationClass::Completed);
}

#[test]
fn run_and_repeatability_gate_accept_memory_mb_and_max_frontier_bounds() {
    let fixture = make_fixture();

    for (max_frontier, memory_mb) in [
        (route::MIN_MAX_FRONTIER, route::MIN_MEMORY_MB),
        (route::MAX_MAX_FRONTIER, route::MAX_MEMORY_MB),
    ] {
        let mut args = valid_arguments_json(&fixture);
        args["max_frontier"] = serde_json::json!(max_frontier);
        args["memory_mb"] = serde_json::json!(memory_mb);
        let plan = admit_fixture_plan(&fixture, &args);
        let request = worker::process_request(&plan).expect("admit run boundary values");
        let frontier_pos = request.args.iter().position(|arg| arg == "--max-frontier").unwrap();
        assert_eq!(request.args[frontier_pos + 1], max_frontier.to_string());
        let memory_pos = request.args.iter().position(|arg| arg == "--memory-mb").unwrap();
        assert_eq!(request.args[memory_pos + 1], memory_mb.to_string());

        let mut rep_args = valid_repeatability_arguments_json(&fixture);
        rep_args["max_frontier"] = serde_json::json!(max_frontier);
        rep_args["memory_mb"] = serde_json::json!(memory_mb);
        let rep_plan = admit_repeatability_fixture_plan(&fixture, &rep_args);
        let rep_request = worker::process_request(&rep_plan).expect("admit repeatability boundary values");
        let rep_frontier_pos = rep_request.args.iter().position(|arg| arg == "--max-frontier").unwrap();
        assert_eq!(rep_request.args[rep_frontier_pos + 1], max_frontier.to_string());
        let rep_memory_pos = rep_request.args.iter().position(|arg| arg == "--memory-mb").unwrap();
        assert_eq!(rep_request.args[rep_memory_pos + 1], memory_mb.to_string());
    }

    let mut unknown_arg = valid_repeatability_arguments_json(&fixture);
    unknown_arg["unknown_flag"] = serde_json::json!(128);
    let plan_args = crate::operation::cli::PlanChaoscontrolArgs {
        executable: fixture.executable.clone(),
        repository_root: fixture.repo_root.clone(),
        method: REPEATABILITY_GATE_METHOD.to_string(),
        arguments_json: unknown_arg.to_string(),
    };
    assert!(
        crate::operation::cli::admit_chaoscontrol_plan(&plan_args).is_err(),
        "repeatability_gate must still reject unknown flags"
    );
}

#[test]
fn repeatability_gate_config_validates_pinned_optional_fields_fail_closed() {
    let fixture = make_fixture();
    let unpinned_plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));

    // When max_frontier / memory_mb / extra_cmdline are NOT pinned in the admitted request,
    // a receipt omitting them deserializes and is accepted.
    let mut without_fields = clean_repeatability_receipt(&fixture);
    without_fields["config"].as_object_mut().expect("config object").remove("extra_cmdline");
    let parsed_without: worker::RepeatabilityGateConfig =
        serde_json::from_value(without_fields["config"].clone()).expect("deserialize config without optional fields");
    assert_eq!(parsed_without.max_frontier, None);
    assert_eq!(parsed_without.memory_mb, None);
    assert_eq!(parsed_without.extra_cmdline, None);
    let obs_unpinned =
        worker::observe(&unpinned_plan, &process_output(Some(0), serde_json::to_vec(&without_fields).unwrap()));
    assert_eq!(obs_unpinned.class, crate::operation::runtime::ObservationClass::Completed);

    // When max_frontier, memory_mb, and extra_cmdline ARE pinned in the admitted request:
    let mut pinned_args = valid_repeatability_arguments_json(&fixture);
    pinned_args["max_frontier"] = serde_json::json!(128);
    pinned_args["memory_mb"] = serde_json::json!(512);
    pinned_args["extra_cmdline"] = serde_json::json!("raft_bug=none");
    let pinned_plan = admit_repeatability_fixture_plan(&fixture, &pinned_args);

    // Matching pinned fields are accepted.
    let mut with_fields = clean_repeatability_receipt(&fixture);
    with_fields["config"]["max_frontier"] = serde_json::json!(128);
    with_fields["config"]["memory_mb"] = serde_json::json!(512);
    with_fields["config"]["extra_cmdline"] = serde_json::json!("raft_bug=none");
    let parsed_with: worker::RepeatabilityGateConfig =
        serde_json::from_value(with_fields["config"].clone()).expect("deserialize config with optional fields");
    assert_eq!(parsed_with.max_frontier, Some(128));
    assert_eq!(parsed_with.memory_mb, Some(512));
    assert_eq!(
        parsed_with.extra_cmdline.as_ref().map(route::ValidatedExtraCmdline::as_str),
        Some("raft_bug=none")
    );
    let obs_with = worker::observe(&pinned_plan, &process_output(Some(0), serde_json::to_vec(&with_fields).unwrap()));
    assert_eq!(obs_with.class, crate::operation::runtime::ObservationClass::Completed);

    // Omitted or mismatched pinned fields must fail closed.
    type ReceiptMutation = fn(&mut serde_json::Value);
    let fail_closed_cases: [(&str, ReceiptMutation); 7] = [
        ("omitted max_frontier when pinned", |v| {
            v["config"].as_object_mut().expect("config object").remove("max_frontier");
        }),
        ("omitted memory_mb when pinned", |v| {
            v["config"].as_object_mut().expect("config object").remove("memory_mb");
        }),
        ("omitted extra_cmdline when pinned", |v| {
            v["config"].as_object_mut().expect("config object").remove("extra_cmdline");
        }),
        ("mismatched max_frontier", |v| {
            v["config"]["max_frontier"] = serde_json::json!(64);
        }),
        ("mismatched memory_mb", |v| {
            v["config"]["memory_mb"] = serde_json::json!(256);
        }),
        ("mismatched empty extra_cmdline", |v| {
            v["config"]["extra_cmdline"] = serde_json::json!("");
        }),
        ("mismatched different extra_cmdline", |v| {
            v["config"]["extra_cmdline"] = serde_json::json!("raft_bug=other");
        }),
    ];

    for (label, mutate) in fail_closed_cases {
        let mut doc = with_fields.clone();
        mutate(&mut doc);
        let obs = worker::observe(&pinned_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "pinned repeatability config case '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }
}

#[test]
fn validated_domain_newtypes_enforce_bounds_normalization_and_blake3_invariants() {
    // NormalizedAbsPath canonicalizes redundant slashes, trailing slashes, and `.` segments.
    let canonical = route::NormalizedAbsPath::parse("/tmp/cc-out-a").expect("canonical path");
    for variant in [
        "/tmp/cc-out-a/",
        "/tmp//cc-out-a",
        "/tmp/./cc-out-a",
        "/./tmp//cc-out-a/.",
        "//tmp/cc-out-a///",
    ] {
        let parsed = route::NormalizedAbsPath::parse(variant).expect("normalize valid variant");
        assert_eq!(parsed, canonical, "variant={variant:?}");
        assert_eq!(parsed.as_str(), "/tmp/cc-out-a");
        assert_eq!(parsed.to_string(), "/tmp/cc-out-a");
    }
    let max_path = format!("/{}", "a".repeat(route::MAX_PATH_BYTES - 1));
    assert_eq!(route::NormalizedAbsPath::parse(&max_path).expect("max path").as_str(), max_path);
    let overlong_path = format!("/{}", "a".repeat(route::MAX_PATH_BYTES));
    for bad_path in [
        "",
        "/",
        "//",
        "/.",
        "/./.",
        "relative/path",
        "/tmp/../escape",
        "/tmp/bad\nline",
        "/tmp/bad\0nul",
        overlong_path.as_str(),
    ] {
        assert_eq!(
            route::NormalizedAbsPath::parse(bad_path),
            Err(Error::InvalidArguments),
            "bad path {bad_path:?} must fail closed"
        );
    }

    // WorkloadName enforces 1..=MAX_WORKLOAD_BYTES, ASCII alnum + `._-`, and forbids `.`/`..`.
    for good_workload in ["none", "raft_v1.2-test", &"w".repeat(route::MAX_WORKLOAD_BYTES)] {
        let parsed = route::WorkloadName::parse(good_workload).expect("valid workload");
        assert_eq!(parsed.as_str(), good_workload);
    }
    let overlong_workload = "w".repeat(route::MAX_WORKLOAD_BYTES + 1);
    for bad_workload in ["", ".", "..", "a/b", "a b", "bad\n", overlong_workload.as_str()] {
        assert_eq!(
            route::WorkloadName::parse(bad_workload),
            Err(Error::InvalidArguments),
            "bad workload {bad_workload:?} must fail closed"
        );
    }

    // BoundedMemoryMb enforces MIN_MEMORY_MB..=MAX_MEMORY_MB.
    assert_eq!(route::BoundedMemoryMb::new(route::MIN_MEMORY_MB).expect("min mem").get(), route::MIN_MEMORY_MB);
    assert_eq!(route::BoundedMemoryMb::new(route::MAX_MEMORY_MB).expect("max mem").get(), route::MAX_MEMORY_MB);
    assert_eq!(route::BoundedMemoryMb::new(route::MIN_MEMORY_MB - 1), Err(Error::InvalidArguments));
    assert_eq!(route::BoundedMemoryMb::new(route::MAX_MEMORY_MB + 1), Err(Error::InvalidArguments));

    // BoundedMaxFrontier enforces MIN_MAX_FRONTIER..=MAX_MAX_FRONTIER.
    assert_eq!(
        route::BoundedMaxFrontier::new(route::MIN_MAX_FRONTIER).expect("min frontier").get(),
        route::MIN_MAX_FRONTIER
    );
    assert_eq!(
        route::BoundedMaxFrontier::new(route::MAX_MAX_FRONTIER).expect("max frontier").get(),
        route::MAX_MAX_FRONTIER
    );
    assert_eq!(route::BoundedMaxFrontier::new(route::MIN_MAX_FRONTIER - 1), Err(Error::InvalidArguments));
    assert_eq!(route::BoundedMaxFrontier::new(route::MAX_MAX_FRONTIER + 1), Err(Error::InvalidArguments));

    // BoundedVmCount enforces MIN_VMS..=MAX_VMS.
    assert_eq!(route::BoundedVmCount::new(route::MIN_VMS).expect("min vms").get(), route::MIN_VMS);
    assert_eq!(route::BoundedVmCount::new(route::MAX_VMS).expect("max vms").get(), route::MAX_VMS);
    assert_eq!(route::BoundedVmCount::new(route::MIN_VMS - 1), Err(Error::InvalidArguments));
    assert_eq!(route::BoundedVmCount::new(route::MAX_VMS + 1), Err(Error::InvalidArguments));

    // PinnedBlake3Identity enforces canonical `b3:<64 lowercase hex>`.
    let valid_digest = raw_blake3(b"deterministic-image");
    let parsed_digest = route::PinnedBlake3Identity::parse(&valid_digest).expect("valid blake3");
    assert_eq!(parsed_digest.as_str(), valid_digest);
    let upper_digest = valid_digest.to_uppercase();
    for bad_digest in ["", "sha256:0000", "b3:deadbeef", upper_digest.as_str()] {
        assert_eq!(
            route::PinnedBlake3Identity::parse(bad_digest),
            Err(Error::InvalidArguments),
            "bad digest {bad_digest:?} must fail closed"
        );
    }

    // Decoded requests and isolated_output_dir expose canonical normalized paths directly.
    let fixture = make_fixture();
    let mut args = valid_arguments_json(&fixture);
    args["output_dir"] = serde_json::json!(format!("{}/./nested//out/", fixture.output_dir.display()));
    let plan = admit_fixture_plan(&fixture, &args);
    let decoded = route::decode_arguments(&plan).expect("decode normalized run request");
    let expected_out = format!("{}/nested/out", fixture.output_dir.display());
    assert_eq!(decoded.output_dir.as_str(), expected_out);
    assert_eq!(route::isolated_output_dir(&plan).as_ref(), Some(&decoded.output_dir));
    assert_eq!(decoded.vms.get(), 2);
}

#[test]
fn validated_extra_cmdline_rejects_empty_whitespace_control_and_overlong_values() {
    let max_valid = "a".repeat(route::MAX_EXTRA_CMDLINE_BYTES);
    for good in [
        "quiet console=ttyS0 workday.seed=1",
        "console=ttyS0 panic=1",
        "raft_bug=none",
        max_valid.as_str(),
    ] {
        let parsed = route::ValidatedExtraCmdline::parse(good).expect("valid extra_cmdline");
        assert_eq!(parsed.as_str(), good);
        assert_eq!(parsed.to_string(), good);
        let roundtrip: route::ValidatedExtraCmdline =
            serde_json::from_value(serde_json::json!(good)).expect("deserialize valid extra_cmdline");
        assert_eq!(roundtrip, parsed);
    }

    let overlong = "a".repeat(route::MAX_EXTRA_CMDLINE_BYTES + 1);
    for bad in [
        "",
        " ",
        "   ",
        "\t",
        "quiet\0nul",
        "quiet\rcr",
        "quiet\nlf",
        "quiet\x1besc",
        "quiet\x7fdel",
        overlong.as_str(),
    ] {
        assert_eq!(
            route::ValidatedExtraCmdline::parse(bad),
            Err(Error::InvalidArguments),
            "bad extra_cmdline {bad:?} must fail closed"
        );
        assert!(
            serde_json::from_value::<route::ValidatedExtraCmdline>(serde_json::json!(bad)).is_err(),
            "bad extra_cmdline {bad:?} must fail Deserialize"
        );
    }

    // Both `run` and `repeatability_gate` route decoders reject malformed extra_cmdline.
    let fixture = make_fixture();
    for bad in ["", "   ", "quiet\0nul", "quiet\rcr", "quiet\nlf", overlong.as_str()] {
        let mut run_args = valid_arguments_json(&fixture);
        run_args["extra_cmdline"] = serde_json::json!(bad);
        let run_plan = admit_fixture_plan(&fixture, &run_args);
        assert_eq!(route::decode_arguments(&run_plan), Err(Error::InvalidArguments));

        let mut rep_args = valid_repeatability_arguments_json(&fixture);
        rep_args["extra_cmdline"] = serde_json::json!(bad);
        let rep_plan = admit_repeatability_fixture_plan(&fixture, &rep_args);
        assert_eq!(route::decode_repeatability_arguments(&rep_plan), Err(Error::InvalidArguments));
    }

    let mut run_args = valid_arguments_json(&fixture);
    run_args["extra_cmdline"] = serde_json::json!("quiet console=ttyS0 workday.seed=1");
    let run_plan = admit_fixture_plan(&fixture, &run_args);
    let decoded_run = route::decode_arguments(&run_plan).expect("decode run extra_cmdline");
    assert_eq!(
        decoded_run.extra_cmdline.as_ref().map(route::ValidatedExtraCmdline::as_str),
        Some("quiet console=ttyS0 workday.seed=1")
    );
}

#[test]
fn receipt_types_enforce_schema_enums_digests_and_deny_unknown_fields() {
    // Blake3Hex and PinnedBlake3Identity compose cleanly and validate on Deserialize.
    let valid_hex = blake3::hash(b"typed-receipt-digest").to_hex().to_string();
    let parsed_hex: route::Blake3Hex = serde_json::from_value(serde_json::json!(valid_hex)).expect("valid Blake3Hex");
    assert_eq!(parsed_hex.as_str(), valid_hex);
    let composed = route::PinnedBlake3Identity::from_digest(parsed_hex.clone());
    assert_eq!(composed.digest(), &parsed_hex);
    assert_eq!(composed.as_str(), format!("b3:{valid_hex}"));
    let roundtrip_pinned: route::PinnedBlake3Identity =
        serde_json::from_value(serde_json::json!(composed.as_str())).expect("deserialize PinnedBlake3Identity");
    assert_eq!(roundtrip_pinned, composed);

    let upper_hex = valid_hex.to_uppercase();
    let overlong_hex = format!("{valid_hex}0");
    let prefixed_hex = format!("b3:{valid_hex}");
    for bad_hex in ["", "deadbeef", upper_hex.as_str(), overlong_hex.as_str(), prefixed_hex.as_str()] {
        assert!(serde_json::from_value::<route::Blake3Hex>(serde_json::json!(bad_hex)).is_err());
    }
    let upper_pinned = format!("b3:{upper_hex}");
    for bad_pinned in ["", valid_hex.as_str(), "sha256:0000", "b3:deadbeef", upper_pinned.as_str()] {
        assert!(serde_json::from_value::<route::PinnedBlake3Identity>(serde_json::json!(bad_pinned)).is_err());
    }

    // Schema witnesses accept only exact canonical schema identifiers.
    let run_schema: worker::RunSummarySchemaV1 =
        serde_json::from_value(serde_json::json!(SUMMARY_SCHEMA)).expect("valid run summary schema");
    assert_eq!(run_schema.as_str(), SUMMARY_SCHEMA);
    for bad_run_schema in ["", "chaoscontrol.run-summary.v0", "chaoscontrol.run-summary.v2", REPEATABILITY_GATE_SCHEMA] {
        assert!(serde_json::from_value::<worker::RunSummarySchemaV1>(serde_json::json!(bad_run_schema)).is_err());
    }

    let rep_schema: worker::RepeatabilityGateSchemaV1 =
        serde_json::from_value(serde_json::json!(REPEATABILITY_GATE_SCHEMA)).expect("valid repeatability schema");
    assert_eq!(rep_schema.as_str(), REPEATABILITY_GATE_SCHEMA);
    for bad_rep_schema in ["", "chaoscontrol.explorer-repeatability-gate.v0", SUMMARY_SCHEMA] {
        assert!(
            serde_json::from_value::<worker::RepeatabilityGateSchemaV1>(serde_json::json!(bad_rep_schema)).is_err()
        );
    }

    // Closed enums match exact JSON wire encodings and reject forged strings.
    for (wire, expected) in [
        ("clean", worker::ExplorationOutcome::Clean),
        ("bugs_found", worker::ExplorationOutcome::BugsFound),
        ("assertion_floor_failed", worker::ExplorationOutcome::AssertionFloorFailed),
    ] {
        let decoded: worker::ExplorationOutcome = serde_json::from_value(serde_json::json!(wire)).expect("outcome");
        assert_eq!(decoded, expected);
        assert_eq!(decoded.as_str(), wire);
    }
    for bad in ["", "CLEAN", "failed", "bugs-found"] {
        assert!(serde_json::from_value::<worker::ExplorationOutcome>(serde_json::json!(bad)).is_err());
    }

    for (wire, expected) in [
        ("pending", worker::AssertionCatalogStatus::Pending),
        ("accepted", worker::AssertionCatalogStatus::Accepted),
        ("legacy_ambiguous", worker::AssertionCatalogStatus::LegacyAmbiguous),
        ("fatal_conflict", worker::AssertionCatalogStatus::FatalConflict),
    ] {
        let decoded: worker::AssertionCatalogStatus =
            serde_json::from_value(serde_json::json!(wire)).expect("catalog status");
        assert_eq!(decoded, expected);
        assert_eq!(decoded.as_str(), wire);
    }
    for bad in ["", "Accepted", "rejected", "fatal-conflict"] {
        assert!(serde_json::from_value::<worker::AssertionCatalogStatus>(serde_json::json!(bad)).is_err());
    }

    for (wire, expected) in [
        ("fault-schedule", worker::ExplorationMode::FaultSchedule),
        ("input-tree", worker::ExplorationMode::InputTree),
        ("hybrid", worker::ExplorationMode::Hybrid),
    ] {
        let decoded: worker::ExplorationMode = serde_json::from_value(serde_json::json!(wire)).expect("mode");
        assert_eq!(decoded, expected);
        assert_eq!(decoded.as_str(), wire);
    }
    for bad in ["", "fault_schedule", "Hybrid", "unknown"] {
        assert!(serde_json::from_value::<worker::ExplorationMode>(serde_json::json!(bad)).is_err());
    }

    // Unknown fields and forged typed values fail closed at Deserialize and observe on all 4 structs.
    let fixture = make_fixture();
    let run_plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));
    let rep_plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));

    type JsonMutation = fn(&mut serde_json::Value);
    let summary_rejections: [(&str, JsonMutation); 8] = [
        ("unknown top-level field on RunSummary", |v| {
            v["extra_telemetry"] = serde_json::json!({"elapsed_ms": 1234});
        }),
        ("forged schema", |v| v["schema"] = serde_json::json!("chaoscontrol.run-summary.v9")),
        ("forged outcome", |v| v["outcome"] = serde_json::json!("probably_clean")),
        ("forged assertion_catalog_status", |v| {
            v["assertion_catalog_status"] = serde_json::json!("force_accepted");
        }),
        ("forged exploration_mode", |v| v["exploration_mode"] = serde_json::json!("fault_schedule")),
        ("forged kernel_blake3 bare hex", |v| {
            v["kernel_blake3"] = serde_json::json!("a".repeat(64));
        }),
        ("forged initrd_blake3 uppercase", |v| {
            v["initrd_blake3"] = serde_json::json!(format!("b3:{}", "A".repeat(64)));
        }),
        ("forged initrd_blake3 short", |v| {
            v["initrd_blake3"] = serde_json::json!("b3:deadbeef");
        }),
    ];
    for (label, mutate) in summary_rejections {
        let mut doc = clean_summary(&fixture);
        mutate(&mut doc);
        assert!(
            serde_json::from_value::<worker::RunSummary>(doc.clone()).is_err(),
            "RunSummary deserialize must reject '{label}'"
        );
        let obs = worker::observe(&run_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "observe(run) must reject '{label}'"
        );
    }

    // Non-clean valid enum variants still deserialize cleanly as RunSummary and fail closed in observe.
    for (label, mutate) in [
        ("valid bugs_found outcome", (|v: &mut serde_json::Value| v["outcome"] = serde_json::json!("bugs_found")) as JsonMutation),
        ("valid assertion_floor_failed outcome", |v| v["outcome"] = serde_json::json!("assertion_floor_failed")),
        ("valid pending catalog status", |v| v["assertion_catalog_status"] = serde_json::json!("pending")),
        ("valid legacy_ambiguous catalog status", |v| {
            v["assertion_catalog_status"] = serde_json::json!("legacy_ambiguous");
        }),
        ("valid fatal_conflict catalog status", |v| {
            v["assertion_catalog_status"] = serde_json::json!("fatal_conflict");
        }),
    ] {
        let mut doc = clean_summary(&fixture);
        mutate(&mut doc);
        assert!(
            serde_json::from_value::<worker::RunSummary>(doc.clone()).is_ok(),
            "RunSummary deserialize must accept typed wire variant '{label}'"
        );
        let obs = worker::observe(&run_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "observe(run) must fail closed on '{label}'"
        );
    }

    let repeatability_rejections: [(&str, JsonMutation); 10] = [
        ("unknown top-level field on RepeatabilityGateReceipt", |v| {
            v["forged_top_level"] = serde_json::json!(true);
        }),
        ("unknown field on RepeatabilityGateConfig", |v| {
            v["config"]["forged_config"] = serde_json::json!("injected");
        }),
        ("unknown field on first RepeatabilityRunFacts", |v| {
            v["first"]["forged_fact"] = serde_json::json!(1);
        }),
        ("unknown field on second RepeatabilityRunFacts", |v| {
            v["second"]["forged_fact"] = serde_json::json!(2);
        }),
        ("forged schema", |v| {
            v["schema"] = serde_json::json!("chaoscontrol.explorer-repeatability-gate.v9");
        }),
        ("forged first.checkpoint_digest", |v| {
            v["first"]["checkpoint_digest"] = serde_json::json!("a".repeat(64));
        }),
        ("forged second.checkpoint_digest", |v| {
            v["second"]["checkpoint_digest"] = serde_json::json!(format!("b3:{}", "A".repeat(64)));
        }),
        ("forged config.mode", |v| {
            v["config"]["mode"] = serde_json::json!("hybrid_forged");
        }),
        ("forged config.workload", |v| {
            v["config"]["workload"] = serde_json::json!("../escape");
        }),
        ("forged config.extra_cmdline control char", |v| {
            v["config"]["extra_cmdline"] = serde_json::json!("quiet\ninjected");
        }),
    ];
    for (label, mutate) in repeatability_rejections {
        let mut doc = clean_repeatability_receipt(&fixture);
        mutate(&mut doc);
        assert!(
            serde_json::from_value::<worker::RepeatabilityGateReceipt>(doc.clone()).is_err(),
            "RepeatabilityGateReceipt deserialize must reject '{label}'"
        );
        let obs = worker::observe(&rep_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "observe(repeatability_gate) must reject '{label}'"
        );
    }
}
