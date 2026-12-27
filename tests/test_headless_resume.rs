//! End-to-end integration tests for `lattice run --resume <RUN_ID|latest>`.

use std::path::Path;
use std::process::Command;

use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::headless::HeadlessRunStatus;
use lattice::headless::HeadlessRunSummary;
use lattice::store::Store;

const STORE_FILE_NAME: &str = "lattice.redb";

fn init_store(temp_dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let config_path = temp_dir.join("config.ncl");
    let data_dir = temp_dir.join("data");
    let init = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--init")
        .output()
        .expect("init");
    assert!(init.status.success(), "init stderr: {}", String::from_utf8_lossy(&init.stderr));
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    (config_path, data_dir)
}

fn build_three_stage_workflow(
    name: &str,
    n0_log: &Path,
    n1_log: &Path,
    n1_gate: &Path,
    n2_gate: &Path,
    n2_out: &Path,
) -> Workflow {
    let mut workflow = Workflow::new(name, WorkflowTimestamp::epoch());
    let n0 = workflow.add_shell_node(
        "stage0",
        format!("printf 'x\\n' >> {:?}; printf 'payload-from-stage0'", n0_log.display().to_string()),
    );
    let n1 = workflow.add_shell_node(
        "stage1",
        format!(
            "stdin_val=$(cat); printf 'x\\n' >> {:?}; test -f {:?} || exit 7; printf '%s:stage1' \"$stdin_val\"",
            n1_log.display().to_string(),
            n1_gate.display().to_string(),
        ),
    );
    let n2 = workflow.add_shell_node(
        "stage2",
        format!(
            "stdin_val=$(cat); test -f {:?} || exit 9; printf '%s:stage2' \"$stdin_val\" > {:?}; printf 'done'",
            n2_gate.display().to_string(),
            n2_out.display().to_string(),
        ),
    );

    let n0_out = workflow.graph.node(n0).expect("n0").output_ports[0].id;
    let n1_in = workflow.graph.node(n1).expect("n1").input_ports[0].id;
    let n1_out = workflow.graph.node(n1).expect("n1").output_ports[0].id;
    let n2_in = workflow.graph.node(n2).expect("n2").input_ports[0].id;
    workflow.graph.add_edge(n0_out, n1_in).expect("edge n0->n1");
    workflow.graph.add_edge(n1_out, n2_in).expect("edge n1->n2");
    workflow
}

fn line_count(path: &Path) -> usize {
    std::fs::read_to_string(path).map(|s| s.lines().count()).unwrap_or(0)
}

