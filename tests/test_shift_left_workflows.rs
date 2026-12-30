//! Integration tests for the Wave A 6-Pillar shift-left Lattice workflows:
//! - Pillar #3: `workflows/adversarial-contract-first.ncl`
//! - Pillar #1: `workflows/diff-mutation-gate.ncl`
//! - Pillar #4: `workflows/continuous-fuzz-daemon.ncl`
//!
//! Exercises the real compiled `lattice` CLI binary across:
//! - `lattice import --check` (Nickel typechecking + graph lowering)
//! - `lattice lint --strict --json` (0 fatal diagnostics, 0 warnings)
//! - `lattice plan --json` (topological wave ordering, critical path, bounded timeouts, authority
//!   preflight)
//! - `lattice sim --all-branches --json` (0 deadlocks, 100% branch coverage)
//! - `lattice import` + `lattice authority inspect` (bounded capability audit; zero ambient
//!   network/exec escapes)

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

use lattice::shift_left::LINT_REPORT_SCHEMA;
use lattice::shift_left::PLAN_REPORT_SCHEMA;
use lattice::shift_left::SIM_REPORT_SCHEMA;
use lattice::shift_left::ScenarioStatus;
use lattice::shift_left::WorkflowLintReport;
use lattice::shift_left::WorkflowPlanReport;
use lattice::shift_left::WorkflowSimulationReport;

const ADVERSARIAL_CONTRACT_FIRST_PATH: &str = "workflows/adversarial-contract-first.ncl";
const DIFF_MUTATION_GATE_PATH: &str = "workflows/diff-mutation-gate.ncl";
const CONTINUOUS_FUZZ_DAEMON_PATH: &str = "workflows/continuous-fuzz-daemon.ncl";

struct WorkflowSpec {
    path: &'static str,
    name: &'static str,
    expected_nodes: usize,
    expected_edges: usize,
    expected_shell_grants: usize,
    expected_sim_scenarios: usize,
    expected_sim_branches: usize,
}

const SHIFT_LEFT_WORKFLOWS: &[WorkflowSpec] = &[
    WorkflowSpec {
        path: ADVERSARIAL_CONTRACT_FIRST_PATH,
        name: "adversarial-contract-first",
        expected_nodes: 10,
        expected_edges: 13,
        expected_shell_grants: 7,
        expected_sim_scenarios: 1,
        expected_sim_branches: 0,
    },
    WorkflowSpec {
        path: DIFF_MUTATION_GATE_PATH,
        name: "diff-mutation-gate",
        expected_nodes: 6,
        expected_edges: 6,
        expected_shell_grants: 4,
        expected_sim_scenarios: 2,
        expected_sim_branches: 2,
    },
    WorkflowSpec {
        path: CONTINUOUS_FUZZ_DAEMON_PATH,
        name: "continuous-fuzz-daemon",
        expected_nodes: 6,
        expected_edges: 6,
        expected_shell_grants: 4,
        expected_sim_scenarios: 2,
        expected_sim_branches: 2,
    },
];

fn lattice_binary() -> &'static str {
    env!("CARGO_BIN_EXE_lattice")
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workflow_path(rel: &str) -> PathBuf {
    manifest_dir().join(rel)
}

fn run_lattice(args: &[&str]) -> Output {
    Command::new(lattice_binary())
        .current_dir(manifest_dir())
        .args(args)
        .output()
        .expect("lattice binary executes")
}

fn run_lattice_with_config(config: &Path, args: &[&str]) -> Output {
    Command::new(lattice_binary())
        .current_dir(manifest_dir())
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .expect("lattice binary executes with isolated config")
}

fn assert_success(label: &str, output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "{label} failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code(),
    );
    stdout
}

fn write_isolated_config(config_path: &Path, data_dir: &Path) {
    let rendered = nickel_eval::to_nickel(&serde_json::json!({
        "data_dir": data_dir.to_string_lossy(),
        "default_timeout_secs": 60,
        "shell": "sh",
    }))
    .expect("isolated config renders to Nickel");
    std::fs::write(config_path, format!("{rendered}\n")).expect("isolated config writes");
}

fn node_wave_map(plan: &WorkflowPlanReport) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for (wave_idx, wave) in plan.waves.iter().enumerate() {
        for node_label in wave {
            let previous = map.insert(node_label.clone(), wave_idx);
            assert!(previous.is_none(), "node '{node_label}' appeared in multiple waves of '{}'", plan.workflow_name,);
        }
    }
    map
}

