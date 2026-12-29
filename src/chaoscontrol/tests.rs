use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use super::CAMPAIGN_METHOD;
use super::CAMPAIGN_SUMMARY_SCHEMA;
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
    disk_image: PathBuf,
    disk_image_blake3: String,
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
    let disk_image = root.path().join("disk.img");
    let disk_bytes = b"fake-deterministic-virtio-blk-disk-image";
    std::fs::write(&disk_image, disk_bytes).expect("disk_image");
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
        disk_image,
        disk_image_blake3: raw_blake3(disk_bytes),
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
        "frontier_policy": "campaign",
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
    assert_eq!(method_names, vec![CAMPAIGN_METHOD, REPEATABILITY_GATE_METHOD, METHOD]);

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

    // Omitting quantum, mode, or random_faults (individually or together) must fail closed
    // because Lattice always passes explicit flags and chaoscontrol-explore always serializes them.
    for omitted_keys in [
        &["quantum"][..],
        &["mode"][..],
        &["random_faults"][..],
        &["quantum", "mode", "random_faults"][..],
    ] {
        let mut omitted = clean_repeatability_receipt(&fixture);
        let config = omitted["config"].as_object_mut().expect("config object");
        for key in omitted_keys {
            config.remove(*key);
        }
        let omitted_obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&omitted).unwrap()));
        assert_eq!(
            omitted_obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "omitting {omitted_keys:?} must fail closed"
        );
        assert!(omitted_obs.output.is_none());
        assert!(omitted_obs.output_identity.is_none());
    }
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
    assert_eq!(parsed_with.max_frontier.map(route::BoundedMaxFrontier::get), Some(128));
    assert_eq!(parsed_with.memory_mb.map(route::BoundedMemoryMb::get), Some(512));
    assert_eq!(parsed_with.extra_cmdline.as_ref().map(route::ValidatedExtraCmdline::as_str), Some("raft_bug=none"));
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
    for bad_hex in [
        "",
        "deadbeef",
        upper_hex.as_str(),
        overlong_hex.as_str(),
        prefixed_hex.as_str(),
    ] {
        assert!(serde_json::from_value::<route::Blake3Hex>(serde_json::json!(bad_hex)).is_err());
    }
    let upper_pinned = format!("b3:{upper_hex}");
    for bad_pinned in [
        "",
        valid_hex.as_str(),
        "sha256:0000",
        "b3:deadbeef",
        upper_pinned.as_str(),
    ] {
        assert!(serde_json::from_value::<route::PinnedBlake3Identity>(serde_json::json!(bad_pinned)).is_err());
    }

    // Schema witnesses accept only exact canonical schema identifiers.
    let run_schema: worker::RunSummarySchemaV1 =
        serde_json::from_value(serde_json::json!(SUMMARY_SCHEMA)).expect("valid run summary schema");
    assert_eq!(run_schema.as_str(), SUMMARY_SCHEMA);
    for bad_run_schema in [
        "",
        "chaoscontrol.run-summary.v0",
        "chaoscontrol.run-summary.v2",
        REPEATABILITY_GATE_SCHEMA,
    ] {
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
        (
            "valid bugs_found outcome",
            (|v: &mut serde_json::Value| v["outcome"] = serde_json::json!("bugs_found")) as JsonMutation,
        ),
        ("valid assertion_floor_failed outcome", |v| {
            v["outcome"] = serde_json::json!("assertion_floor_failed")
        }),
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

fn valid_campaign_arguments_json(fixture: &Fixture) -> serde_json::Value {
    serde_json::json!({
        "branches": 4,
        "campaign_seeds": 3,
        "initrd": fixture.initrd.to_str().unwrap(),
        "initrd_blake3": fixture.initrd_blake3,
        "kernel": fixture.kernel.to_str().unwrap(),
        "kernel_blake3": fixture.kernel_blake3,
        "memory_mb": 256,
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

fn admit_campaign_fixture_plan(fixture: &Fixture, arguments: &serde_json::Value) -> crate::operation::InvocationPlan {
    crate::operation::cli::admit_plan(crate::operation::cli::PlanInput {
        catalog_path: &fixture.catalog_path,
        instances_path: &fixture.instances_path,
        instance_id: "chaoscontrol-explore",
        method: CAMPAIGN_METHOD,
        arguments_json: &arguments.to_string(),
        executable_path: &fixture.executable,
    })
    .expect("admit campaign plan")
}

fn clean_campaign_summary(fixture: &Fixture) -> serde_json::Value {
    serde_json::json!({
        "schema": CAMPAIGN_SUMMARY_SCHEMA,
        "outcome": "clean",
        "exit_code": 0,
        "seeds": [42, 43, 44],
        "seeds_completed": 3,
        "num_vms": 2,
        "total_rounds": 30,
        "total_branches": 120,
        "total_edges": 4096,
        "bugs_found": 0,
        "distinct_failing_assertions": 0,
        "liveness_gaps_count": 0,
        "assertions_total": 12,
        "assertions_passed": 12,
        "assertions_failed": 0,
        "assertions_unexercised": 0,
        "min_assertion_exercise": 2,
        "assertion_floor_failures": 0,
        "collision_safe_assertion_evidence": true,
        "frontier_policy": "campaign",
        "random_faults": true,
        "exploration_mode": "hybrid",
        "scenario": null,
        "kernel_blake3": fixture.kernel_blake3,
        "initrd_blake3": fixture.initrd_blake3,
        "disk_image_blake3": null,
        "non_claims": [
            "Bounded exploration does not prove the absence of bugs outside the explored schedules and fault budgets."
        ]
    })
}

#[test]
fn new_validated_types_enforce_scenario_seed_set_campaign_schema_and_bounds() {
    // ScenarioFamily: exact kebab-case wire strings only.
    for (wire, expected) in [
        ("network-ring", route::ScenarioFamily::NetworkRing),
        ("volatile-write-ring", route::ScenarioFamily::VolatileWriteRing),
        ("degraded-io-ring", route::ScenarioFamily::DegradedIoRing),
    ] {
        assert_eq!(route::ScenarioFamily::parse(wire), Some(expected));
        assert_eq!(expected.as_str(), wire);
        assert_eq!(expected.to_string(), wire);
        let roundtrip: route::ScenarioFamily =
            serde_json::from_value(serde_json::json!(wire)).expect("deserialize scenario");
        assert_eq!(roundtrip, expected);
    }
    for bad in ["", "network_ring", "NetworkRing", "volatile_write_ring", "unknown"] {
        assert_eq!(route::ScenarioFamily::parse(bad), None);
        assert!(serde_json::from_value::<route::ScenarioFamily>(serde_json::json!(bad)).is_err());
    }

    // ValidatedSeedSet: non-empty, unique, <= 1024, CSV + JSON array round-trip.
    let parsed_csv = route::ValidatedSeedSet::parse_csv("42,100,7").expect("parse csv");
    assert_eq!(parsed_csv.as_slice(), &[42, 100, 7]);
    assert_eq!(parsed_csv.len(), 3);
    assert!(!parsed_csv.is_empty());
    assert_eq!(parsed_csv.to_csv(), "42,100,7");
    let from_json_arr: route::ValidatedSeedSet =
        serde_json::from_value(serde_json::json!([42, 100, 7])).expect("deserialize seed array");
    assert_eq!(from_json_arr, parsed_csv);
    let from_json_str: route::ValidatedSeedSet =
        serde_json::from_value(serde_json::json!("42,100,7")).expect("deserialize seed csv");
    assert_eq!(from_json_str, parsed_csv);

    let max_seeds: Vec<u64> = (0..route::MAX_CAMPAIGN_SEEDS).collect();
    assert_eq!(route::ValidatedSeedSet::new(max_seeds.clone()).expect("max seeds").len(), 1024);
    let mut too_many = max_seeds;
    too_many.push(1024);
    assert_eq!(route::ValidatedSeedSet::new(too_many), Err(Error::InvalidArguments));
    assert_eq!(route::ValidatedSeedSet::new(vec![]), Err(Error::InvalidArguments));
    assert_eq!(route::ValidatedSeedSet::new(vec![1, 2, 1]), Err(Error::InvalidArguments));

    for bad_csv in [
        "",
        ",",
        "1,",
        ",1",
        "1,,2",
        "1, 2",
        "+1",
        "-1",
        "1,abc",
        "1,1",
        "18446744073709551616",
    ] {
        assert_eq!(
            route::ValidatedSeedSet::parse_csv(bad_csv),
            Err(Error::InvalidArguments),
            "bad csv {bad_csv:?} must fail"
        );
        assert!(serde_json::from_value::<route::ValidatedSeedSet>(serde_json::json!(bad_csv)).is_err());
    }
    assert!(serde_json::from_value::<route::ValidatedSeedSet>(serde_json::json!([])).is_err());
    assert!(serde_json::from_value::<route::ValidatedSeedSet>(serde_json::json!([5, 5])).is_err());
    assert!(serde_json::from_value::<route::ValidatedSeedSet>(serde_json::json!([-1])).is_err());

    // BoundedCampaignSeeds: 1..=1024.
    assert_eq!(route::BoundedCampaignSeeds::new(1).expect("min").get(), 1);
    assert_eq!(route::BoundedCampaignSeeds::new(1024).expect("max").get(), 1024);
    assert_eq!(route::BoundedCampaignSeeds::new(0), Err(Error::InvalidArguments));
    assert_eq!(route::BoundedCampaignSeeds::new(1025), Err(Error::InvalidArguments));
    assert!(serde_json::from_value::<route::BoundedCampaignSeeds>(serde_json::json!(0)).is_err());
    assert!(serde_json::from_value::<route::BoundedCampaignSeeds>(serde_json::json!(1025)).is_err());

    // CampaignSummarySchemaV1: exact schema string only.
    let schema: worker::CampaignSummarySchemaV1 =
        serde_json::from_value(serde_json::json!(CAMPAIGN_SUMMARY_SCHEMA)).expect("valid campaign schema");
    assert_eq!(schema.as_str(), CAMPAIGN_SUMMARY_SCHEMA);
    for bad_schema in [
        "",
        "chaoscontrol.campaign-summary.v0",
        "chaoscontrol.campaign-summary.v2",
        SUMMARY_SCHEMA,
        REPEATABILITY_GATE_SCHEMA,
    ] {
        assert!(serde_json::from_value::<worker::CampaignSummarySchemaV1>(serde_json::json!(bad_schema)).is_err());
    }
}

#[test]
fn run_disk_image_pinning_and_helical_scenario_arguments_and_fail_closed() {
    let fixture = make_fixture();
    let mut args = valid_arguments_json(&fixture);
    args["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    args["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    args["scenario"] = serde_json::json!("volatile-write-ring");
    args["scenario_phase_ticks"] = serde_json::json!(2500);
    args["scenario_turns"] = serde_json::json!(8);

    let plan = admit_fixture_plan(&fixture, &args);
    let request = worker::process_request(&plan).expect("run with disk_image and scenario");

    let disk_pos = request.args.iter().position(|arg| arg == "--disk-image").expect("--disk-image");
    assert_eq!(request.args[disk_pos + 1], fixture.disk_image.to_str().unwrap());
    let sc_pos = request.args.iter().position(|arg| arg == "--scenario").expect("--scenario");
    assert_eq!(request.args[sc_pos + 1], "volatile-write-ring");
    let ticks_pos =
        request.args.iter().position(|arg| arg == "--scenario-phase-ticks").expect("--scenario-phase-ticks");
    assert_eq!(request.args[ticks_pos + 1], "2500");
    let turns_pos = request.args.iter().position(|arg| arg == "--scenario-turns").expect("--scenario-turns");
    assert_eq!(request.args[turns_pos + 1], "8");
    assert_eq!(request.args.last().map(String::as_str), Some("--json"));

    // Omitting disk_image and scenario omits all 4 flags (backwards compatible).
    let base_plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));
    let base_req = worker::process_request(&base_plan).expect("base run");
    for absent in [
        "--disk-image",
        "--scenario",
        "--scenario-phase-ticks",
        "--scenario-turns",
    ] {
        assert!(!base_req.args.iter().any(|arg| arg == absent), "unexpected flag {absent}");
    }

    // Half-paired disk_image / disk_image_blake3 must fail closed.
    let mut only_disk = valid_arguments_json(&fixture);
    only_disk["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    assert_eq!(worker::process_request(&admit_fixture_plan(&fixture, &only_disk)), Err(Error::InvalidArguments));

    let mut only_digest = valid_arguments_json(&fixture);
    only_digest["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    assert_eq!(worker::process_request(&admit_fixture_plan(&fixture, &only_digest)), Err(Error::InvalidArguments));

    // BLAKE3 mismatch on disk_image fails closed with IdentityMismatch.
    let mut wrong_disk_hash = args.clone();
    wrong_disk_hash["disk_image_blake3"] = serde_json::json!(raw_blake3(b"tampered-disk"));
    assert_eq!(
        worker::process_request(&admit_fixture_plan(&fixture, &wrong_disk_hash)),
        Err(Error::IdentityMismatch)
    );

    // Symlink disk_image fails closed with ArtifactUnavailable.
    #[cfg(unix)]
    {
        let disk_link = fixture._root.path().join("disk.link");
        std::os::unix::fs::symlink(&fixture.disk_image, &disk_link).expect("symlink disk");
        let mut symlink_disk = args.clone();
        symlink_disk["disk_image"] = serde_json::json!(disk_link.to_str().unwrap());
        assert_eq!(
            worker::process_request(&admit_fixture_plan(&fixture, &symlink_disk)),
            Err(Error::ArtifactUnavailable)
        );
    }

    // Invalid scenario / zero phase ticks / zero turns / scenario params without scenario fail closed.
    for (label, mutate) in [
        (
            "unknown scenario",
            (|v: &mut serde_json::Value| v["scenario"] = serde_json::json!("unknown-ring"))
                as fn(&mut serde_json::Value),
        ),
        ("scenario_phase_ticks == 0", |v| {
            v["scenario"] = serde_json::json!("network-ring");
            v["scenario_phase_ticks"] = serde_json::json!(0);
        }),
        ("scenario_turns == 0", |v| {
            v["scenario"] = serde_json::json!("network-ring");
            v["scenario_turns"] = serde_json::json!(0);
        }),
        ("scenario_phase_ticks without scenario", |v| {
            v["scenario_phase_ticks"] = serde_json::json!(1000);
        }),
        ("scenario_turns without scenario", |v| {
            v["scenario_turns"] = serde_json::json!(4);
        }),
    ] {
        let mut bad = valid_arguments_json(&fixture);
        mutate(&mut bad);
        assert_eq!(
            worker::process_request(&admit_fixture_plan(&fixture, &bad)),
            Err(Error::InvalidArguments),
            "scenario case '{label}' must fail closed"
        );
    }
}

#[test]
fn campaign_process_request_range_and_explicit_seeds_and_validation() {
    let fixture = make_fixture();

    // Range mode with disk_image, scenario, auto_minimize, bootstrap_budget, max_frontier,
    // extra_cmdline.
    let mut range_args = valid_campaign_arguments_json(&fixture);
    range_args["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    range_args["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    range_args["scenario"] = serde_json::json!("network-ring");
    range_args["scenario_phase_ticks"] = serde_json::json!(1500);
    range_args["scenario_turns"] = serde_json::json!(4);
    range_args["auto_minimize"] = serde_json::json!(true);
    range_args["bootstrap_budget"] = serde_json::json!(2048);
    range_args["max_frontier"] = serde_json::json!(64);
    range_args["extra_cmdline"] = serde_json::json!("console=ttyS0");

    let range_plan = admit_campaign_fixture_plan(&fixture, &range_args);
    let range_req = worker::process_request(&range_plan).expect("campaign range request");
    assert_eq!(range_req.args, vec![
        "campaign",
        "--kernel",
        fixture.kernel.to_str().unwrap(),
        "--initrd",
        fixture.initrd.to_str().unwrap(),
        "--output",
        fixture.output_dir.to_str().unwrap(),
        "--seed",
        "42",
        "--campaign-seeds",
        "3",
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
        "256",
        "--extra-cmdline",
        "console=ttyS0",
        "--disk-image",
        fixture.disk_image.to_str().unwrap(),
        "--scenario",
        "network-ring",
        "--scenario-phase-ticks",
        "1500",
        "--scenario-turns",
        "4",
        "--auto-minimize",
        "--json",
    ]);

    // Explicit seed list mode (`seeds` array -> `--seeds 100,200,300`).
    let mut explicit_args = valid_campaign_arguments_json(&fixture);
    explicit_args.as_object_mut().unwrap().remove("seed");
    explicit_args.as_object_mut().unwrap().remove("campaign_seeds");
    explicit_args["seeds"] = serde_json::json!([100, 200, 300]);
    let explicit_plan = admit_campaign_fixture_plan(&fixture, &explicit_args);
    let explicit_req = worker::process_request(&explicit_plan).expect("campaign explicit seeds request");
    let seeds_pos = explicit_req.args.iter().position(|arg| arg == "--seeds").expect("--seeds");
    assert_eq!(explicit_req.args[seeds_pos + 1], "100,200,300");
    assert!(!explicit_req.args.iter().any(|arg| arg == "--seed" || arg == "--campaign-seeds"));
    assert!(!explicit_req.args.iter().any(|arg| arg == "--auto-minimize"));

    // Invalid seed combinations and bounds fail closed.
    type ArgsMutation = fn(&mut serde_json::Value);
    let invalid_cases: [(&str, ArgsMutation); 10] = [
        ("missing all seed args", |v| {
            v.as_object_mut().unwrap().remove("seed");
            v.as_object_mut().unwrap().remove("campaign_seeds");
        }),
        ("seed without campaign_seeds", |v| {
            v.as_object_mut().unwrap().remove("campaign_seeds");
        }),
        ("campaign_seeds without seed", |v| {
            v.as_object_mut().unwrap().remove("seed");
        }),
        ("both seeds and seed+campaign_seeds", |v| {
            v["seeds"] = serde_json::json!([1, 2]);
        }),
        ("empty seeds array", |v| {
            v.as_object_mut().unwrap().remove("seed");
            v.as_object_mut().unwrap().remove("campaign_seeds");
            v["seeds"] = serde_json::json!([]);
        }),
        ("duplicate seeds array", |v| {
            v.as_object_mut().unwrap().remove("seed");
            v.as_object_mut().unwrap().remove("campaign_seeds");
            v["seeds"] = serde_json::json!([7, 8, 7]);
        }),
        ("campaign_seeds == 0", |v| {
            v["campaign_seeds"] = serde_json::json!(0);
        }),
        ("campaign_seeds == 1025", |v| {
            v["campaign_seeds"] = serde_json::json!(1025);
        }),
        ("seed range u64 overflow", |v| {
            v["seed"] = serde_json::json!(u64::MAX);
            v["campaign_seeds"] = serde_json::json!(2);
        }),
        ("half-paired disk_image", |v| {
            v["disk_image"] = serde_json::json!("/tmp/unpaired-disk.img");
        }),
    ];
    for (label, mutate) in invalid_cases {
        let mut bad = valid_campaign_arguments_json(&fixture);
        mutate(&mut bad);
        let plan = admit_campaign_fixture_plan(&fixture, &bad);
        assert_eq!(
            worker::process_request(&plan),
            Err(Error::InvalidArguments),
            "campaign invalid case '{label}' must fail closed"
        );
    }

    // Disk image digest mismatch and symlink fail closed for campaign too.
    let mut bad_disk_digest = range_args.clone();
    bad_disk_digest["disk_image_blake3"] = serde_json::json!(raw_blake3(b"wrong-campaign-disk"));
    assert_eq!(
        worker::process_request(&admit_campaign_fixture_plan(&fixture, &bad_disk_digest)),
        Err(Error::IdentityMismatch)
    );
    #[cfg(unix)]
    {
        let disk_link = fixture._root.path().join("campaign-disk.link");
        std::os::unix::fs::symlink(&fixture.disk_image, &disk_link).expect("symlink campaign disk");
        let mut link_args = range_args;
        link_args["disk_image"] = serde_json::json!(disk_link.to_str().unwrap());
        assert_eq!(
            worker::process_request(&admit_campaign_fixture_plan(&fixture, &link_args)),
            Err(Error::ArtifactUnavailable)
        );
    }
}

#[test]
fn campaign_observe_accepts_clean_and_fails_closed_on_bugs_forgeries_and_mismatches() {
    let fixture = make_fixture();
    let plan = admit_campaign_fixture_plan(&fixture, &valid_campaign_arguments_json(&fixture));
    let summary = clean_campaign_summary(&fixture);
    let stdout = serde_json::to_vec(&summary).expect("encode campaign summary");

    // Clean summary with explicit JSON `null` for optional scenario & disk_image_blake3 is accepted.
    let obs = worker::observe(&plan, &process_output(Some(0), stdout.clone()));
    assert_eq!(obs.class, crate::operation::runtime::ObservationClass::Completed);
    assert_eq!(obs.output, Some(summary.clone()));
    let expected_identity =
        crate::operation::identity::hash_value(crate::operation::runtime::OUTPUT_IDENTITY_DOMAIN, &summary)
            .expect("hash");
    assert_eq!(obs.output_identity, Some(expected_identity));
    assert!(obs.redacted);

    // Omitting optional scenario & disk_image_blake3 keys is also accepted.
    let mut omitted = summary.clone();
    omitted.as_object_mut().unwrap().remove("scenario");
    omitted.as_object_mut().unwrap().remove("disk_image_blake3");
    let obs_omitted = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&omitted).unwrap()));
    assert_eq!(obs_omitted.class, crate::operation::runtime::ObservationClass::Completed);

    // Pinned disk_image_blake3 + scenario + exact explicit seed list order is accepted.
    let mut pinned_args = valid_campaign_arguments_json(&fixture);
    pinned_args.as_object_mut().unwrap().remove("seed");
    pinned_args.as_object_mut().unwrap().remove("campaign_seeds");
    pinned_args["seeds"] = serde_json::json!([100, 200, 300]);
    pinned_args["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    pinned_args["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    pinned_args["scenario"] = serde_json::json!("degraded-io-ring");
    let pinned_plan = admit_campaign_fixture_plan(&fixture, &pinned_args);
    let mut pinned_summary = clean_campaign_summary(&fixture);
    pinned_summary["seeds"] = serde_json::json!([100, 200, 300]);
    pinned_summary["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    pinned_summary["scenario"] = serde_json::json!("degraded-io-ring");
    let obs_pinned =
        worker::observe(&pinned_plan, &process_output(Some(0), serde_json::to_vec(&pinned_summary).unwrap()));
    assert_eq!(obs_pinned.class, crate::operation::runtime::ObservationClass::Completed);

    // Non-zero or missing exit status fails closed.
    for exit_code in [Some(1), Some(2), Some(3), None] {
        let failed_obs = worker::observe(&plan, &process_output(exit_code, stdout.clone()));
        assert_eq!(failed_obs.class, crate::operation::runtime::ObservationClass::DeterministicFailure);
        assert!(failed_obs.output.is_none());
    }

    // Malformed JSON fails closed.
    let malformed = worker::observe(&plan, &process_output(Some(0), b"{bad-json".to_vec()));
    assert_eq!(malformed.class, crate::operation::runtime::ObservationClass::DeterministicFailure);

    type CampaignMutation = fn(&mut serde_json::Value);
    let mutations: [(&str, CampaignMutation); 25] = [
        ("bugs_found=1", |v| v["bugs_found"] = serde_json::json!(1)),
        ("distinct_failing_assertions=1", |v| v["distinct_failing_assertions"] = serde_json::json!(1)),
        ("liveness_gaps_count=1", |v| v["liveness_gaps_count"] = serde_json::json!(1)),
        ("assertion_floor_failures=1", |v| v["assertion_floor_failures"] = serde_json::json!(1)),
        ("assertions_failed=1", |v| v["assertions_failed"] = serde_json::json!(1)),
        ("assertions_total=0", |v| v["assertions_total"] = serde_json::json!(0)),
        ("assertions_passed=0", |v| v["assertions_passed"] = serde_json::json!(0)),
        ("corrupted assertion sum", |v| v["assertions_passed"] = serde_json::json!(10)),
        ("unexercised under nonzero floor", |v| {
            v["assertions_passed"] = serde_json::json!(11);
            v["assertions_unexercised"] = serde_json::json!(1);
        }),
        ("collision_safe=false", |v| v["collision_safe_assertion_evidence"] = serde_json::json!(false)),
        ("outcome=bugs_found", |v| v["outcome"] = serde_json::json!("bugs_found")),
        ("exit_code=1", |v| v["exit_code"] = serde_json::json!(1)),
        ("wrong schema", |v| v["schema"] = serde_json::json!(SUMMARY_SCHEMA)),
        ("seeds_completed mismatch", |v| v["seeds_completed"] = serde_json::json!(2)),
        ("wrong seed value", |v| v["seeds"] = serde_json::json!([42, 43, 99])),
        ("duplicate seed in summary", |v| v["seeds"] = serde_json::json!([42, 42, 43])),
        ("total_rounds=0", |v| v["total_rounds"] = serde_json::json!(0)),
        ("num_vms mismatch", |v| v["num_vms"] = serde_json::json!(4)),
        ("exploration_mode mismatch", |v| v["exploration_mode"] = serde_json::json!("input-tree")),
        ("random_faults mismatch", |v| v["random_faults"] = serde_json::json!(false)),
        ("forged scenario when none admitted", |v| v["scenario"] = serde_json::json!("network-ring")),
        ("mismatched kernel_blake3", |v| v["kernel_blake3"] = serde_json::json!(raw_blake3(b"other-k"))),
        ("mismatched initrd_blake3", |v| v["initrd_blake3"] = serde_json::json!(raw_blake3(b"other-i"))),
        ("forged disk_image_blake3 when none admitted", |v| {
            v["disk_image_blake3"] = serde_json::json!(raw_blake3(b"unsolicited-disk"));
        }),
        ("unknown extra field", |v| v["forged_extra"] = serde_json::json!(true)),
    ];
    for (label, mutate) in mutations {
        let mut doc = clean_campaign_summary(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "campaign tampered case '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
    }

    // Mismatched scenario / mismatched or missing disk_image_blake3 on pinned campaign fail closed.
    for (label, mutate) in [
        (
            "scenario mismatch",
            (|v: &mut serde_json::Value| v["scenario"] = serde_json::json!("network-ring")) as CampaignMutation,
        ),
        ("scenario null when pinned", |v| v["scenario"] = serde_json::Value::Null),
        ("disk_image_blake3 mismatch", |v| {
            v["disk_image_blake3"] = serde_json::json!(raw_blake3(b"wrong-disk"));
        }),
        ("disk_image_blake3 null when pinned", |v| v["disk_image_blake3"] = serde_json::Value::Null),
    ] {
        let mut doc = pinned_summary.clone();
        mutate(&mut doc);
        let obs = worker::observe(&pinned_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "pinned campaign case '{label}' must fail closed"
        );
    }
}

#[test]
fn campaign_cli_plan_workflow_promotion_and_isolated_output_dir_conflict_detection() {
    #[derive(clap::Parser)]
    struct TestCli {
        #[command(flatten)]
        args: crate::operation::cli::CommandArgs,
    }

    let fixture = make_fixture();
    let arguments = valid_campaign_arguments_json(&fixture);
    let expected_plan = admit_campaign_fixture_plan(&fixture, &arguments);

    let parsed = <TestCli as clap::Parser>::try_parse_from([
        "operation",
        "plan-chaoscontrol",
        "--executable",
        fixture.executable.to_str().unwrap(),
        "--repository-root",
        fixture.repo_root.to_str().unwrap(),
        "--method",
        CAMPAIGN_METHOD,
        "--arguments-json",
        &arguments.to_string(),
    ])
    .expect("parse plan-chaoscontrol --method campaign");
    let crate::operation::cli::Command::PlanChaoscontrol(plan_args) = parsed.args.command else {
        panic!("expected PlanChaoscontrol command");
    };
    assert_eq!(plan_args.method, CAMPAIGN_METHOD);

    let one_shot_plan = crate::operation::cli::admit_chaoscontrol_plan(&plan_args).expect("admit campaign plan");
    assert_eq!(one_shot_plan, expected_plan);

    let credentials = crate::credentials::EnvironmentCredentialProvider::from_current_env(&[]);
    let prepared = crate::operation::runtime::prepare_process_request(&one_shot_plan, &credentials, None)
        .expect("prepare campaign request");
    assert_eq!(prepared.process.args.first().map(String::as_str), Some("campaign"));

    let stdout = serde_json::to_vec(&clean_campaign_summary(&fixture)).expect("encode");
    let observed = crate::operation::runtime::classify_process_output(
        &one_shot_plan,
        process_output(Some(0), stdout),
        &prepared.secret_values,
        None,
    )
    .expect("classify campaign output");
    assert_eq!(observed.class, crate::operation::runtime::ObservationClass::Completed);

    let (workflow, _) =
        crate::operation::promotion::workflow_for_plan(&one_shot_plan, "chaoscontrol-campaign").expect("promote");
    assert!(crate::workflow_validation::validate_workflow(&workflow).is_empty());

    // isolated_output_dir normalizes campaign output_dir and detects collisions with run/campaign
    // plans.
    let mut camp_a_args = valid_campaign_arguments_json(&fixture);
    camp_a_args["output_dir"] = serde_json::json!("/tmp/cc-camp-a");
    let mut camp_a_alias_args = valid_campaign_arguments_json(&fixture);
    camp_a_alias_args["output_dir"] = serde_json::json!("/tmp//./cc-camp-a/");
    let mut camp_b_args = valid_campaign_arguments_json(&fixture);
    camp_b_args["output_dir"] = serde_json::json!("/tmp/cc-camp-b");
    let mut run_a_args = valid_arguments_json(&fixture);
    run_a_args["output_dir"] = serde_json::json!("/tmp/cc-camp-a/");

    let camp_a = admit_campaign_fixture_plan(&fixture, &camp_a_args);
    let camp_a_alias = admit_campaign_fixture_plan(&fixture, &camp_a_alias_args);
    let camp_b = admit_campaign_fixture_plan(&fixture, &camp_b_args);
    let run_a = admit_fixture_plan(&fixture, &run_a_args);

    let expected_a = route::NormalizedAbsPath::parse("/tmp/cc-camp-a").expect("path a");
    let expected_b = route::NormalizedAbsPath::parse("/tmp/cc-camp-b").expect("path b");
    assert_eq!(route::isolated_output_dir(&camp_a), Some(expected_a.clone()));
    assert_eq!(route::isolated_output_dir(&camp_a_alias), Some(expected_a.clone()));
    assert_eq!(route::isolated_output_dir(&run_a), Some(expected_a));
    assert_eq!(route::isolated_output_dir(&camp_b), Some(expected_b));
    assert_eq!(route::isolated_output_dir(&camp_a), route::isolated_output_dir(&camp_a_alias));
    assert_eq!(route::isolated_output_dir(&camp_a), route::isolated_output_dir(&run_a));
    assert_ne!(route::isolated_output_dir(&camp_a), route::isolated_output_dir(&camp_b));
}

#[test]
fn bounded_timeout_secs_and_workers_per_seed_enforce_ranges_and_wire_forwarding() {
    // BoundedTimeoutSecs: 60..=1800, default 600.
    assert_eq!(route::BoundedTimeoutSecs::MIN_TIMEOUT_SECS, 60);
    assert_eq!(route::BoundedTimeoutSecs::MAX_TIMEOUT_SECS, 1_800);
    assert_eq!(route::BoundedTimeoutSecs::DEFAULT_TIMEOUT_SECS, 600);
    assert_eq!(route::BoundedTimeoutSecs::default().get(), 600);
    assert_eq!(route::BOUNDS.timeout_seconds, 600);

    for valid in [60_u64, 600, 1_800] {
        let parsed = route::BoundedTimeoutSecs::new(valid).expect("valid timeout_secs");
        assert_eq!(parsed.get(), valid);
        assert_eq!(u64::from(parsed), valid);
        assert_eq!(parsed.to_string(), valid.to_string());
        assert_eq!(route::BoundedTimeoutSecs::try_from(valid), Ok(parsed));
        let roundtrip: route::BoundedTimeoutSecs =
            serde_json::from_value(serde_json::json!(valid)).expect("deserialize valid timeout_secs");
        assert_eq!(roundtrip, parsed);
    }
    for bad in [0_u64, 1, 59, 1_801, 3_600, u64::MAX] {
        assert_eq!(
            route::BoundedTimeoutSecs::new(bad),
            Err(Error::InvalidArguments),
            "timeout_secs={bad} must fail closed"
        );
        assert!(
            serde_json::from_value::<route::BoundedTimeoutSecs>(serde_json::json!(bad)).is_err(),
            "Deserialize timeout_secs={bad} must fail closed"
        );
    }

    // BoundedWorkersPerSeed: 1..=64.
    assert_eq!(route::BoundedWorkersPerSeed::MIN_WORKERS_PER_SEED, 1);
    assert_eq!(route::BoundedWorkersPerSeed::MAX_WORKERS_PER_SEED, 64);
    for valid in [1_u64, 4, 64] {
        let parsed = route::BoundedWorkersPerSeed::new(valid).expect("valid workers_per_seed");
        assert_eq!(parsed.get(), valid);
        assert_eq!(u64::from(parsed), valid);
        assert_eq!(parsed.to_string(), valid.to_string());
        assert_eq!(route::BoundedWorkersPerSeed::try_from(valid), Ok(parsed));
        let roundtrip: route::BoundedWorkersPerSeed =
            serde_json::from_value(serde_json::json!(valid)).expect("deserialize valid workers_per_seed");
        assert_eq!(roundtrip, parsed);
    }
    for bad in [0_u64, 65, 128, u64::MAX] {
        assert_eq!(
            route::BoundedWorkersPerSeed::new(bad),
            Err(Error::InvalidArguments),
            "workers_per_seed={bad} must fail closed"
        );
        assert!(
            serde_json::from_value::<route::BoundedWorkersPerSeed>(serde_json::json!(bad)).is_err(),
            "Deserialize workers_per_seed={bad} must fail closed"
        );
    }

    // ProcessRequest::timeout_secs defaults to plan.bounds.timeout_seconds (600) and honors 60..=1800
    // across run, campaign, and repeatability_gate; <60 and >1800 fail closed.
    let fixture = make_fixture();
    for valid_timeout in [60_u64, 1_200, 1_800] {
        let mut run_args = valid_arguments_json(&fixture);
        run_args["timeout_secs"] = serde_json::json!(valid_timeout);
        let run_req = worker::process_request(&admit_fixture_plan(&fixture, &run_args)).expect("run timeout");
        assert_eq!(run_req.timeout_secs, valid_timeout);

        let mut camp_args = valid_campaign_arguments_json(&fixture);
        camp_args["timeout_secs"] = serde_json::json!(valid_timeout);
        let camp_req =
            worker::process_request(&admit_campaign_fixture_plan(&fixture, &camp_args)).expect("campaign timeout");
        assert_eq!(camp_req.timeout_secs, valid_timeout);

        let mut rep_args = valid_repeatability_arguments_json(&fixture);
        rep_args["timeout_secs"] = serde_json::json!(valid_timeout);
        let rep_req = worker::process_request(&admit_repeatability_fixture_plan(&fixture, &rep_args))
            .expect("repeatability timeout");
        assert_eq!(rep_req.timeout_secs, valid_timeout);
    }

    for bad_timeout in [0_u64, 59, 1_801] {
        let mut run_args = valid_arguments_json(&fixture);
        run_args["timeout_secs"] = serde_json::json!(bad_timeout);
        assert_eq!(
            worker::process_request(&admit_fixture_plan(&fixture, &run_args)),
            Err(Error::InvalidArguments),
            "run timeout_secs={bad_timeout} must fail"
        );

        let mut camp_args = valid_campaign_arguments_json(&fixture);
        camp_args["timeout_secs"] = serde_json::json!(bad_timeout);
        assert_eq!(
            worker::process_request(&admit_campaign_fixture_plan(&fixture, &camp_args)),
            Err(Error::InvalidArguments),
            "campaign timeout_secs={bad_timeout} must fail"
        );

        let mut rep_args = valid_repeatability_arguments_json(&fixture);
        rep_args["timeout_secs"] = serde_json::json!(bad_timeout);
        assert_eq!(
            worker::process_request(&admit_repeatability_fixture_plan(&fixture, &rep_args)),
            Err(Error::InvalidArguments),
            "repeatability timeout_secs={bad_timeout} must fail"
        );
    }

    // Campaign workers_per_seed forwards `--workers-per-seed <N>` when set, omits when absent,
    // and rejects out-of-range values (<1 or >64).
    let base_camp_req =
        worker::process_request(&admit_campaign_fixture_plan(&fixture, &valid_campaign_arguments_json(&fixture)))
            .expect("base campaign request");
    assert_eq!(base_camp_req.timeout_secs, 600);
    assert!(!base_camp_req.args.iter().any(|arg| arg == "--workers-per-seed"));

    for workers in [1_u64, 8, 64] {
        let mut camp_args = valid_campaign_arguments_json(&fixture);
        camp_args["workers_per_seed"] = serde_json::json!(workers);
        let req =
            worker::process_request(&admit_campaign_fixture_plan(&fixture, &camp_args)).expect("campaign workers");
        let pos = req.args.iter().position(|arg| arg == "--workers-per-seed").expect("--workers-per-seed flag");
        assert_eq!(req.args[pos + 1], workers.to_string());
        assert_eq!(req.args.last().map(String::as_str), Some("--json"));
    }

    for bad_workers in [0_u64, 65] {
        let mut camp_args = valid_campaign_arguments_json(&fixture);
        camp_args["workers_per_seed"] = serde_json::json!(bad_workers);
        assert_eq!(
            worker::process_request(&admit_campaign_fixture_plan(&fixture, &camp_args)),
            Err(Error::InvalidArguments),
            "campaign workers_per_seed={bad_workers} must fail"
        );
    }
}

#[test]
fn repeatability_gate_supports_pinned_disk_image_and_helical_scenario_and_fails_closed() {
    let fixture = make_fixture();

    // Full pinned disk_image + helical scenario + timeout_secs.
    let mut args = valid_repeatability_arguments_json(&fixture);
    args["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    args["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    args["scenario"] = serde_json::json!("volatile-write-ring");
    args["scenario_phase_ticks"] = serde_json::json!(2500);
    args["scenario_turns"] = serde_json::json!(8);
    args["timeout_secs"] = serde_json::json!(1_500);

    let plan = admit_repeatability_fixture_plan(&fixture, &args);
    let request = worker::process_request(&plan).expect("repeatability with disk_image and scenario");
    assert_eq!(request.timeout_secs, 1_500);

    let disk_pos = request.args.iter().position(|arg| arg == "--disk-image").expect("--disk-image");
    assert_eq!(request.args[disk_pos + 1], fixture.disk_image.to_str().unwrap());
    let sc_pos = request.args.iter().position(|arg| arg == "--scenario").expect("--scenario");
    assert_eq!(request.args[sc_pos + 1], "volatile-write-ring");
    let ticks_pos =
        request.args.iter().position(|arg| arg == "--scenario-phase-ticks").expect("--scenario-phase-ticks");
    assert_eq!(request.args[ticks_pos + 1], "2500");
    let turns_pos = request.args.iter().position(|arg| arg == "--scenario-turns").expect("--scenario-turns");
    assert_eq!(request.args[turns_pos + 1], "8");
    assert_eq!(request.args.last().map(String::as_str), Some("--json"));

    // Omitting disk_image and scenario omits all 4 flags (100% backwards compatible).
    let base_plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));
    let base_req = worker::process_request(&base_plan).expect("base repeatability request");
    assert_eq!(base_req.timeout_secs, 600);
    for absent in [
        "--disk-image",
        "--scenario",
        "--scenario-phase-ticks",
        "--scenario-turns",
    ] {
        assert!(!base_req.args.iter().any(|arg| arg == absent), "unexpected flag {absent}");
    }

    // Half-paired disk_image / disk_image_blake3 must fail closed.
    let mut only_disk = valid_repeatability_arguments_json(&fixture);
    only_disk["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    assert_eq!(
        worker::process_request(&admit_repeatability_fixture_plan(&fixture, &only_disk)),
        Err(Error::InvalidArguments)
    );

    let mut only_digest = valid_repeatability_arguments_json(&fixture);
    only_digest["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    assert_eq!(
        worker::process_request(&admit_repeatability_fixture_plan(&fixture, &only_digest)),
        Err(Error::InvalidArguments)
    );

    // BLAKE3 mismatch on disk_image fails closed with IdentityMismatch.
    let mut wrong_disk_hash = args.clone();
    wrong_disk_hash["disk_image_blake3"] = serde_json::json!(raw_blake3(b"tampered-repeatability-disk"));
    assert_eq!(
        worker::process_request(&admit_repeatability_fixture_plan(&fixture, &wrong_disk_hash)),
        Err(Error::IdentityMismatch)
    );

    // Symlink disk_image fails closed with ArtifactUnavailable.
    #[cfg(unix)]
    {
        let disk_link = fixture._root.path().join("rep-disk.link");
        std::os::unix::fs::symlink(&fixture.disk_image, &disk_link).expect("symlink rep disk");
        let mut symlink_disk = args.clone();
        symlink_disk["disk_image"] = serde_json::json!(disk_link.to_str().unwrap());
        assert_eq!(
            worker::process_request(&admit_repeatability_fixture_plan(&fixture, &symlink_disk)),
            Err(Error::ArtifactUnavailable)
        );
    }

    // Invalid scenario / zero phase ticks / zero turns / scenario params without scenario fail closed.
    type ArgsMutation = fn(&mut serde_json::Value);
    for (label, mutate) in [
        (
            "unknown scenario",
            (|v: &mut serde_json::Value| v["scenario"] = serde_json::json!("unknown-ring")) as ArgsMutation,
        ),
        ("scenario_phase_ticks == 0", |v| {
            v["scenario"] = serde_json::json!("network-ring");
            v["scenario_phase_ticks"] = serde_json::json!(0);
        }),
        ("scenario_turns == 0", |v| {
            v["scenario"] = serde_json::json!("network-ring");
            v["scenario_turns"] = serde_json::json!(0);
        }),
        ("scenario_phase_ticks without scenario", |v| {
            v["scenario_phase_ticks"] = serde_json::json!(1000);
        }),
        ("scenario_turns without scenario", |v| {
            v["scenario_turns"] = serde_json::json!(4);
        }),
    ] {
        let mut bad = valid_repeatability_arguments_json(&fixture);
        mutate(&mut bad);
        assert_eq!(
            worker::process_request(&admit_repeatability_fixture_plan(&fixture, &bad)),
            Err(Error::InvalidArguments),
            "repeatability scenario case '{label}' must fail closed"
        );
    }

    // Observe accepts a receipt matching pinned disk_image + scenario*.
    let mut matching_receipt = clean_repeatability_receipt(&fixture);
    matching_receipt["config"]["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    matching_receipt["config"]["scenario"] = serde_json::json!("volatile-write-ring");
    matching_receipt["config"]["scenario_phase_ticks"] = serde_json::json!(2500);
    matching_receipt["config"]["scenario_turns"] = serde_json::json!(8);
    let parsed_cfg: worker::RepeatabilityGateConfig =
        serde_json::from_value(matching_receipt["config"].clone()).expect("deserialize config with disk + scenario");
    assert_eq!(parsed_cfg.disk_image.as_ref().map(route::NormalizedAbsPath::as_str), fixture.disk_image.to_str());
    assert_eq!(parsed_cfg.scenario, Some(route::ScenarioFamily::VolatileWriteRing));
    assert_eq!(parsed_cfg.scenario_phase_ticks, Some(2500));
    assert_eq!(parsed_cfg.scenario_turns, Some(8));
    let obs_match = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&matching_receipt).unwrap()));
    assert_eq!(obs_match.class, crate::operation::runtime::ObservationClass::Completed);

    // Observe fails closed when pinned disk_image or scenario* is omitted, mismatched, or forged.
    type ReceiptMutation = fn(&mut serde_json::Value);
    let pinned_rejections: [(&str, ReceiptMutation); 10] = [
        ("omitted disk_image when pinned", |v| {
            v["config"].as_object_mut().unwrap().remove("disk_image");
        }),
        ("mismatched disk_image", |v| {
            v["config"]["disk_image"] = serde_json::json!("/tmp/other-disk.img");
        }),
        ("relative disk_image", |v| {
            v["config"]["disk_image"] = serde_json::json!("relative/disk.img");
        }),
        ("omitted scenario when pinned", |v| {
            v["config"].as_object_mut().unwrap().remove("scenario");
        }),
        ("mismatched scenario", |v| {
            v["config"]["scenario"] = serde_json::json!("network-ring");
        }),
        ("forged unknown scenario", |v| {
            v["config"]["scenario"] = serde_json::json!("bogus-ring");
        }),
        ("omitted scenario_phase_ticks when pinned", |v| {
            v["config"].as_object_mut().unwrap().remove("scenario_phase_ticks");
        }),
        ("mismatched scenario_phase_ticks", |v| {
            v["config"]["scenario_phase_ticks"] = serde_json::json!(1000);
        }),
        ("omitted scenario_turns when pinned", |v| {
            v["config"].as_object_mut().unwrap().remove("scenario_turns");
        }),
        ("mismatched scenario_turns", |v| {
            v["config"]["scenario_turns"] = serde_json::json!(4);
        }),
    ];
    for (label, mutate) in pinned_rejections {
        let mut doc = matching_receipt.clone();
        mutate(&mut doc);
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "pinned repeatability disk/scenario case '{label}' must fail closed"
        );
    }

    // Observe fails closed when unpinned invocation receives unsolicited disk_image or scenario*.
    let unsolicited_cases: [(&str, ReceiptMutation); 4] = [
        ("unsolicited disk_image", |v| {
            v["config"]["disk_image"] = serde_json::json!("/tmp/unsolicited.img");
        }),
        ("unsolicited scenario", |v| {
            v["config"]["scenario"] = serde_json::json!("degraded-io-ring");
        }),
        ("unsolicited scenario_phase_ticks", |v| {
            v["config"]["scenario_phase_ticks"] = serde_json::json!(1000);
        }),
        ("unsolicited scenario_turns", |v| {
            v["config"]["scenario_turns"] = serde_json::json!(6);
        }),
    ];
    for (label, mutate) in unsolicited_cases {
        let mut doc = clean_repeatability_receipt(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&base_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "unsolicited repeatability case '{label}' must fail closed"
        );
    }

    // When scenario is pinned without scenario_phase_ticks/scenario_turns, receipts omitting them
    // are accepted, while unsolicited scenario_phase_ticks/scenario_turns (positive or zero) fail
    // closed.
    let mut scenario_only_args = valid_repeatability_arguments_json(&fixture);
    scenario_only_args["scenario"] = serde_json::json!("degraded-io-ring");
    let scenario_only_plan = admit_repeatability_fixture_plan(&fixture, &scenario_only_args);

    let mut receipt_no_params = clean_repeatability_receipt(&fixture);
    receipt_no_params["config"]["scenario"] = serde_json::json!("degraded-io-ring");
    assert_eq!(
        worker::observe(&scenario_only_plan, &process_output(Some(0), serde_json::to_vec(&receipt_no_params).unwrap()))
            .class,
        crate::operation::runtime::ObservationClass::Completed
    );

    let mut receipt_unsolicited_params = receipt_no_params.clone();
    receipt_unsolicited_params["config"]["scenario_phase_ticks"] = serde_json::json!(1000);
    receipt_unsolicited_params["config"]["scenario_turns"] = serde_json::json!(6);
    assert_eq!(
        worker::observe(
            &scenario_only_plan,
            &process_output(Some(0), serde_json::to_vec(&receipt_unsolicited_params).unwrap())
        )
        .class,
        crate::operation::runtime::ObservationClass::DeterministicFailure
    );

    let mut receipt_zero_ticks = receipt_no_params.clone();
    receipt_zero_ticks["config"]["scenario_phase_ticks"] = serde_json::json!(0);
    assert_eq!(
        worker::observe(
            &scenario_only_plan,
            &process_output(Some(0), serde_json::to_vec(&receipt_zero_ticks).unwrap())
        )
        .class,
        crate::operation::runtime::ObservationClass::DeterministicFailure
    );

    let mut receipt_zero_turns = receipt_no_params;
    receipt_zero_turns["config"]["scenario_turns"] = serde_json::json!(0);
    assert_eq!(
        worker::observe(
            &scenario_only_plan,
            &process_output(Some(0), serde_json::to_vec(&receipt_zero_turns).unwrap())
        )
        .class,
        crate::operation::runtime::ObservationClass::DeterministicFailure
    );
}

#[test]
fn frontier_policy_enum_and_campaign_receipt_gates_fail_closed() {
    // FrontierPolicy wire encoding, Display, Deserialize, and release eligibility.
    for (wire, expected, eligible) in [
        ("campaign", worker::FrontierPolicy::Campaign, true),
        ("legacy-diagnostic", worker::FrontierPolicy::LegacyDiagnostic, false),
        ("reward-ucb", worker::FrontierPolicy::RewardUcb, false),
    ] {
        assert_eq!(worker::FrontierPolicy::parse(wire), Some(expected));
        assert_eq!(expected.as_str(), wire);
        assert_eq!(expected.to_string(), wire);
        assert_eq!(expected.is_release_eligible(), eligible);
        let decoded: worker::FrontierPolicy =
            serde_json::from_value(serde_json::json!(wire)).expect("deserialize FrontierPolicy");
        assert_eq!(decoded, expected);
    }

    for bad in [
        "",
        "bogus",
        "coverage_guided",
        "legacy",
        "campaign-candidate",
        "Campaign",
        "legacy_diagnostic",
        "reward_ucb",
    ] {
        assert_eq!(worker::FrontierPolicy::parse(bad), None, "parse must reject {bad:?}");
        assert!(
            serde_json::from_value::<worker::FrontierPolicy>(serde_json::json!(bad)).is_err(),
            "Deserialize must reject {bad:?}"
        );
    }

    let fixture = make_fixture();
    let run_plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));
    let campaign_plan = admit_campaign_fixture_plan(&fixture, &valid_campaign_arguments_json(&fixture));

    // Diagnostic policies deserialize cleanly as typed summaries but fail closed in both run and
    // campaign observe.
    for policy in ["legacy-diagnostic", "reward-ucb"] {
        let mut run_doc = clean_summary(&fixture);
        run_doc["frontier_policy"] = serde_json::json!(policy);
        let parsed_run: worker::RunSummary =
            serde_json::from_value(run_doc.clone()).expect("diagnostic RunSummary deserializes");
        assert!(!parsed_run.frontier_policy.is_release_eligible());
        let run_obs = worker::observe(&run_plan, &process_output(Some(0), serde_json::to_vec(&run_doc).unwrap()));
        assert_eq!(
            run_obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "observe(run) must fail closed for frontier_policy={policy}"
        );
        assert!(run_obs.output.is_none());
        assert!(run_obs.output_identity.is_none());

        let mut camp_doc = clean_campaign_summary(&fixture);
        camp_doc["frontier_policy"] = serde_json::json!(policy);
        let parsed_camp: worker::CampaignSummary =
            serde_json::from_value(camp_doc.clone()).expect("diagnostic CampaignSummary deserializes");
        assert!(!parsed_camp.frontier_policy.is_release_eligible());
        let camp_obs =
            worker::observe(&campaign_plan, &process_output(Some(0), serde_json::to_vec(&camp_doc).unwrap()));
        assert_eq!(
            camp_obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "observe(campaign) must fail closed for frontier_policy={policy}"
        );
        assert!(camp_obs.output.is_none());
        assert!(camp_obs.output_identity.is_none());
    }

    // Unknown frontier_policy strings fail at Deserialize AND fail closed in observe for both run and
    // campaign.
    for bad_policy in ["bogus", "coverage_guided", "legacy"] {
        let mut run_doc = clean_summary(&fixture);
        run_doc["frontier_policy"] = serde_json::json!(bad_policy);
        assert!(
            serde_json::from_value::<worker::RunSummary>(run_doc.clone()).is_err(),
            "RunSummary Deserialize must reject frontier_policy={bad_policy}"
        );
        let run_obs = worker::observe(&run_plan, &process_output(Some(0), serde_json::to_vec(&run_doc).unwrap()));
        assert_eq!(run_obs.class, crate::operation::runtime::ObservationClass::DeterministicFailure);

        let mut camp_doc = clean_campaign_summary(&fixture);
        camp_doc["frontier_policy"] = serde_json::json!(bad_policy);
        assert!(
            serde_json::from_value::<worker::CampaignSummary>(camp_doc.clone()).is_err(),
            "CampaignSummary Deserialize must reject frontier_policy={bad_policy}"
        );
        let camp_obs =
            worker::observe(&campaign_plan, &process_output(Some(0), serde_json::to_vec(&camp_doc).unwrap()));
        assert_eq!(camp_obs.class, crate::operation::runtime::ObservationClass::DeterministicFailure);
    }

    // Swapped, duplicated, truncated, or mismatched seeds and mismatched min_assertion_exercise fail
    // closed.
    type CampaignMutation = fn(&mut serde_json::Value);
    let strict_range_rejections: [(&str, CampaignMutation); 6] = [
        ("swapped range seeds", |v| v["seeds"] = serde_json::json!([42, 44, 43])),
        ("duplicated range seeds", |v| v["seeds"] = serde_json::json!([42, 42, 43])),
        ("truncated range seeds", |v| v["seeds"] = serde_json::json!([42, 43])),
        ("lower min_assertion_exercise", |v| v["min_assertion_exercise"] = serde_json::json!(1)),
        ("higher min_assertion_exercise", |v| v["min_assertion_exercise"] = serde_json::json!(3)),
        ("unexpected disk_image_blake3 when unpinned", |v| {
            v["disk_image_blake3"] = serde_json::json!(raw_blake3(b"unsolicited"));
        }),
    ];
    for (label, mutate) in strict_range_rejections {
        let mut doc = clean_campaign_summary(&fixture);
        mutate(&mut doc);
        let obs = worker::observe(&campaign_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "campaign strict check '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
    }

    // Explicit seed list with pinned disk_image: swapped seeds or missing/omitted/mismatched
    // disk_image_blake3 fail closed.
    let mut explicit_pinned_args = valid_campaign_arguments_json(&fixture);
    explicit_pinned_args.as_object_mut().unwrap().remove("seed");
    explicit_pinned_args.as_object_mut().unwrap().remove("campaign_seeds");
    explicit_pinned_args["seeds"] = serde_json::json!([100, 200, 300]);
    explicit_pinned_args["disk_image"] = serde_json::json!(fixture.disk_image.to_str().unwrap());
    explicit_pinned_args["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    let explicit_pinned_plan = admit_campaign_fixture_plan(&fixture, &explicit_pinned_args);

    let mut explicit_clean = clean_campaign_summary(&fixture);
    explicit_clean["seeds"] = serde_json::json!([100, 200, 300]);
    explicit_clean["disk_image_blake3"] = serde_json::json!(fixture.disk_image_blake3);
    assert_eq!(
        worker::observe(&explicit_pinned_plan, &process_output(Some(0), serde_json::to_vec(&explicit_clean).unwrap()))
            .class,
        crate::operation::runtime::ObservationClass::Completed
    );

    let explicit_rejections: [(&str, CampaignMutation); 5] = [
        ("swapped explicit seeds", |v| v["seeds"] = serde_json::json!([300, 100, 200])),
        ("duplicated explicit seeds", |v| v["seeds"] = serde_json::json!([100, 100, 200])),
        ("mismatched disk_image_blake3", |v| {
            v["disk_image_blake3"] = serde_json::json!(raw_blake3(b"tampered-disk"));
        }),
        ("null disk_image_blake3 when pinned", |v| {
            v["disk_image_blake3"] = serde_json::Value::Null;
        }),
        ("omitted disk_image_blake3 when pinned", |v| {
            v.as_object_mut().unwrap().remove("disk_image_blake3");
        }),
    ];
    for (label, mutate) in explicit_rejections {
        let mut doc = explicit_clean.clone();
        mutate(&mut doc);
        let obs = worker::observe(&explicit_pinned_plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "explicit pinned campaign case '{label}' must fail closed"
        );
    }

    // Valid min_assertion_exercise == 0 permits unexercised assertions when assertion counts sum
    // cleanly, while still requiring exact min_assertion_exercise equality.
    let mut zero_floor_args = valid_campaign_arguments_json(&fixture);
    zero_floor_args["min_assertion_exercise"] = serde_json::json!(0);
    let zero_floor_plan = admit_campaign_fixture_plan(&fixture, &zero_floor_args);

    let mut zero_floor_ok = clean_campaign_summary(&fixture);
    zero_floor_ok["min_assertion_exercise"] = serde_json::json!(0);
    zero_floor_ok["assertions_passed"] = serde_json::json!(10);
    zero_floor_ok["assertions_unexercised"] = serde_json::json!(2);
    assert_eq!(
        worker::observe(&zero_floor_plan, &process_output(Some(0), serde_json::to_vec(&zero_floor_ok).unwrap())).class,
        crate::operation::runtime::ObservationClass::Completed
    );

    let mut zero_floor_mismatch = zero_floor_ok;
    zero_floor_mismatch["min_assertion_exercise"] = serde_json::json!(1);
    assert_eq!(
        worker::observe(&zero_floor_plan, &process_output(Some(0), serde_json::to_vec(&zero_floor_mismatch).unwrap()))
            .class,
        crate::operation::runtime::ObservationClass::DeterministicFailure
    );
}

#[test]
fn non_empty_non_claims_validates_entries_and_rejects_empty_blank_and_untyped_values() {
    let valid_entries = vec![
        "The receipt compares two bounded runs of one recorded configuration.".to_string(),
        "A match does not prove determinism for other seeds, hosts, kernels, or workloads.".to_string(),
    ];
    let claims = worker::NonEmptyNonClaims::new(valid_entries.clone()).expect("valid non_claims");
    assert_eq!(claims.as_slice(), valid_entries.as_slice());
    assert_eq!(claims.len(), 2);
    assert!(!claims.is_empty());
    assert_eq!(worker::NonEmptyNonClaims::try_from(valid_entries.clone()), Ok(claims.clone()));
    let encoded = serde_json::to_value(&claims).expect("serialize non_claims");
    let decoded: worker::NonEmptyNonClaims = serde_json::from_value(encoded).expect("deserialize non_claims");
    assert_eq!(decoded, claims);
    assert_eq!(decoded.into_inner(), valid_entries);

    let max_entry = "c".repeat(worker::NonEmptyNonClaims::MAX_ENTRY_BYTES);
    assert!(worker::NonEmptyNonClaims::new(vec![max_entry]).is_ok());
    let overlong_entry = "c".repeat(worker::NonEmptyNonClaims::MAX_ENTRY_BYTES + 1);
    let too_many_entries = vec!["valid claim".to_string(); worker::NonEmptyNonClaims::MAX_ENTRIES + 1];

    for bad_vec in [
        vec![],
        vec![String::new()],
        vec!["   ".to_string()],
        vec!["\t".to_string()],
        vec![" leading".to_string()],
        vec!["trailing ".to_string()],
        vec!["valid".to_string(), String::new()],
        vec!["bad\nnewline".to_string()],
        vec!["bad\0nul".to_string()],
        vec![overlong_entry.clone()],
        too_many_entries.clone(),
    ] {
        assert_eq!(worker::NonEmptyNonClaims::new(bad_vec), Err(Error::InvalidArguments));
    }

    let invalid_json_values = [
        serde_json::json!([]),
        serde_json::json!([""]),
        serde_json::json!(["   "]),
        serde_json::json!([" leading"]),
        serde_json::json!(["trailing "]),
        serde_json::json!(["bad\nclaim"]),
        serde_json::json!([null]),
        serde_json::json!([42]),
        serde_json::json!([true]),
        serde_json::json!([{"claim": "object"}]),
        serde_json::json!([["nested"]]),
        serde_json::json!(["valid", 99]),
        serde_json::json!(["valid", null]),
        serde_json::json!("not-an-array"),
        serde_json::json!(null),
        serde_json::json!({}),
        serde_json::json!([overlong_entry]),
        serde_json::json!(too_many_entries),
    ];
    for bad_json in &invalid_json_values {
        assert!(
            serde_json::from_value::<worker::NonEmptyNonClaims>(bad_json.clone()).is_err(),
            "NonEmptyNonClaims must reject {bad_json}"
        );
    }

    // All three receipt types reject empty, blank, untrimmed, or non-string non_claims
    // both at Deserialize and through fail-closed observe.
    let fixture = make_fixture();
    let run_plan = admit_fixture_plan(&fixture, &valid_arguments_json(&fixture));
    let camp_plan = admit_campaign_fixture_plan(&fixture, &valid_campaign_arguments_json(&fixture));
    let rep_plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));

    for bad_claims in [
        serde_json::json!([]),
        serde_json::json!([""]),
        serde_json::json!(["   "]),
        serde_json::json!([null]),
        serde_json::json!([123]),
        serde_json::json!([{"forged": true}]),
    ] {
        let mut run_doc = clean_summary(&fixture);
        run_doc["non_claims"] = bad_claims.clone();
        assert!(serde_json::from_value::<worker::RunSummary>(run_doc.clone()).is_err());
        assert_eq!(
            worker::observe(&run_plan, &process_output(Some(0), serde_json::to_vec(&run_doc).unwrap())).class,
            crate::operation::runtime::ObservationClass::DeterministicFailure
        );

        let mut camp_doc = clean_campaign_summary(&fixture);
        camp_doc["non_claims"] = bad_claims.clone();
        assert!(serde_json::from_value::<worker::CampaignSummary>(camp_doc.clone()).is_err());
        assert_eq!(
            worker::observe(&camp_plan, &process_output(Some(0), serde_json::to_vec(&camp_doc).unwrap())).class,
            crate::operation::runtime::ObservationClass::DeterministicFailure
        );

        let mut rep_doc = clean_repeatability_receipt(&fixture);
        rep_doc["non_claims"] = bad_claims;
        assert!(serde_json::from_value::<worker::RepeatabilityGateReceipt>(rep_doc.clone()).is_err());
        assert_eq!(
            worker::observe(&rep_plan, &process_output(Some(0), serde_json::to_vec(&rep_doc).unwrap())).class,
            crate::operation::runtime::ObservationClass::DeterministicFailure
        );
    }
}