#[test]
fn resume_by_run_id_and_latest_replays_completed_nodes_across_multi_hop_failures() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let n0_log = temp_dir.path().join("n0.log");
    let n1_log = temp_dir.path().join("n1.log");
    let n1_gate = temp_dir.path().join("n1.ok");
    let n2_gate = temp_dir.path().join("n2.ok");
    let n2_out = temp_dir.path().join("n2.out");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let workflow = build_three_stage_workflow("resume-demo", &n0_log, &n1_log, &n1_gate, &n2_gate, &n2_out);
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run 1: stage0 succeeds, stage1 fails (missing n1.ok), stage2 skipped.
    let run1 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("resume-demo")
        .arg("--allow-local-effects")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run 1");
    assert!(!run1.status.success(), "run 1 must fail at stage1");
    let summary1: HeadlessRunSummary = serde_json::from_slice(&run1.stdout).expect("parse run1 summary");
    assert_eq!(summary1.status, HeadlessRunStatus::Failed);
    assert_eq!(summary1.completed, 1);
    assert_eq!(summary1.failures, 1);
    assert_eq!(line_count(&n0_log), 1);
    assert_eq!(line_count(&n1_log), 1);

    // Unblock stage1, leave stage2 blocked -> Run 2 with explicit --resume <run1.run_id>.
    std::fs::write(&n1_gate, "ok").expect("write n1 gate");
    let run2 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("resume-demo")
        .arg("--allow-local-effects")
        .arg("--resume")
        .arg(summary1.run_id.0.to_string())
        .arg("--output")
        .arg("json")
        .output()
        .expect("run 2");
    assert!(!run2.status.success(), "run 2 must fail at stage2");
    let summary2: HeadlessRunSummary = serde_json::from_slice(&run2.stdout).expect("parse run2 summary");
    assert_eq!(summary2.status, HeadlessRunStatus::Failed);
    assert_eq!(summary2.completed, 2);
    assert_eq!(summary2.cache_hits, 1);
    assert_eq!(summary2.failures, 1);
    // stage0 MUST NOT have re-run; stage1 ran a 2nd time and succeeded.
    assert_eq!(line_count(&n0_log), 1, "stage0 must be replayed from checkpoint without re-running");
    assert_eq!(line_count(&n1_log), 2);

    // Unblock stage2 -> Run 3 with --resume latest skips BOTH stage0 and stage1!
    std::fs::write(&n2_gate, "ok").expect("write n2 gate");
    let run3 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("resume-demo")
        .arg("--allow-local-effects")
        .arg("--resume")
        .arg("latest")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run 3");
    assert!(
        run3.status.success(),
        "run 3 failed; stdout={} stderr={}",
        String::from_utf8_lossy(&run3.stdout),
        String::from_utf8_lossy(&run3.stderr),
    );
    let summary3: HeadlessRunSummary = serde_json::from_slice(&run3.stdout).expect("parse run3 summary");
    assert_eq!(summary3.status, HeadlessRunStatus::Succeeded);
    assert_eq!(summary3.completed, 3);
    assert_eq!(summary3.cache_hits, 2);
    assert_eq!(summary3.failures, 0);
    assert_eq!(line_count(&n0_log), 1, "stage0 still executed only once");
    assert_eq!(line_count(&n1_log), 2, "stage1 replayed from run2 checkpoint");
    assert_eq!(std::fs::read_to_string(&n2_out).expect("n2 output"), "payload-from-stage0:stage1:stage2");
}

#[test]
fn resume_fails_closed_on_missing_run_invalid_target_or_workflow_mismatch() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut wf_a = Workflow::new("wf-a", WorkflowTimestamp::epoch());
    wf_a.add_shell_node("ok", "printf 'a'");
    let mut wf_b = Workflow::new("wf-b", WorkflowTimestamp::epoch());
    wf_b.add_shell_node("ok", "printf 'b'");
    store.save_workflow(&wf_a).expect("save wf-a");
    store.save_workflow(&wf_b).expect("save wf-b");
    drop(store);

    // 1. Invalid target syntax
    let bad_target = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("wf-a")
        .arg("--allow-local-effects")
        .arg("--resume")
        .arg("not-a-run-id")
        .output()
        .expect("bad target");
    assert!(!bad_target.status.success());
    assert!(String::from_utf8_lossy(&bad_target.stderr).contains("invalid --resume target"));

    // 2. --resume latest with no prior runs
    let no_prior = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("wf-a")
        .arg("--allow-local-effects")
        .arg("--resume")
        .arg("latest")
        .output()
        .expect("no prior");
    assert!(!no_prior.status.success());
    assert!(String::from_utf8_lossy(&no_prior.stderr).contains("no prior run found"));

    // 3. Run wf-a once, then try to resume wf-b from wf-a's run id -> workflow mismatch
    let run_a = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("wf-a")
        .arg("--allow-local-effects")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run wf-a");
    assert!(run_a.status.success());
    let summary_a: HeadlessRunSummary = serde_json::from_slice(&run_a.stdout).expect("parse wf-a summary");

    let mismatch = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("wf-b")
        .arg("--allow-local-effects")
        .arg("--resume")
        .arg(summary_a.run_id.0.to_string())
        .output()
        .expect("mismatch");
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("belongs to workflow 'wf-a'"));

    // 4. Nonexistent run id
    let missing = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("wf-a")
        .arg("--allow-local-effects")
        .arg("--resume")
        .arg("99999")
        .output()
        .expect("missing");
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("not found in store"));
}