#[test]
fn shift_left_workflows_pass_cli_check_and_strict_lint() {
    for spec in SHIFT_LEFT_WORKFLOWS {
        let path = workflow_path(spec.path);
        let path_str = path.to_str().expect("UTF-8 workflow path");

        let check_out = run_lattice(&["import", "--check", path_str]);
        let check_stdout = assert_success(&format!("lattice import --check {}", spec.path), &check_out);
        assert!(
            check_stdout.contains(&format!("Checked '{}'", spec.name)),
            "unexpected check output for {}: {check_stdout}",
            spec.path,
        );
        assert!(
            check_stdout.contains(&format!("({} nodes, {} edges,", spec.expected_nodes, spec.expected_edges)),
            "unexpected node/edge count in check output for {}: {check_stdout}",
            spec.path,
        );
        assert!(
            check_stdout.contains("workflow_revision=blake3:"),
            "check output missing blake3 workflow revision for {}: {check_stdout}",
            spec.path,
        );

        let lint_out = run_lattice(&["lint", "--strict", "--json", path_str]);
        let lint_stdout = assert_success(&format!("lattice lint --strict --json {}", spec.path), &lint_out);
        let report: WorkflowLintReport =
            serde_json::from_str(&lint_stdout).expect("lattice lint --json emits valid WorkflowLintReport");
        assert_eq!(report.schema, LINT_REPORT_SCHEMA);
        assert_eq!(report.workflow_name, spec.name);
        assert!(report.strict, "strict mode must be reflected in lint report");
        assert!(report.passed, "strict lint failed for {}: {:?}", spec.path, report.diagnostics,);
        assert_eq!(
            report.fatal_count, 0,
            "expected 0 fatal lint diagnostics for {}, got: {:?}",
            spec.path, report.diagnostics,
        );
        assert_eq!(
            report.warning_count, 0,
            "expected 0 lint warnings for {}, got: {:?}",
            spec.path, report.diagnostics,
        );
        assert!(
            report.validation_diagnostics.is_empty(),
            "expected 0 validation diagnostics for {}, got: {:?}",
            spec.path,
            report.validation_diagnostics,
        );
    }
}

#[test]
fn adversarial_contract_first_plan_enforces_strict_three_phase_dag_ordering() {
    let path = workflow_path(ADVERSARIAL_CONTRACT_FIRST_PATH);
    let path_str = path.to_str().expect("UTF-8 workflow path");

    let plan_out = run_lattice(&["plan", "--json", path_str]);
    let plan_stdout = assert_success("lattice plan --json adversarial-contract-first", &plan_out);
    let plan: WorkflowPlanReport =
        serde_json::from_str(&plan_stdout).expect("lattice plan --json emits valid WorkflowPlanReport");

    assert_eq!(plan.schema, PLAN_REPORT_SCHEMA);
    assert_eq!(plan.workflow_name, "adversarial-contract-first");
    assert_eq!(plan.node_count, 10);
    assert_eq!(plan.edge_count, 13);
    assert!(!plan.has_cycle, "workflow DAG must be acyclic");
    assert!(
        plan.unbounded_nodes.is_empty(),
        "every executable node must declare a finite timeout bound; unbounded: {:?}",
        plan.unbounded_nodes,
    );
    assert!(plan.estimated_max_timeout_ms > 0);

    let wave_of = node_wave_map(&plan);
    let phase1_roots = ["proofcore_witnesses", "red_team_harness_red"];
    let phase1_gate = "phase1_adversarial_contract";
    let phase2_nodes = ["clippy_banlist_check", "adversarial_harness_green"];
    let phase2_gate = "phase2_implement_bounded";
    let phase3_nodes = ["diff_mutation_gate", "vein_dedup_guard"];
    let phase3_gate = "phase3_shift_left_certify";
    let final_cert = "merge_certification";

    assert_eq!(plan.waves.len(), 7, "expected 7 topological waves, got: {:?}", plan.waves);
    assert_eq!(wave_of[phase1_roots[0]], 0);
    assert_eq!(wave_of[phase1_roots[1]], 0);
    assert_eq!(wave_of[phase1_gate], 1);
    assert_eq!(wave_of[phase2_nodes[0]], 2);
    assert_eq!(wave_of[phase2_nodes[1]], 2);
    assert_eq!(wave_of[phase2_gate], 3);
    assert_eq!(wave_of[phase3_nodes[0]], 4);
    assert_eq!(wave_of[phase3_nodes[1]], 4);
    assert_eq!(wave_of[phase3_gate], 5);
    assert_eq!(wave_of[final_cert], 6);

    for p1 in phase1_roots {
        assert!(wave_of[p1] < wave_of[phase1_gate]);
        for p2 in phase2_nodes {
            assert!(wave_of[p1] < wave_of[p2], "Phase 2 node '{p2}' must strictly depend on Phase 1 node '{p1}'",);
        }
    }
    for p2 in phase2_nodes {
        assert!(wave_of[phase1_gate] < wave_of[p2]);
        assert!(wave_of[p2] < wave_of[phase2_gate]);
        for p3 in phase3_nodes {
            assert!(wave_of[p2] < wave_of[p3], "Phase 3 node '{p3}' must strictly depend on Phase 2 node '{p2}'",);
        }
    }
    for p3 in phase3_nodes {
        assert!(wave_of[phase2_gate] < wave_of[p3]);
        assert!(wave_of[p3] < wave_of[phase3_gate]);
    }
    assert!(wave_of[phase3_gate] < wave_of[final_cert]);
    assert_eq!(
        plan.critical_path_nodes.last().map(String::as_str),
        Some(final_cert),
        "critical path must terminate at merge_certification",
    );
}

