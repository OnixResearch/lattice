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

#[test]
fn resume_subworkflow_fails_closed_on_env_or_child_edit_and_replays_when_matching() {
    use lattice::control_flow::SubworkflowNodeConfig;
    use lattice::control_flow::SubworkflowOutputMapping;

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let child_log = temp_dir.path().join("child.log");
    let gate_file = temp_dir.path().join("stage1.gate");
    let out_file = temp_dir.path().join("stage1.out");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut child = Workflow::new("resume-subwf-child", WorkflowTimestamp::epoch());
    child.add_shell_node(
        "emit",
        format!("printf 'x\\n' >> {:?}; printf '%s' \"$MODE\"", child_log.display().to_string()),
    );
    store.save_workflow(&child).expect("save child");

    let mut parent = Workflow::new("resume-subwf-parent", WorkflowTimestamp::epoch());
    let sub_id = parent.add_subworkflow_node("call-child", SubworkflowNodeConfig {
        workflow_name: "resume-subwf-child".to_string(),
        input_mappings: Vec::new(),
        output_mappings: vec![SubworkflowOutputMapping {
            child_output: "stdout".to_string(),
            parent_output: "result".to_string(),
        }],
    });
    let consumer_id = parent.add_shell_node(
        "consume",
        format!(
            "val=$(cat); test -f {:?} || exit 7; printf '%s:%s' \"$val\" \"$MODE\" > {:?}; printf 'ok'",
            gate_file.display().to_string(),
            out_file.display().to_string(),
        ),
    );
    let sub_out = parent.graph.node(sub_id).expect("sub").output_ports[0].id;
    let consumer_in = parent.graph.node(consumer_id).expect("consumer").input_ports[0].id;
    parent.graph.add_edge(sub_out, consumer_in).expect("edge sub->consumer");
    store.save_workflow(&parent).expect("save parent");
    drop(store);

    // Run 1: --env MODE=dry_run -> Subworkflow completes ("dry_run"), consumer fails on missing gate.
    let run1 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-subwf-parent",
            "--allow-local-effects",
            "--env",
            "MODE=dry_run",
            "--output",
            "json",
        ])
        .output()
        .expect("run 1");
    assert!(!run1.status.success(), "run 1 must fail at consumer");
    let summary1: HeadlessRunSummary = serde_json::from_slice(&run1.stdout).expect("parse run1 summary");
    assert_eq!(summary1.completed, 1);
    assert_eq!(summary1.failures, 1);
    assert_eq!(line_count(&child_log), 1);

    // Unblock consumer, then attempt to resume with DIFFERENT --env MODE=prod -> MUST FAIL CLOSED!
    std::fs::write(&gate_file, "ok").expect("write gate");
    let run2_env_drift = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-subwf-parent",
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
        !run2_env_drift.status.success(),
        "resuming parent with changed --env on child subworkflow MUST fail closed; stdout={} stderr={}",
        String::from_utf8_lossy(&run2_env_drift.stdout),
        String::from_utf8_lossy(&run2_env_drift.stderr),
    );
    assert!(
        String::from_utf8_lossy(&run2_env_drift.stderr).contains("stale resume checkpoint"),
        "expected stale checkpoint diagnostic, got stderr={}",
        String::from_utf8_lossy(&run2_env_drift.stderr)
    );
    assert!(!out_file.exists(), "stale child output must not be replayed under changed --env");

    // Resume with MATCHING --env MODE=dry_run -> succeeds cleanly from checkpoint without re-running child!
    let run3_matching = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-subwf-parent",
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
    assert_eq!(line_count(&child_log), 1, "child subworkflow must be replayed from cache, not re-executed");
    assert_eq!(std::fs::read_to_string(&out_file).expect("read out_file"), "dry_run:dry_run");

    // Edit the child workflow in the store, then attempt to resume Run 1 with matching --env -> MUST FAIL CLOSED!
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("reopen store");
    let mut edited_child = Workflow::new("resume-subwf-child", WorkflowTimestamp::epoch());
    edited_child.add_shell_node("emit", "printf 'edited:%s' \"$MODE\"");
    store.save_workflow(&edited_child).expect("save edited child");
    drop(store);

    let run4_child_edited = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-subwf-parent",
            "--allow-local-effects",
            "--env",
            "MODE=dry_run",
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 4 with edited child");
    assert!(
        !run4_child_edited.status.success(),
        "resuming parent after editing child workflow MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&run4_child_edited.stderr).contains("stale resume checkpoint"),
        "stderr={}",
        String::from_utf8_lossy(&run4_child_edited.stderr)
    );
}

