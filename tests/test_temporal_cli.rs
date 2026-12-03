//! End-to-end CLI integration tests for Temporal-parity features (#52–#62).

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::store::Store;

const STORE_FILE_NAME: &str = "lattice.redb";

fn write_isolated_config(dir: &Path) -> (PathBuf, PathBuf) {
    let config_path = dir.join("config.ncl");
    let data_dir = dir.join("data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    std::fs::write(
        &config_path,
        format!(
            "{{\n  data_dir = {:?},\n  default_timeout_secs = 30,\n  shell = \"sh\",\n  max_parallelism = 4,\n}}\n",
            data_dir.display().to_string(),
        ),
    )
    .expect("write test config");
    (config_path, data_dir)
}

fn lattice_cmd(config_path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lattice"));
    cmd.arg("--config").arg(config_path);
    cmd
}

#[test]
fn cli_record_and_replay_cassette_zero_side_effects_and_tamper_detection() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());
    let marker_file = temp_dir.path().join("side_effect.txt");
    let cassette_dir = temp_dir.path().join("cassette");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("cassette-demo", WorkflowTimestamp::epoch());
    workflow.add_shell_node(
        "emit",
        format!("printf 'ran\\n' >> {:?} && printf 'hello-cassette'", marker_file.display().to_string()),
    );
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // 1. Live run with --record-cassette and --env FOO=bar
    let record_out = lattice_cmd(&config_path)
        .args([
            "run",
            "cassette-demo",
            "--allow-local-effects",
            "--env",
            "FOO=bar",
            "--record-cassette",
        ])
        .arg(&cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("run record cassette");
    assert!(
        record_out.status.success(),
        "record run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&record_out.stdout),
        String::from_utf8_lossy(&record_out.stderr),
    );
    assert!(cassette_dir.join("cassette.json").exists(), "cassette.json must be written");
    assert_eq!(std::fs::read_to_string(&marker_file).expect("read marker"), "ran\n");

    // Default digest-only cassette MUST NOT persist plaintext output text on disk.
    let recorded_raw = std::fs::read_to_string(cassette_dir.join("cassette.json")).expect("read cassette");
    assert!(
        !recorded_raw.contains("hello-cassette"),
        "default digest-only cassette must not store plaintext output text: {recorded_raw}"
    );

    // Remove the marker file and snapshot BOTH store and control DB bytes BEFORE replay to prove
    // replay executes ZERO live side effects AND mutates ZERO durable state.
    std::fs::remove_file(&marker_file).expect("remove marker");
    let store_bytes_before = std::fs::read(data_dir.join(STORE_FILE_NAME)).expect("read store bytes");
    let control_db_path = data_dir.join(lattice::temporal_control::TEMPORAL_CONTROL_DB_FILE);
    let control_bytes_before = std::fs::read(&control_db_path).expect("read control db bytes");

    // 2. Replay run with matching --env FOO=bar succeeds and does not touch store or control DB
    let replay_out = lattice_cmd(&config_path)
        .args([
            "run",
            "cassette-demo",
            "--env",
            "FOO=bar",
            "--replay-cassette",
        ])
        .arg(&cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("run replay cassette");
    assert!(
        replay_out.status.success(),
        "replay run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&replay_out.stdout),
        String::from_utf8_lossy(&replay_out.stderr),
    );
    assert!(
        !marker_file.exists(),
        "replay MUST NOT execute live shell side effects"
    );
    let store_bytes_after = std::fs::read(data_dir.join(STORE_FILE_NAME)).expect("read store bytes after");
    assert_eq!(
        store_bytes_before, store_bytes_after,
        "strictly read-only replay MUST NOT mutate lattice.redb or fence pending work"
    );
    let control_bytes_after = std::fs::read(&control_db_path).expect("read control db bytes after");
    assert_eq!(
        control_bytes_before, control_bytes_after,
        "strictly read-only replay MUST NOT mutate temporal_control.redb"
    );
    let replay_json: serde_json::Value = serde_json::from_slice(&replay_out.stdout).expect("parse replay json");
    assert_eq!(replay_json["replay"], serde_json::json!(true));
    assert_eq!(replay_json["status"], serde_json::json!("succeeded"));
    assert_eq!(replay_json["nodes_replayed"], serde_json::json!(1));

    // 3. Regression: replay with changed effective inputs (--env FOO=baz) MUST fail closed!
    let changed_env_out = lattice_cmd(&config_path)
        .args([
            "run",
            "cassette-demo",
            "--env",
            "FOO=baz",
            "--replay-cassette",
        ])
        .arg(&cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("run changed-env replay");
    assert!(
        !changed_env_out.status.success(),
        "replay with changed effective inputs (--env) MUST fail closed"
    );
    let changed_env_err = String::from_utf8_lossy(&changed_env_out.stderr);
    assert!(
        changed_env_err.contains("inputs mismatch"),
        "stderr should report effective workflow inputs mismatch: {changed_env_err}"
    );
    assert_eq!(
        store_bytes_before,
        std::fs::read(data_dir.join(STORE_FILE_NAME)).expect("read store bytes after failed replay"),
        "failed replay MUST still leave lattice.redb untouched"
    );

    // 4. Forged cassette with recomputed self-signed manifest_blake3 MUST fail closed against trusted receipt!
    let cassette_file = cassette_dir.join("cassette.json");
    let raw = std::fs::read_to_string(&cassette_file).expect("read cassette");
    let mut forged: lattice::temporal_runtime::CassetteManifest =
        serde_json::from_str(&raw).expect("parse cassette");
    forged.entries[0].node_label = "forged-label".to_string();
    forged.manifest_blake3 = forged.compute_blake3();
    std::fs::write(&cassette_file, serde_json::to_vec_pretty(&forged).expect("encode forged"))
        .expect("write forged cassette");

    let forged_out = lattice_cmd(&config_path)
        .args([
            "run",
            "cassette-demo",
            "--env",
            "FOO=bar",
            "--replay-cassette",
        ])
        .arg(&cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("run forged replay");
    assert!(
        !forged_out.status.success(),
        "recomputed self-signed forged cassette MUST fail closed against pinned trusted receipt"
    );
    let forged_err = String::from_utf8_lossy(&forged_out.stderr);
    assert!(
        forged_err.contains("pinned digest mismatch"),
        "stderr should report pinned digest mismatch: {forged_err}"
    );

    // 5. Tamper with raw bytes -> must fail closed on BLAKE3 integrity mismatch.
    let tampered = raw.replace("cassette-demo", "tampered-demo");
    assert_ne!(raw, tampered, "tamper edit must change cassette");
    std::fs::write(&cassette_file, tampered).expect("write tampered cassette");

    let tampered_out = lattice_cmd(&config_path)
        .args([
            "run",
            "cassette-demo",
            "--env",
            "FOO=bar",
            "--replay-cassette",
        ])
        .arg(&cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("run tampered replay");
    assert!(!tampered_out.status.success(), "tampered cassette must fail closed");
    assert!(!marker_file.exists(), "tampered replay must not execute side effects");
    let stderr = String::from_utf8_lossy(&tampered_out.stderr);
    assert!(
        stderr.contains("integrity mismatch") || stderr.contains("BLAKE3"),
        "stderr should report integrity mismatch: {stderr}"
    );

    // 6. Recorded failed run MUST replay as ExitCode::FAILURE (never turning failure into success).
    let fail_cassette_dir = temp_dir.path().join("fail_cassette");
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("reopen store");
    let mut failing_wf = Workflow::new("failing-cassette-demo", WorkflowTimestamp::epoch());
    failing_wf.add_shell_node("boom", "exit 7");
    store.save_workflow(&failing_wf).expect("save failing wf");
    drop(store);

    let fail_rec = lattice_cmd(&config_path)
        .args([
            "run",
            "failing-cassette-demo",
            "--allow-local-effects",
            "--record-cassette",
        ])
        .arg(&fail_cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("record failing run");
    assert!(!fail_rec.status.success(), "live failing run should exit non-zero");
    assert!(fail_cassette_dir.join("cassette.json").exists());

    let fail_replay = lattice_cmd(&config_path)
        .args(["run", "failing-cassette-demo", "--replay-cassette"])
        .arg(&fail_cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("replay failing run");
    assert!(
        !fail_replay.status.success(),
        "replaying a recorded failed run MUST preserve non-zero failure status"
    );

    // 7. Missing trusted receipt MUST fail closed (unauthenticated cassette cannot pass replay).
    let no_receipt_dir = tempfile::tempdir().expect("no receipt dir");
    let (no_receipt_cfg, no_receipt_data) = write_isolated_config(no_receipt_dir.path());
    std::fs::copy(data_dir.join(STORE_FILE_NAME), no_receipt_data.join(STORE_FILE_NAME))
        .expect("copy workflow store without control receipt db");
    let unauth_out = lattice_cmd(&no_receipt_cfg)
        .args(["run", "failing-cassette-demo", "--replay-cassette"])
        .arg(&fail_cassette_dir)
        .args(["--output", "json"])
        .output()
        .expect("replay without receipt");
    assert!(
        !unauth_out.status.success(),
        "replay without trusted control receipt MUST fail closed"
    );
}

#[test]
fn cli_search_attributes_and_runs_list_where_filtering() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("attr-demo", WorkflowTimestamp::epoch());
    workflow.add_shell_node("noop", "printf 'ok'");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run 1: model=nemotron35, gen=2, promoted=true
    let run1 = lattice_cmd(&config_path)
        .args([
            "run",
            "attr-demo",
            "--allow-local-effects",
            "--attr",
            "model=nemotron35",
            "--attr",
            "gen=2",
            "--attr",
            "promoted=true",
            "--output",
            "json",
        ])
        .output()
        .expect("run 1");
    assert!(
        run1.status.success(),
        "run1 failed: stderr={}",
        String::from_utf8_lossy(&run1.stderr)
    );
    let run1_json: serde_json::Value = serde_json::from_slice(&run1.stdout).expect("parse run1");
    let run1_id = run1_json["run_id"].as_u64().expect("run1 id");

    // Run 2: model=qwen3, gen=1
    let run2 = lattice_cmd(&config_path)
        .args([
            "run",
            "attr-demo",
            "--allow-local-effects",
            "--attr",
            "model=qwen3",
            "--attr",
            "gen=1",
            "--output",
            "json",
        ])
        .output()
        .expect("run 2");
    assert!(
        run2.status.success(),
        "run2 failed: stderr={}",
        String::from_utf8_lossy(&run2.stderr)
    );

    // Forbidden secret attribute key must fail closed.
    let bad_attr = lattice_cmd(&config_path)
        .args(["run", "attr-demo", "--attr", "api_key=leak", "--output", "json"])
        .output()
        .expect("run bad attr");
    assert!(!bad_attr.status.success(), "secret-like attr key must fail closed");

    // Query with --where model=nemotron35 --where gen=2
    let list_out = lattice_cmd(&config_path)
        .args([
            "runs",
            "list",
            "--where",
            "model=nemotron35",
            "--where",
            "gen=2",
            "--output",
            "json",
        ])
        .output()
        .expect("runs list");
    assert!(
        list_out.status.success(),
        "runs list failed: stderr={}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&list_out.stdout).expect("parse runs list");
    assert_eq!(rows.len(), 1, "expected exactly 1 matching run: {rows:?}");
    assert_eq!(rows[0]["run_id"], serde_json::json!(run1_id));
    assert_eq!(rows[0]["search_attributes"]["model"], serde_json::json!("nemotron35"));
    assert_eq!(rows[0]["search_attributes"]["gen"], serde_json::json!(2));
    assert_eq!(rows[0]["search_attributes"]["promoted"], serde_json::json!(true));

    // Repeated conflicting --where keys MUST preserve conjunction (return 0 matches, not last-one-wins).
    let conflict_out = lattice_cmd(&config_path)
        .args([
            "runs",
            "list",
            "--where",
            "model=nemotron35",
            "--where",
            "model=qwen3",
            "--output",
            "json",
        ])
        .output()
        .expect("conflicting where list");
    assert!(conflict_out.status.success());
    let conflict_rows: Vec<serde_json::Value> =
        serde_json::from_slice(&conflict_out.stdout).expect("parse conflict list");
    assert!(
        conflict_rows.is_empty(),
        "conflicting repeated --where keys must intersect to empty set: {conflict_rows:?}"
    );
}

#[test]
fn cli_runs_signal_fail_closed_and_runs_query() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("signal-demo", WorkflowTimestamp::epoch());
    workflow.add_shell_node("step", "printf 'ready'");
    workflow.signals.push(lattice::temporal_control::SignalSpec {
        name: "approve".to_string(),
        required_keys: vec!["reviewer".to_string()],
        max_payload_bytes: 4096,
    });
    store.save_workflow(&workflow).expect("save workflow");

    // Seed an active (non-terminal) run in the authoritative Store and search index.
    let active_run_id = store.next_run_id().expect("alloc run_id");
    store
        .save_run(&lattice::store::RunRecord {
            run_id: active_run_id,
            owner: lattice::store::RunOwner::Unscoped,
            workflow_name: "signal-demo".to_string(),
            started_epoch_ms: 1_000,
            finished_epoch_ms: None,
            node_count: 1,
            cache_hits: 0,
            failures: 0,
        })
        .expect("save active run");
    // Also seed a terminal run to verify signals against finished runs fail closed.
    let terminal_run_id = store.next_run_id().expect("alloc terminal run_id");
    store
        .save_run(&lattice::store::RunRecord {
            run_id: terminal_run_id,
            owner: lattice::store::RunOwner::Unscoped,
            workflow_name: "signal-demo".to_string(),
            started_epoch_ms: 1_000,
            finished_epoch_ms: Some(2_000),
            node_count: 1,
            cache_hits: 0,
            failures: 0,
        })
        .expect("save terminal run");
    drop(store);

    let db = lattice::temporal_control::open_shared_database(&data_dir).expect("open control db");
    let sig_store = lattice::temporal_control::SignalQueryStore::from_database(db).expect("sig store");
    sig_store
        .upsert_run_record(lattice::temporal_control::RunSearchRecord {
            run_id: active_run_id.0,
            workflow_name: "signal-demo".to_string(),
            status: "running".to_string(),
            search_attributes: std::collections::BTreeMap::new(),
            latest_heartbeat: None,
        })
        .expect("seed active search record");
    drop(sig_store);

    let run_id = active_run_id.0;
    let run_id_str = run_id.to_string();

    // 1. Signal without --allow-local-effects MUST fail closed.
    let denied = lattice_cmd(&config_path)
        .args([
            "runs",
            "signal",
            &run_id_str,
            "approve",
            "--payload",
            r#"{"reviewer":"alice"}"#,
        ])
        .output()
        .expect("signal without authority");
    assert!(!denied.status.success(), "signal without --allow-local-effects must fail closed");
    let denied_err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_err.contains("allow-local-effects") || denied_err.contains("unauthorized"),
        "stderr should explain missing authority: {denied_err}"
    );

    // 2. Undeclared signal name MUST fail closed even with --allow-local-effects.
    let undeclared = lattice_cmd(&config_path)
        .args([
            "runs",
            "signal",
            &run_id_str,
            "undeclared_signal",
            "--payload",
            r#"{"reviewer":"alice"}"#,
            "--allow-local-effects",
        ])
        .output()
        .expect("undeclared signal");
    assert!(!undeclared.status.success(), "undeclared signal name must fail closed");

    // 3. Missing required key from pinned workflow signal spec MUST fail closed.
    let missing_key = lattice_cmd(&config_path)
        .args([
            "runs",
            "signal",
            &run_id_str,
            "approve",
            "--payload",
            r#"{"wrong":"key"}"#,
            "--allow-local-effects",
        ])
        .output()
        .expect("missing required key");
    assert!(!missing_key.status.success(), "missing required key must fail closed");

    // 4. Signal targeting a finished/terminal run MUST fail closed.
    let terminal_sig = lattice_cmd(&config_path)
        .args([
            "runs",
            "signal",
            &terminal_run_id.0.to_string(),
            "approve",
            "--payload",
            r#"{"reviewer":"alice"}"#,
            "--allow-local-effects",
        ])
        .output()
        .expect("terminal signal");
    assert!(!terminal_sig.status.success(), "signal against finished run must fail closed");

    // 5. Valid signal against active run with --allow-local-effects succeeds.
    let allowed = lattice_cmd(&config_path)
        .args([
            "runs",
            "signal",
            &run_id_str,
            "approve",
            "--payload",
            r#"{"reviewer":"alice"}"#,
            "--allow-local-effects",
        ])
        .output()
        .expect("signal with authority");
    assert!(
        allowed.status.success(),
        "signal with authority failed: stderr={}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    let event_json: serde_json::Value = serde_json::from_slice(&allowed.stdout).expect("parse signal event");
    assert_eq!(event_json["seq"], serde_json::json!(1));
    assert_eq!(event_json["run_id"], serde_json::json!(run_id));
    assert_eq!(event_json["signal_name"], serde_json::json!("approve"));

    // 6. Read-only queries: status & pending_signals
    let status_out = lattice_cmd(&config_path)
        .args(["runs", "query", &run_id_str, "status", "--output", "json"])
        .output()
        .expect("query status");
    assert!(status_out.status.success());
    let status_json: serde_json::Value = serde_json::from_slice(&status_out.stdout).expect("parse status query");
    assert_eq!(status_json["workflow_name"], serde_json::json!("signal-demo"));

    let pending_out = lattice_cmd(&config_path)
        .args(["runs", "query", &run_id_str, "pending_signals", "--output", "json"])
        .output()
        .expect("query pending_signals");
    assert!(pending_out.status.success());
    let pending_json: serde_json::Value = serde_json::from_slice(&pending_out.stdout).expect("parse pending query");
    assert_eq!(pending_json["count"], serde_json::json!(1));
    assert_eq!(pending_json["signals"][0]["signal_name"], serde_json::json!("approve"));
}

#[test]
fn cli_lineage_admit_chain_bounds_duplicate_fork_and_show() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());

    // Read-only `lineage show` on empty data_dir must NOT create temporal_control.redb!
    let empty_show = lattice_cmd(&config_path)
        .args(["lineage", "show", "100", "--output", "json"])
        .output()
        .expect("empty lineage show");
    assert!(empty_show.status.success());
    assert!(
        !data_dir
            .join(lattice::temporal_control::TEMPORAL_CONTROL_DB_FILE)
            .exists(),
        "read-only lineage show must never create a missing temporal_control.redb"
    );

    // Save workflow with pinned ContinueAsNewPolicy(max_generations=2, require_operator_approval=true)
    // and authoritative terminal parent runs.
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("rsi-wave", WorkflowTimestamp::epoch());
    workflow.add_shell_node("train", "printf 'ok'");
    workflow.continue_as_new = Some(
        lattice::temporal_control::ContinueAsNewPolicy::new(2, true).expect("policy"),
    );
    store.save_workflow(&workflow).expect("save rsi-wave");
    store
        .save_run(&lattice::store::RunRecord {
            run_id: lattice::engine::RunId(100),
            owner: lattice::store::RunOwner::Unscoped,
            workflow_name: "rsi-wave".to_string(),
            started_epoch_ms: 1_000,
            finished_epoch_ms: Some(2_000),
            node_count: 1,
            cache_hits: 0,
            failures: 0,
        })
        .expect("save terminal parent 100");
    drop(store);

    // Without --approved, pinned require_operator_approval=true MUST fail closed.
    let unapproved = lattice_cmd(&config_path)
        .args([
            "lineage",
            "admit",
            "--parent-run-id",
            "100",
            "--workflow",
            "rsi-wave",
            "--generation",
            "0",
            "--remaining-budget",
            "50",
            "--output",
            "json",
        ])
        .output()
        .expect("unapproved admit");
    assert!(
        !unapproved.status.success(),
        "pinned require_operator_approval=true must reject unapproved handoff"
    );

    // G0 -> G1
    let g0 = lattice_cmd(&config_path)
        .args([
            "lineage",
            "admit",
            "--parent-run-id",
            "100",
            "--workflow",
            "rsi-wave",
            "--generation",
            "0",
            "--remaining-budget",
            "50",
            "--inputs",
            r#"{"round":0}"#,
            "--approved",
            "--output",
            "json",
        ])
        .output()
        .expect("admit G0");
    assert!(
        g0.status.success(),
        "G0 admit failed: stderr={}",
        String::from_utf8_lossy(&g0.stderr)
    );
    let g0_edge: serde_json::Value = serde_json::from_slice(&g0.stdout).expect("parse g0 edge");
    let child_1 = g0_edge["child_run_id"].as_u64().expect("child_1");

    // Mark child_1 terminal in Store before admitting G1 -> G2.
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("reopen store");
    store
        .save_run(&lattice::store::RunRecord {
            run_id: lattice::engine::RunId(child_1),
            owner: lattice::store::RunOwner::Unscoped,
            workflow_name: "rsi-wave".to_string(),
            started_epoch_ms: 2_100,
            finished_epoch_ms: Some(3_000),
            node_count: 1,
            cache_hits: 0,
            failures: 0,
        })
        .expect("save terminal child_1");
    drop(store);

    // G1 -> G2
    let g1 = lattice_cmd(&config_path)
        .args([
            "lineage",
            "admit",
            "--parent-run-id",
            &child_1.to_string(),
            "--workflow",
            "rsi-wave",
            "--generation",
            "1",
            "--remaining-budget",
            "40",
            "--inputs",
            r#"{"round":1}"#,
            "--approved",
            "--output",
            "json",
        ])
        .output()
        .expect("admit G1");
    assert!(
        g1.status.success(),
        "G1 admit failed: stderr={}",
        String::from_utf8_lossy(&g1.stderr)
    );
    let g1_edge: serde_json::Value = serde_json::from_slice(&g1.stdout).expect("parse g1 edge");
    let child_2 = g1_edge["child_run_id"].as_u64().expect("child_2");

    // Mark child_2 terminal in Store; attempting G2 MUST fail closed against pinned max_generations=2
    // even if caller passes --max-generations 99!
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("reopen store");
    store
        .save_run(&lattice::store::RunRecord {
            run_id: lattice::engine::RunId(child_2),
            owner: lattice::store::RunOwner::Unscoped,
            workflow_name: "rsi-wave".to_string(),
            started_epoch_ms: 3_100,
            finished_epoch_ms: Some(4_000),
            node_count: 1,
            cache_hits: 0,
            failures: 0,
        })
        .expect("save terminal child_2");
    drop(store);

    let g2 = lattice_cmd(&config_path)
        .args([
            "lineage",
            "admit",
            "--parent-run-id",
            &child_2.to_string(),
            "--workflow",
            "rsi-wave",
            "--generation",
            "2",
            "--max-generations",
            "99",
            "--remaining-budget",
            "30",
            "--approved",
            "--output",
            "json",
        ])
        .output()
        .expect("admit G2");
    assert!(!g2.status.success(), "exceeding pinned max_generations must fail closed");
    let g2_err = String::from_utf8_lossy(&g2.stderr);
    assert!(g2_err.contains("max generations"), "unexpected error: {g2_err}");

    // Duplicate fork on parent 100 -> fail-closed AlreadyContinued
    let dup = lattice_cmd(&config_path)
        .args([
            "lineage",
            "admit",
            "--parent-run-id",
            "100",
            "--workflow",
            "rsi-wave",
            "--generation",
            "0",
            "--remaining-budget",
            "50",
            "--approved",
            "--output",
            "json",
        ])
        .output()
        .expect("duplicate fork");
    assert!(!dup.status.success(), "duplicate fork must fail closed");
    let dup_err = String::from_utf8_lossy(&dup.stderr);
    assert!(dup_err.contains("already continued"), "unexpected error: {dup_err}");

    // lineage show 100 -> ordered chain [G0, G1]
    let show = lattice_cmd(&config_path)
        .args(["lineage", "show", "100", "--output", "json"])
        .output()
        .expect("lineage show");
    assert!(show.status.success());
    let chain: Vec<serde_json::Value> = serde_json::from_slice(&show.stdout).expect("parse chain");
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0]["parent_run_id"], serde_json::json!(100));
    assert_eq!(chain[0]["child_run_id"], serde_json::json!(child_1));
    assert_eq!(chain[1]["parent_run_id"], serde_json::json!(child_1));
    assert_eq!(chain[1]["child_run_id"], serde_json::json!(child_2));
}

#[test]
fn cli_queue_enqueue_lease_heartbeat_complete_and_reclaim() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());

    // Save real workflow in Store so queue enqueue binds its authoritative blake3 revision.
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut train_wf = Workflow::new("train-wf", WorkflowTimestamp::epoch());
    train_wf.add_shell_node("step", "printf 'train'");
    store.save_workflow(&train_wf).expect("save train-wf");
    drop(store);

    // 1. Enqueue item-1 requiring gpu + nvme
    let enq = lattice_cmd(&config_path)
        .args([
            "queue",
            "enqueue",
            "--queue",
            "spark-fleet",
            "--item-id",
            "item-1",
            "--workflow",
            "train-wf",
            "--run-id",
            "7",
            "--node-id",
            "1",
            "--cap",
            "gpu",
            "--cap",
            "nvme",
        ])
        .output()
        .expect("enqueue item-1");
    assert!(
        enq.status.success(),
        "enqueue failed: stderr={}",
        String::from_utf8_lossy(&enq.stderr)
    );

    // 2. Worker lacking nvme gets null lease (registers coordinator policy max_concurrent=2, lease_timeout_ms=30000)
    let no_lease = lattice_cmd(&config_path)
        .args([
            "queue",
            "lease",
            "--queue",
            "spark-fleet",
            "--worker-id",
            "cpu-worker",
            "--cap",
            "gpu",
            "--max-concurrent",
            "2",
            "--lease-timeout-ms",
            "30000",
        ])
        .output()
        .expect("lease mismatch");
    assert!(no_lease.status.success());
    let no_lease_json: serde_json::Value = serde_json::from_slice(&no_lease.stdout).expect("parse null lease");
    assert!(no_lease_json.is_null(), "worker missing capabilities must not lease item");

    // 2b. Second claimant attempting to raise max_concurrent above coordinator policy MUST fail closed!
    let rogue_lease = lattice_cmd(&config_path)
        .args([
            "queue",
            "lease",
            "--queue",
            "spark-fleet",
            "--worker-id",
            "rogue-worker",
            "--cap",
            "gpu",
            "--cap",
            "nvme",
            "--max-concurrent",
            "10",
            "--lease-timeout-ms",
            "30000",
        ])
        .output()
        .expect("rogue lease");
    assert!(
        !rogue_lease.status.success(),
        "second claimant raising max_concurrent above registered policy must fail closed"
    );

    // 3. Capable worker leases item-1
    let lease_out = lattice_cmd(&config_path)
        .args([
            "queue",
            "lease",
            "--queue",
            "spark-fleet",
            "--worker-id",
            "spark-a0a0",
            "--cap",
            "gpu",
            "--cap",
            "nvme",
            "--max-concurrent",
            "2",
            "--lease-timeout-ms",
            "30000",
        ])
        .output()
        .expect("lease item-1");
    assert!(lease_out.status.success());
    let lease_json: serde_json::Value = serde_json::from_slice(&lease_out.stdout).expect("parse lease");
    assert_eq!(lease_json["item_id"], serde_json::json!("item-1"));
    let token = lease_json["lease_token"].as_str().expect("lease token").to_string();

    // 4. Heartbeat extends lease and stores progress
    let hb_out = lattice_cmd(&config_path)
        .args([
            "queue",
            "heartbeat",
            "--item-id",
            "item-1",
            "--lease-token",
            &token,
            "--extend-ms",
            "60000",
            "--progress",
            r#"{"step":4,"total":10}"#,
        ])
        .output()
        .expect("heartbeat");
    assert!(
        hb_out.status.success(),
        "heartbeat failed: stderr={}",
        String::from_utf8_lossy(&hb_out.stderr)
    );

    // 5. Complete lease
    let done_out = lattice_cmd(&config_path)
        .args([
            "queue",
            "complete",
            "--item-id",
            "item-1",
            "--lease-token",
            &token,
            "--output-digest",
            "abcdef0123456789",
        ])
        .output()
        .expect("complete");
    assert!(
        done_out.status.success(),
        "complete failed: stderr={}",
        String::from_utf8_lossy(&done_out.stderr)
    );
    let done_json: serde_json::Value = serde_json::from_slice(&done_out.stdout).expect("parse complete");
    assert_eq!(done_json["state"], serde_json::json!("Completed"));
    assert_eq!(done_json["output_digest"], serde_json::json!("abcdef0123456789"));

    // 6. Expired lease reclaim scoped strictly to named queue (other-queue must NOT be reclaimed)
    let enq_other = lattice_cmd(&config_path)
        .args([
            "queue",
            "enqueue",
            "--queue",
            "other-queue",
            "--item-id",
            "item-other-expire",
            "--workflow",
            "train-wf",
            "--run-id",
            "9",
            "--node-id",
            "1",
            "--cap",
            "gpu",
        ])
        .output()
        .expect("enqueue other-queue");
    assert!(enq_other.status.success());
    let lease_other = lattice_cmd(&config_path)
        .args([
            "queue",
            "lease",
            "--queue",
            "other-queue",
            "--worker-id",
            "other-worker",
            "--cap",
            "gpu",
            "--lease-timeout-ms",
            "1",
        ])
        .output()
        .expect("lease other-queue");
    assert!(lease_other.status.success());

    let enq2 = lattice_cmd(&config_path)
        .args([
            "queue",
            "enqueue",
            "--queue",
            "spark-fleet",
            "--item-id",
            "item-expire",
            "--workflow",
            "train-wf",
            "--run-id",
            "8",
            "--node-id",
            "2",
            "--cap",
            "gpu",
        ])
        .output()
        .expect("enqueue item-expire");
    assert!(enq2.status.success());

    let short_lease = lattice_cmd(&config_path)
        .args([
            "queue",
            "lease",
            "--queue",
            "spark-fleet",
            "--worker-id",
            "crashed-worker",
            "--cap",
            "gpu",
            "--max-concurrent",
            "2",
            "--lease-timeout-ms",
            "1",
        ])
        .output()
        .expect("short lease");
    assert!(short_lease.status.success());

    thread::sleep(Duration::from_millis(25));

    let reclaim_out = lattice_cmd(&config_path)
        .args(["queue", "reclaim", "--queue", "spark-fleet"])
        .output()
        .expect("reclaim");
    assert!(reclaim_out.status.success());
    let reclaim_json: serde_json::Value = serde_json::from_slice(&reclaim_out.stdout).expect("parse reclaim");
    assert_eq!(
        reclaim_json["reclaimed_item_ids"],
        serde_json::json!(["item-expire"]),
        "reclaim --queue spark-fleet must NOT reclaim items from other-queue"
    );

    // Healthy worker can now lease the reclaimed item.
    let failover_lease = lattice_cmd(&config_path)
        .args([
            "queue",
            "lease",
            "--queue",
            "spark-fleet",
            "--worker-id",
            "spark-6d1b",
            "--cap",
            "gpu",
        ])
        .output()
        .expect("failover lease");
    assert!(failover_lease.status.success());
    let failover_json: serde_json::Value = serde_json::from_slice(&failover_lease.stdout).expect("parse failover lease");
    assert_eq!(failover_json["item_id"], serde_json::json!("item-expire"));
    assert_eq!(failover_json["worker_id"], serde_json::json!("spark-6d1b"));
}