#[test]
fn diff_mutation_gate_and_continuous_fuzz_plans_preserve_topological_order() {
    // Pillar #1: diff-mutation-gate
    let mut_path = workflow_path(DIFF_MUTATION_GATE_PATH);
    let mut_stdout = assert_success(
        "lattice plan --json diff-mutation-gate",
        &run_lattice(&["plan", "--json", mut_path.to_str().expect("UTF-8 path")]),
    );
    let mut_plan: WorkflowPlanReport = serde_json::from_str(&mut_stdout).expect("valid diff-mutation-gate plan");
    assert_eq!(mut_plan.schema, PLAN_REPORT_SCHEMA);
    assert_eq!(mut_plan.workflow_name, "diff-mutation-gate");
    assert!(!mut_plan.has_cycle);
    assert!(mut_plan.unbounded_nodes.is_empty());
    let mut_waves = node_wave_map(&mut_plan);
    assert_eq!(mut_waves["extract_changed_rust_files"], 0);
    assert_eq!(mut_waves["route_has_rust_diff"], 1);
    assert_eq!(mut_waves["run_cargo_mutants"], 2);
    assert_eq!(mut_waves["record_no_rust_diff"], 2);
    assert_eq!(mut_waves["enforce_zero_missed_mutants"], 3);
    assert_eq!(mut_waves["mutation_gate_decision"], 4);

    // Pillar #4: continuous-fuzz-daemon
    let fuzz_path = workflow_path(CONTINUOUS_FUZZ_DAEMON_PATH);
    let fuzz_stdout = assert_success(
        "lattice plan --json continuous-fuzz-daemon",
        &run_lattice(&["plan", "--json", fuzz_path.to_str().expect("UTF-8 path")]),
    );
    let fuzz_plan: WorkflowPlanReport = serde_json::from_str(&fuzz_stdout).expect("valid continuous-fuzz-daemon plan");
    assert_eq!(fuzz_plan.schema, PLAN_REPORT_SCHEMA);
    assert_eq!(fuzz_plan.workflow_name, "continuous-fuzz-daemon");
    assert!(!fuzz_plan.has_cycle);
    assert!(fuzz_plan.unbounded_nodes.is_empty());
    let fuzz_waves = node_wave_map(&fuzz_plan);
    assert_eq!(fuzz_waves["discover_fuzz_targets"], 0);
    assert_eq!(fuzz_waves["run_bounded_fuzz_campaign"], 1);
    assert_eq!(fuzz_waves["route_crash_artifacts"], 2);
    assert_eq!(fuzz_waves["minimize_and_digest_crashes"], 3);
    assert_eq!(fuzz_waves["report_clean_corpus"], 3);
    assert_eq!(fuzz_waves["fuzz_campaign_summary"], 4);
}