#[test]
fn resume_condition_and_merge_first_with_skipped_branch_succeeds_cleanly() {
    use lattice::control_flow::ConditionBranch;
    use lattice::control_flow::ConditionNodeConfig;
    use lattice::control_flow::ConditionPredicate;
    use lattice::control_flow::MergeNodeConfig;
    use lattice::control_flow::MergePolicy;

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let branch_a_log = temp_dir.path().join("branch_a.log");
    let branch_b_log = temp_dir.path().join("branch_b.log");
    let gate_file = temp_dir.path().join("fail_node.gate");
    let out_file = temp_dir.path().join("after_fail.out");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("resume-cond-merge", WorkflowTimestamp::epoch());
    let source_id = workflow.add_shell_node("seed", "printf 'go-a'");
    let cond_id = workflow.add_condition_node("route", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "branch_a".to_string(),
                predicate: ConditionPredicate::StringEquals("go-a".to_string()),
            },
            ConditionBranch {
                label: "branch_b".to_string(),
                predicate: ConditionPredicate::StringEquals("go-b".to_string()),
            },
        ],
    });
    let branch_a_id = workflow.add_shell_node(
        "branch-a",
        format!("val=$(cat); printf 'x\\n' >> {:?}; printf 'A:%s' \"$val\"", branch_a_log.display().to_string()),
    );
    let branch_b_id = workflow.add_shell_node(
        "branch-b",
        format!("val=$(cat); printf 'x\\n' >> {:?}; printf 'B:%s' \"$val\"", branch_b_log.display().to_string()),
    );
    let merge_id = workflow.add_merge_node("join", MergeNodeConfig {
        policy: MergePolicy::First,
        required_inputs: vec!["in_a".to_string(), "in_b".to_string()],
    });
    let fail_id = workflow.add_shell_node(
        "fail-node",
        format!("val=$(cat); test -f {:?} || exit 7; printf '%s:checked' \"$val\"", gate_file.display().to_string()),
    );
    let after_fail_id = workflow.add_shell_node(
        "after-fail",
        format!("val=$(cat); printf '%s:done' \"$val\" > {:?}; printf 'ok'", out_file.display().to_string()),
    );

    let source_out = workflow.graph.node(source_id).expect("seed").output_ports[0].id;
    let cond_in = workflow.graph.node(cond_id).expect("cond").input_ports[0].id;
    let cond_a_out = workflow.graph.node(cond_id).expect("cond").output_ports[0].id;
    let cond_b_out = workflow.graph.node(cond_id).expect("cond").output_ports[1].id;
    let branch_a_in = workflow.graph.node(branch_a_id).expect("branch_a").input_ports[0].id;
    let branch_a_out = workflow.graph.node(branch_a_id).expect("branch_a").output_ports[0].id;
    let branch_b_in = workflow.graph.node(branch_b_id).expect("branch_b").input_ports[0].id;
    let branch_b_out = workflow.graph.node(branch_b_id).expect("branch_b").output_ports[0].id;
    let merge_in_a = workflow.graph.node(merge_id).expect("merge").input_ports[0].id;
    let merge_in_b = workflow.graph.node(merge_id).expect("merge").input_ports[1].id;
    let merge_out = workflow.graph.node(merge_id).expect("merge").output_ports[0].id;
    let fail_in = workflow.graph.node(fail_id).expect("fail").input_ports[0].id;
    let fail_out = workflow.graph.node(fail_id).expect("fail").output_ports[0].id;
    let after_fail_in = workflow.graph.node(after_fail_id).expect("after_fail").input_ports[0].id;

    workflow.graph.add_edge(source_out, cond_in).expect("seed->cond");
    workflow.graph.add_edge(cond_a_out, branch_a_in).expect("cond->branch_a");
    workflow.graph.add_edge(cond_b_out, branch_b_in).expect("cond->branch_b");
    workflow.graph.add_edge(branch_a_out, merge_in_a).expect("branch_a->merge");
    workflow.graph.add_edge(branch_b_out, merge_in_b).expect("branch_b->merge");
    workflow.graph.add_edge(merge_out, fail_in).expect("merge->fail");
    workflow.graph.add_edge(fail_out, after_fail_in).expect("fail->after_fail");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run 1: seed, route, branch-a, join complete; branch-b is branch-deactivated skipped;
    // fail-node fails; after-fail is failure-blocked skipped.
    let run1 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-cond-merge",
            "--allow-local-effects",
            "--output",
            "json",
        ])
        .output()
        .expect("run 1");
    assert!(!run1.status.success(), "run 1 must fail at fail-node");
    let summary1: HeadlessRunSummary = serde_json::from_slice(&run1.stdout).expect("parse run1 summary");
    assert_eq!(summary1.status, HeadlessRunStatus::Failed);
    assert_eq!(summary1.completed, 4);
    assert_eq!(summary1.failures, 1);
    assert_eq!(line_count(&branch_a_log), 1);
    assert_eq!(line_count(&branch_b_log), 0);

    // Unblock fail-node and resume -> MUST succeed cleanly without InvalidCheckpoint,
    // keeping branch-b skipped, replaying completed upstream nodes from cache, and running
    // both fail-node and after-fail fresh!
    std::fs::write(&gate_file, "ok").expect("write gate");
    let run2 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-cond-merge",
            "--allow-local-effects",
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 2");
    assert!(
        run2.status.success(),
        "resume of Condition + Merge(First) with skipped branch failed; stdout={} stderr={}",
        String::from_utf8_lossy(&run2.stdout),
        String::from_utf8_lossy(&run2.stderr),
    );
    let summary2: HeadlessRunSummary = serde_json::from_slice(&run2.stdout).expect("parse run2 summary");
    assert_eq!(summary2.status, HeadlessRunStatus::Succeeded);
    assert_eq!(summary2.completed, 6);
    assert_eq!(summary2.cache_hits, 4);
    assert_eq!(summary2.failures, 0);
    assert_eq!(line_count(&branch_a_log), 1, "branch-a must be replayed from cache");
    assert_eq!(line_count(&branch_b_log), 0, "branch-b must remain skipped");
    assert_eq!(std::fs::read_to_string(&out_file).expect("read out_file"), "A:go-a:checked:done");
}