#[test]
fn resume_fails_closed_when_env_override_changes_between_runs_preventing_stale_cache_replay() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let gate_file = temp_dir.path().join("stage1.gate");
    let out_file = temp_dir.path().join("stage1.out");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("resume-env-drift-demo", WorkflowTimestamp::epoch());
    let n0 = workflow.add_shell_node("emit-mode", "printf '%s' \"$MODE\"");
    let n1 = workflow.add_shell_node(
        "consume-mode",
        format!(
            "val=$(cat); test -f {:?} || exit 7; printf '%s:%s' \"$val\" \"$MODE\" > {:?}; printf 'ok'",
            gate_file.display().to_string(),
            out_file.display().to_string(),
        ),
    );
    let n0_out = workflow.graph.node(n0).expect("n0").output_ports[0].id;
    let n1_in = workflow.graph.node(n1).expect("n1").input_ports[0].id;
    workflow.graph.add_edge(n0_out, n1_in).expect("edge n0->n1");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run 1: --env MODE=dry_run -> stage0 completes ("dry_run"), stage1 fails on missing gate.
    let run1 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-env-drift-demo",
            "--allow-local-effects",
            "--env",
            "MODE=dry_run",
            "--output",
            "json",
        ])
        .output()
        .expect("run 1");
    assert!(!run1.status.success(), "run 1 must fail at stage1");
    let summary1: HeadlessRunSummary = serde_json::from_slice(&run1.stdout).expect("parse run1 summary");
    assert_eq!(summary1.completed, 1);
    assert_eq!(summary1.failures, 1);

    // Unblock stage1, then attempt to resume with DIFFERENT --env MODE=prod -> MUST FAIL CLOSED!
    std::fs::write(&gate_file, "ok").expect("write gate");
    let run2_drift = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-env-drift-demo",
            "--allow-local-effects",
            "--env",
            "MODE=prod",
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 2 with env drift");
    assert!(
        !run2_drift.status.success(),
        "resume with changed --env MUST fail closed; stdout={} stderr={}",
        String::from_utf8_lossy(&run2_drift.stdout),
        String::from_utf8_lossy(&run2_drift.stderr),
    );
    assert!(
        String::from_utf8_lossy(&run2_drift.stderr).contains("stale resume checkpoint"),
        "expected stale checkpoint diagnostic, got stderr={}",
        String::from_utf8_lossy(&run2_drift.stderr)
    );
    assert!(
        !out_file.exists(),
        "stale cached output from MODE=dry_run MUST NOT be replayed into stage1 under MODE=prod"
    );

    // Resume with MATCHING --env MODE=dry_run -> succeeds cleanly and restores stage0 from checkpoint.
    let run3_matching = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-env-drift-demo",
            "--allow-local-effects",
            "--env",
            "MODE=dry_run",
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 3 with matching env");
    assert!(
        run3_matching.status.success(),
        "resume with matching --env failed; stdout={} stderr={}",
        String::from_utf8_lossy(&run3_matching.stdout),
        String::from_utf8_lossy(&run3_matching.stderr),
    );
    let summary3: HeadlessRunSummary = serde_json::from_slice(&run3_matching.stdout).expect("parse run3 summary");
    assert_eq!(summary3.status, HeadlessRunStatus::Succeeded);
    assert_eq!(summary3.cache_hits, 1);
    assert_eq!(std::fs::read_to_string(&out_file).expect("read out_file"), "dry_run:dry_run");
}

#[test]
fn replay_cassette_and_resume_are_rejected_together() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let cassette_dir = temp_dir.path().join("cassette");
    std::fs::create_dir_all(&cassette_dir).expect("create cassette dir");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut wf = Workflow::new("replay-resume-conflict", WorkflowTimestamp::epoch());
    wf.add_shell_node("ok", "printf 'ok'");
    store.save_workflow(&wf).expect("save workflow");
    drop(store);

    for resume_target in ["latest", "0"] {
        let output = Command::new(env!("CARGO_BIN_EXE_lattice"))
            .args([
                "--config",
                config_path.to_str().unwrap(),
                "run",
                "replay-resume-conflict",
                "--replay-cassette",
                cassette_dir.to_str().unwrap(),
                "--resume",
                resume_target,
            ])
            .output()
            .expect("run --replay-cassette --resume");
        assert!(
            !output.status.success(),
            "--replay-cassette with --resume {resume_target} must fail closed"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("--resume and --replay-cassette cannot be used together"),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