#[test]
fn shift_left_workflows_pass_exhaustive_simulation_and_authority_audit() {
    let forbidden_authorities: BTreeSet<&str> = BTreeSet::from([
        "http_network",
        "credentials",
        "filesystem_write",
        "agent_model",
        "local_mutation",
    ]);

    let tmp_dir = tempfile::tempdir().expect("tempdir for isolated store");
    let data_dir = tmp_dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create isolated data dir");
    let config_path = tmp_dir.path().join("config.ncl");
    write_isolated_config(&config_path, &data_dir);

    for spec in SHIFT_LEFT_WORKFLOWS {
        let path = workflow_path(spec.path);
        let path_str = path.to_str().expect("UTF-8 workflow path");

        // 1. Static hygiene: never embed host-specific user home directory paths.
        let forbidden_host_prefix = concat!("/", "home", "/");
        let source = std::fs::read_to_string(&path).expect("workflow source reads");
        assert!(
            !source.contains(forbidden_host_prefix),
            "workflow {} must never embed host-specific user home paths",
            spec.path,
        );

        // 2. Exhaustive branch simulation: 0 deadlocks, 0 failed scenarios, full branch coverage.
        let sim_stdout = assert_success(
            &format!("lattice sim --all-branches --json {}", spec.path),
            &run_lattice(&["sim", "--all-branches", "--json", path_str]),
        );
        let sim: WorkflowSimulationReport =
            serde_json::from_str(&sim_stdout).expect("lattice sim --json emits valid report");
        assert_eq!(sim.schema, SIM_REPORT_SCHEMA);
        assert_eq!(sim.workflow_name, spec.name);
        assert_eq!(sim.scenarios_run, spec.expected_sim_scenarios);
        assert_eq!(sim.completed_scenarios, spec.expected_sim_scenarios);
        assert_eq!(sim.deadlocked_scenarios, 0, "deadlock detected in {}", spec.path);
        assert_eq!(sim.failed_scenarios, 0, "simulated failure detected in {}", spec.path);
        assert_eq!(sim.total_branches, spec.expected_sim_branches);
        assert_eq!(sim.branches_covered, spec.expected_sim_branches);
        for scenario in &sim.scenarios {
            assert_eq!(scenario.status, ScenarioStatus::Completed);
        }

        // 3. Plan authority preflight audit: strictly bounded to `local_shell`, zero unbounded nodes.
        let plan_stdout =
            assert_success(&format!("lattice plan --json {}", spec.path), &run_lattice(&["plan", "--json", path_str]));
        let plan: WorkflowPlanReport = serde_json::from_str(&plan_stdout).expect("valid plan report");
        assert!(plan.unbounded_nodes.is_empty(), "unbounded nodes in {}: {:?}", spec.path, plan.unbounded_nodes,);
        assert_eq!(
            plan.all_authorities,
            vec!["local_shell".to_string()],
            "workflow {} must only require bounded local_shell authority, got: {:?}",
            spec.path,
            plan.all_authorities,
        );
        for auth in &plan.all_authorities {
            assert!(
                !forbidden_authorities.contains(auth.as_str()),
                "forbidden ambient authority '{auth}' found in {}",
                spec.path,
            );
        }

        // 4. Persisted CLI authority inspection (`lattice import` + `lattice authority inspect`).
        assert_success(
            &format!("lattice import {}", spec.path),
            &run_lattice_with_config(&config_path, &["import", path_str]),
        );
        let inspect_stdout = assert_success(
            &format!("lattice authority inspect {}", spec.name),
            &run_lattice_with_config(&config_path, &["authority", "inspect", spec.name]),
        );
        let inspect_json: serde_json::Value =
            serde_json::from_str(&inspect_stdout).expect("authority inspect emits valid JSON");
        assert_eq!(
            inspect_json.get("schema").and_then(serde_json::Value::as_str),
            Some("lattice.standalone-effect-authority.v1"),
            "authority inspect schema mismatch for {}: {inspect_json}",
            spec.path,
        );
        for digest_field in ["workflow_revision", "machine_identity", "policy_ref"] {
            let value = inspect_json
                .get(digest_field)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_else(|| panic!("authority inspect missing {digest_field} for {}", spec.path));
            assert!(
                value.starts_with("blake3:"),
                "authority inspect {digest_field} must be blake3-pinned for {}, got: {value}",
                spec.path,
            );
        }
        let grants = inspect_json
            .get("grants")
            .and_then(serde_json::Value::as_array)
            .expect("authority inspect includes grants array");
        assert_eq!(grants.len(), spec.expected_shell_grants, "unexpected grant count for {}: {grants:?}", spec.path,);
        for grant in grants {
            assert_eq!(
                grant.get("ability").and_then(serde_json::Value::as_str),
                Some("process/execute"),
                "unexpected ability grant in {}: {grant}",
                spec.path,
            );
            assert_eq!(
                grant.get("operation").and_then(serde_json::Value::as_str),
                Some("lattice/shell"),
                "unexpected operation grant in {}: {grant}",
                spec.path,
            );
            let resource =
                grant.get("resource").and_then(serde_json::Value::as_str).expect("grant includes resource URI");
            assert!(resource.starts_with("lattice://process/"), "unexpected resource URI in {}: {resource}", spec.path,);
        }
    }
}