#[test]
fn resume_fails_closed_when_new_upstream_node_is_prepended_before_checkpointed_root() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let gate_file = temp_dir.path().join("n1.gate");
    let out_file = temp_dir.path().join("n1.out");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("resume-topology-drift", WorkflowTimestamp::epoch());
    let n0 = workflow.add_shell_node("root-n0", "printf 'from-n0'");
    let n1 = workflow.add_shell_node(
        "sink-n1",
        format!(
            "val=$(cat); test -f {:?} || exit 7; printf '%s:done' \"$val\" > {:?}; printf 'ok'",
            gate_file.display().to_string(),
            out_file.display().to_string(),
        ),
    );
    let n0_out = workflow.graph.node(n0).expect("n0").output_ports[0].id;
    let n1_in = workflow.graph.node(n1).expect("n1").input_ports[0].id;
    workflow.graph.add_edge(n0_out, n1_in).expect("edge n0->n1");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run 1: n0 completes, n1 fails.
    let run1 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-topology-drift",
            "--allow-local-effects",
            "--output",
            "json",
        ])
        .output()
        .expect("run 1");
    assert!(!run1.status.success(), "run 1 must fail at n1");
    let summary1: HeadlessRunSummary = serde_json::from_slice(&run1.stdout).expect("parse run1 summary");
    assert_eq!(summary1.completed, 1);

    // Prepend a new upstream node N2 -> N0 before already-checkpointed root node N0!
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("reopen store");
    let mut drifted = store.load_workflow("resume-topology-drift").expect("load").expect("exists");
    let n2 = drifted.add_shell_node("new-upstream-n2", "printf 'from-n2'");
    let n2_out = drifted.graph.node(n2).expect("n2").output_ports[0].id;
    let n0_in = drifted.graph.node(n0).expect("n0").input_ports[0].id;
    drifted.graph.add_edge(n2_out, n0_in).expect("edge n2->n0");
    store.save_workflow(&drifted).expect("save drifted workflow");
    drop(store);

    std::fs::write(&gate_file, "ok").expect("write gate");
    let run2 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-topology-drift",
            "--allow-local-effects",
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 2 with topology drift");
    assert!(
        !run2.status.success(),
        "resume MUST fail closed when a new upstream node N2 -> N0 is added; stdout={} stderr={}",
        String::from_utf8_lossy(&run2.stdout),
        String::from_utf8_lossy(&run2.stderr),
    );
    let stderr = String::from_utf8_lossy(&run2.stderr);
    assert!(
        stderr.contains("stale resume checkpoint") && stderr.contains("predecessor closure"),
        "expected predecessor closure failure diagnostic, got stderr={stderr}"
    );
    assert!(!out_file.exists(), "stale cached N0 output must not be replayed across topology drift");
}