#[test]
fn cli_nickel_import_supports_temporal_fields_and_rejects_allow_on_replay() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());

    // 1. Supported persisted declarations (`signals` + `continue_as_new`) import, reopen,
    // round-trip through export, and change workflow_revision.
    let valid_ncl = temp_dir.path().join("temporal_persisted.ncl");
    std::fs::write(
        &valid_ncl,
        r#"{
  meta = {
    name = "temporal-persisted",
    description = "Workflow with persisted signal & continue_as_new declarations",
    created = "2026-12-01T00:00:00Z",
    modified = "2026-12-01T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "build",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        { id = 10, label = "out", type_tag = "text" },
      ],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "printf 'ok'",
      timeout_secs = 30,
      pipe_stdin = false,
    },
  ],
  triggers = [],
  signals = [
    {
      name = "approve",
      required_keys = ["reviewer"],
      max_payload_bytes = 4096,
    },
  ],
  continue_as_new = {
    max_generations = 5,
    require_operator_approval = false,
  },
}
"#,
    )
    .expect("write persisted ncl");

    let import_ok = lattice_cmd(&config_path)
        .arg("import")
        .arg(&valid_ncl)
        .output()
        .expect("import persisted ncl");
    assert!(
        import_ok.status.success(),
        "valid temporal .ncl import failed: stdout={} stderr={}",
        String::from_utf8_lossy(&import_ok.stdout),
        String::from_utf8_lossy(&import_ok.stderr),
    );

    // Reopen Store and verify persisted declarations survived & affect workflow_revision.
    let reloaded = Store::load_workflow_read_only(&data_dir.join(STORE_FILE_NAME), "temporal-persisted")
        .expect("load read-only")
        .expect("workflow persisted");
    assert_eq!(reloaded.signals.len(), 1);
    assert_eq!(reloaded.signals[0].name, "approve");
    assert_eq!(reloaded.signals[0].required_keys, vec!["reviewer".to_string()]);
    assert_eq!(
        reloaded.continue_as_new.as_ref().map(|p| p.max_generations),
        Some(5)
    );
    let rev_with_policy = lattice::orchestration::workflow_revision(&reloaded)
        .expect("revision with policy")
        .content_hash;
    let mut without_policy = reloaded.clone();
    without_policy.signals.clear();
    without_policy.continue_as_new = None;
    let rev_without_policy = lattice::orchestration::workflow_revision(&without_policy)
        .expect("revision without policy")
        .content_hash;
    assert_ne!(
        rev_with_policy, rev_without_policy,
        "persisted temporal policy MUST change workflow_revision"
    );

    // Export with --expanded and verify round-trip preserves signals and continue_as_new.
    let exported_path = temp_dir.path().join("exported_persisted.ncl");
    let export_ok = lattice_cmd(&config_path)
        .args(["export", "--expanded", "temporal-persisted"])
        .arg(&exported_path)
        .output()
        .expect("export persisted");
    assert!(
        export_ok.status.success(),
        "export failed: stderr={}",
        String::from_utf8_lossy(&export_ok.stderr)
    );
    let exported_text = std::fs::read_to_string(&exported_path).expect("read exported ncl");
    assert!(exported_text.contains("approve"), "exported ncl must preserve signals");
    assert!(
        exported_text.contains("max_generations"),
        "exported ncl must preserve continue_as_new"
    );

    // Re-import the exported --expanded .ncl into a fresh store and prove its Nickel contract
    // validates cleanly AND produces the exact same workflow_revision & expanded_identity!
    let reimport_dir = tempfile::tempdir().expect("reimport dir");
    let (reimport_cfg, reimport_data) = write_isolated_config(reimport_dir.path());
    let reimport_ok = lattice_cmd(&reimport_cfg)
        .arg("import")
        .arg(&exported_path)
        .output()
        .expect("re-import exported ncl");
    assert!(
        reimport_ok.status.success(),
        "re-importing expanded export failed: stdout={} stderr={}",
        String::from_utf8_lossy(&reimport_ok.stdout),
        String::from_utf8_lossy(&reimport_ok.stderr),
    );
    let reimported = Store::load_workflow_read_only(&reimport_data.join(STORE_FILE_NAME), "temporal-persisted")
        .expect("load reimported")
        .expect("reimported workflow exists");
    let rev_reimported = lattice::orchestration::workflow_revision(&reimported)
        .expect("reimported revision")
        .content_hash;
    assert_eq!(rev_reimported, rev_with_policy, "re-imported expanded export must match revision");
    assert_ne!(
        lattice::authoring::expanded_identity(&reloaded).expect("id with policy"),
        lattice::authoring::expanded_identity(&without_policy).expect("id without policy"),
        "source readmission expanded_identity MUST change when temporal policy changes"
    );

    // export-n8n MUST fail closed instead of silently dropping persisted signals / continue_as_new!
    let n8n_out_path = temp_dir.path().join("dropped.n8n.json");
    let n8n_err = lattice_cmd(&config_path)
        .args(["export-n8n", "temporal-persisted"])
        .arg(&n8n_out_path)
        .output()
        .expect("export-n8n");
    assert!(
        !n8n_err.status.success(),
        "export-n8n MUST reject workflows with persisted signals/continue_as_new rather than dropping policy"
    );

    // 2. Regression: un-wired execution policies (`task_queue`, `retry`, `hooks`, etc.) MUST fail
    // closed on import instead of being silently discarded!
    let unwired_ncl = temp_dir.path().join("temporal_unwired.ncl");
    std::fs::write(
        &unwired_ncl,
        r#"{
  meta = {
    name = "temporal-unwired",
    description = "Workflow with unwired node task_queue policy",
    created = "2026-12-01T00:00:00Z",
    modified = "2026-12-01T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "build",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        { id = 10, label = "out", type_tag = "text" },
      ],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "printf 'ok'",
      timeout_secs = 30,
      pipe_stdin = false,
      task_queue = "spark-fleet",
    },
  ],
  triggers = [],
}
"#,
    )
    .expect("write unwired ncl");

    let import_unwired = lattice_cmd(&config_path)
        .arg("import")
        .arg(&unwired_ncl)
        .output()
        .expect("import unwired ncl");
    assert!(
        !import_unwired.status.success(),
        "import with un-wired task_queue MUST fail closed rather than silently discarding policy"
    );
    let unwired_err = String::from_utf8_lossy(&import_unwired.stderr);
    assert!(
        unwired_err.contains("task_queue") && unwired_err.contains("not yet wired"),
        "stderr should explain fail-closed rejection: {unwired_err}"
    );

    // 3. Invalid allow_on_replay=true MUST still fail validation.
    let invalid_ncl = temp_dir.path().join("temporal_bad_hook.ncl");
    std::fs::write(
        &invalid_ncl,
        r#"{
  meta = {
    name = "temporal-bad-hook",
    description = "Workflow illegally enabling hook execution during replay",
    created = "2026-12-01T00:00:00Z",
    modified = "2026-12-01T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "build",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        { id = 10, label = "out", type_tag = "text" },
      ],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "printf 'ok'",
      timeout_secs = 30,
      pipe_stdin = false,
    },
  ],
  triggers = [],
  hooks = [
    {
      name = "illegal-replay-hook",
      event = "on_run_complete",
      command = "printf 'bad'",
      timeout_secs = 10,
      allow_on_replay = true,
    },
  ],
}
"#,
    )
    .expect("write invalid ncl");

    let import_err = lattice_cmd(&config_path)
        .arg("import")
        .arg(&invalid_ncl)
        .output()
        .expect("import invalid ncl");
    assert!(
        !import_err.status.success(),
        "import with allow_on_replay=true MUST fail closed"
    );
    let stderr = String::from_utf8_lossy(&import_err.stderr);
    assert!(
        stderr.contains("allow_on_replay"),
        "stderr should cite allow_on_replay rejection: {stderr}"
    );
}