#[test]
fn repeatability_gate_rejects_forged_paths_outputs_rounds_and_unsolicited_optional_config() {
    // NormalizedAbsPath::is_strictly_within enforces path-component containment, not string prefix.
    let root = route::NormalizedAbsPath::parse("/tmp/out").expect("root");
    assert!(route::NormalizedAbsPath::parse("/tmp/out/none-first").unwrap().is_strictly_within(&root));
    assert!(route::NormalizedAbsPath::parse("/tmp/out/sub/none-first").unwrap().is_strictly_within(&root));
    assert!(!root.is_strictly_within(&root));
    assert!(!route::NormalizedAbsPath::parse("/tmp/out2/none-first").unwrap().is_strictly_within(&root));
    assert!(!route::NormalizedAbsPath::parse("/tmp/out-evil/none-first").unwrap().is_strictly_within(&root));
    assert!(!route::NormalizedAbsPath::parse("/tmp").unwrap().is_strictly_within(&root));

    let fixture = make_fixture();
    let plan = admit_repeatability_fixture_plan(&fixture, &valid_repeatability_arguments_json(&fixture));
    let out_root_str = fixture.output_dir.to_str().unwrap().to_string();

    // Canonical receipt matching chaoscontrol-explore's 4 NON_CLAIMS and exact flags passes cleanly.
    let mut realistic = clean_repeatability_receipt(&fixture);
    realistic["non_claims"] = serde_json::json!([
        "The receipt compares two bounded runs of one recorded configuration.",
        "A match does not prove determinism for other seeds, hosts, kernels, or workloads.",
        "Rounds with watchdog firings, discarded branches, or failed branches are excluded.",
        "No coverage-completeness, correctness, replay, or release-eligibility claim follows.",
    ]);
    let parsed_realistic: worker::RepeatabilityGateReceipt =
        serde_json::from_value(realistic.clone()).expect("deserialize realistic receipt");
    assert_eq!(parsed_realistic.config.kernel.as_str(), fixture.kernel.to_str().unwrap());
    assert_eq!(parsed_realistic.config.initrd.as_str(), fixture.initrd.to_str().unwrap());
    assert_eq!(parsed_realistic.first.output.as_str(), format!("{out_root_str}/none-first"));
    assert_eq!(parsed_realistic.second.output.as_str(), format!("{out_root_str}/none-second"));
    assert_eq!(parsed_realistic.non_claims.len(), 4);
    assert_eq!(
        worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&realistic).unwrap())).class,
        crate::operation::runtime::ObservationClass::Completed
    );

    // Invalid path / numeric bounds fail at RepeatabilityGateReceipt Deserialize AND observe.
    type ReceiptMutation = fn(&mut serde_json::Value);
    let deserialize_rejections: [(&str, ReceiptMutation); 12] = [
        ("relative config.kernel", |v| v["config"]["kernel"] = serde_json::json!("relative/vmlinux")),
        ("traversal config.kernel", |v| v["config"]["kernel"] = serde_json::json!("/tmp/../etc/vmlinux")),
        ("relative config.initrd", |v| v["config"]["initrd"] = serde_json::json!("relative/initrd.cpio")),
        ("traversal config.initrd", |v| v["config"]["initrd"] = serde_json::json!("/tmp/../etc/initrd")),
        ("relative first.output", |v| v["first"]["output"] = serde_json::json!("relative/first")),
        ("traversal second.output", |v| v["second"]["output"] = serde_json::json!("/tmp/out/../escape")),
        ("zero config.vms", |v| v["config"]["vms"] = serde_json::json!(0)),
        ("over-limit config.vms", |v| v["config"]["vms"] = serde_json::json!(9)),
        ("zero config.max_frontier", |v| v["config"]["max_frontier"] = serde_json::json!(0)),
        ("over-limit config.max_frontier", |v| v["config"]["max_frontier"] = serde_json::json!(513)),
        ("under-limit config.memory_mb", |v| v["config"]["memory_mb"] = serde_json::json!(63)),
        ("over-limit config.memory_mb", |v| v["config"]["memory_mb"] = serde_json::json!(1_025)),
    ];
    for (label, mutate) in deserialize_rejections {
        let mut doc = clean_repeatability_receipt(&fixture);
        mutate(&mut doc);
        assert!(
            serde_json::from_value::<worker::RepeatabilityGateReceipt>(doc.clone()).is_err(),
            "RepeatabilityGateReceipt Deserialize must reject '{label}'"
        );
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "observe must reject '{label}'"
        );
    }

    // Forged receipts that deserialize cleanly as typed structs MUST fail closed in observe.
    let forged_cases: Vec<(&str, serde_json::Value)> = vec![
        ("wrong config.kernel", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["config"]["kernel"] = serde_json::json!("/tmp/forged-vmlinux");
            d
        }),
        ("wrong config.initrd", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["config"]["initrd"] = serde_json::json!("/tmp/forged-initrd.cpio");
            d
        }),
        ("duplicate first and second output", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["second"]["output"] = d["first"]["output"].clone();
            d
        }),
        ("lexically aliased duplicate output", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["second"]["output"] = serde_json::json!(format!("{out_root_str}//./none-first/"));
            d
        }),
        ("first.output equals output_root", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["first"]["output"] = serde_json::json!(out_root_str);
            d
        }),
        ("second.output equals output_root", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["second"]["output"] = serde_json::json!(out_root_str);
            d
        }),
        ("first.output sibling string-prefix escape", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["first"]["output"] = serde_json::json!(format!("{out_root_str}2/none-first"));
            d
        }),
        ("second.output sibling string-prefix escape", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["second"]["output"] = serde_json::json!(format!("{out_root_str}-evil/none-second"));
            d
        }),
        ("first.output outside output_root", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["first"]["output"] = serde_json::json!("/tmp/other-root/none-first");
            d
        }),
        ("second.output outside output_root", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["second"]["output"] = serde_json::json!("/tmp/other-root/none-second");
            d
        }),
        ("both runs under-report rounds (2 vs admitted 3)", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["first"]["rounds"] = serde_json::json!(2);
            d["second"]["rounds"] = serde_json::json!(2);
            d
        }),
        ("both runs over-report rounds (4 vs admitted 3)", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["first"]["rounds"] = serde_json::json!(4);
            d["second"]["rounds"] = serde_json::json!(4);
            d
        }),
        ("unsolicited max_frontier when unpinned", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["config"]["max_frontier"] = serde_json::json!(64);
            d
        }),
        ("unsolicited memory_mb when unpinned", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["config"]["memory_mb"] = serde_json::json!(256);
            d
        }),
        ("unsolicited extra_cmdline when unpinned", {
            let mut d = clean_repeatability_receipt(&fixture);
            d["config"]["extra_cmdline"] = serde_json::json!("forged_flag=1");
            d
        }),
    ];

    for (label, doc) in forged_cases {
        assert!(
            serde_json::from_value::<worker::RepeatabilityGateReceipt>(doc.clone()).is_ok(),
            "forged case '{label}' should deserialize as typed receipt before semantic validation"
        );
        let obs = worker::observe(&plan, &process_output(Some(0), serde_json::to_vec(&doc).unwrap()));
        assert_eq!(
            obs.class,
            crate::operation::runtime::ObservationClass::DeterministicFailure,
            "forged repeatability receipt '{label}' must fail closed"
        );
        assert!(obs.output.is_none());
        assert!(obs.output_identity.is_none());
        assert!(obs.redacted);
    }
}