#[test]
fn resume_fails_closed_when_root_binding_changes_for_checkpointed_file_node() {
    use lattice::engine::workflow::NodeConfig;
    use lattice::file_node::FileOperationKind;

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = init_store(temp_dir.path());
    let dir_a = temp_dir.path().join("dir_a");
    let dir_b = temp_dir.path().join("dir_b");
    std::fs::create_dir_all(&dir_a).expect("create dir_a");
    std::fs::create_dir_all(&dir_b).expect("create dir_b");
    std::fs::write(dir_a.join("payload.txt"), "from-dir-a").expect("write dir_a payload");
    std::fs::write(dir_b.join("payload.txt"), "from-dir-b").expect("write dir_b payload");
    let gate_file = temp_dir.path().join("stage1.gate");
    let out_file = temp_dir.path().join("stage1.out");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("resume-root-drift", WorkflowTimestamp::epoch());
    let file_id = workflow.add_file_node("read-payload", FileOperationKind::Read, "payload.txt");
    workflow.set_node_config(file_id, NodeConfig::File {
        operation: FileOperationKind::Read,
        path: "payload.txt".to_string(),
        content: None,
        overwrite: false,
        allowed_roots: vec!["workspace".to_string()],
    });
    let consumer_id = workflow.add_shell_node(
        "consume-payload",
        format!(
            "val=$(cat); test -f {:?} || exit 7; printf '%s' \"$val\" > {:?}; printf 'ok'",
            gate_file.display().to_string(),
            out_file.display().to_string(),
        ),
    );
    let file_out = workflow.graph.node(file_id).expect("file").output_ports[0].id;
    let consumer_in = workflow.graph.node(consumer_id).expect("consumer").input_ports[0].id;
    workflow.graph.add_edge(file_out, consumer_in).expect("edge file->consumer");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run 1: --root workspace=<dir_a> -> file node completes ("from-dir-a"), consumer fails on gate.
    let root_a = format!("workspace={}", dir_a.display());
    let root_b = format!("workspace={}", dir_b.display());
    let run1 = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-root-drift",
            "--allow-local-effects",
            "--root",
            &root_a,
            "--output",
            "json",
        ])
        .output()
        .expect("run 1");
    assert!(!run1.status.success(), "run 1 must fail at consumer");
    let summary1: HeadlessRunSummary = serde_json::from_slice(&run1.stdout).expect("parse run1 summary");
    assert_eq!(summary1.completed, 1);
    assert_eq!(summary1.failures, 1);

    // Unblock consumer, attempt resume with DIFFERENT --root workspace=<dir_b> -> MUST FAIL CLOSED!
    std::fs::write(&gate_file, "ok").expect("write gate");
    let run2_drift = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-root-drift",
            "--allow-local-effects",
            "--root",
            &root_b,
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 2 with root drift");
    assert!(
        !run2_drift.status.success(),
        "resume with changed --root binding MUST fail closed; stdout={} stderr={}",
        String::from_utf8_lossy(&run2_drift.stdout),
        String::from_utf8_lossy(&run2_drift.stderr),
    );
    assert!(
        String::from_utf8_lossy(&run2_drift.stderr).contains("stale resume checkpoint"),
        "expected stale checkpoint diagnostic, got stderr={}",
        String::from_utf8_lossy(&run2_drift.stderr)
    );
    assert!(!out_file.exists(), "stale file output from dir_a must not be replayed under dir_b");

    // Resume with MATCHING --root workspace=<dir_a> -> succeeds cleanly from cache!
    let run3_matching = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "resume-root-drift",
            "--allow-local-effects",
            "--root",
            &root_a,
            "--resume",
            &summary1.run_id.0.to_string(),
            "--output",
            "json",
        ])
        .output()
        .expect("run 3 with matching root");
    assert!(
        run3_matching.status.success(),
        "resume with matching --root failed; stdout={} stderr={}",
        String::from_utf8_lossy(&run3_matching.stdout),
        String::from_utf8_lossy(&run3_matching.stderr),
    );
    let summary3: HeadlessRunSummary = serde_json::from_slice(&run3_matching.stdout).expect("parse run3 summary");
    assert_eq!(summary3.status, HeadlessRunStatus::Succeeded);
    assert_eq!(summary3.cache_hits, 1);
    assert_eq!(std::fs::read_to_string(&out_file).expect("read out_file"), "from-dir-a");
}

#[test]
fn subworkflow_hash_covers_mappings_and_terminates_on_cycles() {
    use std::collections::BTreeMap;
    use std::collections::HashMap;

    use lattice::control_flow::SubworkflowInputMapping;
    use lattice::control_flow::SubworkflowNodeConfig;
    use lattice::control_flow::SubworkflowOutputMapping;
    use lattice::engine::executor::node_execution_cache_key;
    use lattice::engine::workflow::NodeConfig;
    use lattice::engine::workflow::NodeId;

    let base_cfg = NodeConfig::Subworkflow(SubworkflowNodeConfig {
        workflow_name: "child".to_string(),
        input_mappings: vec![SubworkflowInputMapping {
            parent_input: "in_a".to_string(),
            child_input: "x".to_string(),
        }],
        output_mappings: vec![SubworkflowOutputMapping {
            child_output: "stdout".to_string(),
            parent_output: "out_a".to_string(),
        }],
    });
    let changed_in_cfg = NodeConfig::Subworkflow(SubworkflowNodeConfig {
        workflow_name: "child".to_string(),
        input_mappings: vec![SubworkflowInputMapping {
            parent_input: "in_a".to_string(),
            child_input: "y".to_string(),
        }],
        output_mappings: vec![SubworkflowOutputMapping {
            child_output: "stdout".to_string(),
            parent_output: "out_a".to_string(),
        }],
    });
    let changed_out_cfg = NodeConfig::Subworkflow(SubworkflowNodeConfig {
        workflow_name: "child".to_string(),
        input_mappings: vec![SubworkflowInputMapping {
            parent_input: "in_a".to_string(),
            child_input: "x".to_string(),
        }],
        output_mappings: vec![SubworkflowOutputMapping {
            child_output: "stderr".to_string(),
            parent_output: "out_a".to_string(),
        }],
    });
    let empty_inputs = HashMap::new();
    let h_base = node_execution_cache_key(NodeId(0), &base_cfg, &empty_inputs);
    let h_in = node_execution_cache_key(NodeId(0), &changed_in_cfg, &empty_inputs);
    let h_out = node_execution_cache_key(NodeId(0), &changed_out_cfg, &empty_inputs);
    assert_ne!(h_base, h_in, "input_mappings change must change Subworkflow input_hash");
    assert_ne!(h_base, h_out, "output_mappings change must change Subworkflow input_hash");

    // Cyclic subworkflow definitions (cycle-a -> cycle-b -> cycle-a) must terminate cleanly.
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let store = Store::new(temp_dir.path().join(STORE_FILE_NAME)).expect("open store");
    let mut cycle_a = Workflow::new("cycle-a", WorkflowTimestamp::epoch());
    cycle_a.add_subworkflow_node("call-b", SubworkflowNodeConfig {
        workflow_name: "cycle-b".to_string(),
        input_mappings: Vec::new(),
        output_mappings: Vec::new(),
    });
    let mut cycle_b = Workflow::new("cycle-b", WorkflowTimestamp::epoch());
    cycle_b.add_subworkflow_node("call-a", SubworkflowNodeConfig {
        workflow_name: "cycle-a".to_string(),
        input_mappings: Vec::new(),
        output_mappings: Vec::new(),
    });
    store.save_workflow(&cycle_a).expect("save cycle-a");
    store.save_workflow(&cycle_b).expect("save cycle-b");
    let hash = lattice::engine::child::effective_subworkflow_hash(&store, "cycle-a", &[], &BTreeMap::new());
    assert!(hash.is_some(), "cycle guard must terminate cleanly and produce a deterministic hash");
}
