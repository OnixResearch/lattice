//! Integration tests for Rising-Tide CLI & control-flow enhancements:
//! 1. `ConditionPredicate::StringNotEquals` (`ne:`) & `ConditionPredicate::StringIn` (`in:`)
//!    end-to-end.
//! 2. Global `--data-dir <PATH>` flag for `--init` and runtime subcommands.
//! 3. Live headless node progress streaming on `stderr` (`lattice run --progress
//!    <none|text|jsonl>`).

use std::path::Path;
use std::process::Command;

use lattice::config::load_app_config;
use lattice::control_flow::ConditionBranch;
use lattice::control_flow::ConditionNodeConfig;
use lattice::control_flow::parse_condition_predicate;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::headless::HeadlessRunStatus;
use lattice::headless::HeadlessRunSummary;
use lattice::store::Store;

const STORE_FILE_NAME: &str = "lattice.redb";

#[test]
fn init_with_data_dir_writes_custom_path_and_runtime_flag_overrides_store() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let cfg_dir = temp_dir.path().join("cfg");
    let config_path = cfg_dir.join("config.ncl");
    let init_data_dir = temp_dir.path().join("init-data");
    let override_data_dir = temp_dir.path().join("override-data");

    // 1. --init with --data-dir writes custom data_dir directly into config.ncl.
    let init = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("--data-dir")
        .arg(&init_data_dir)
        .arg("--init")
        .output()
        .expect("run --init --data-dir");
    assert!(init.status.success(), "init stderr: {}", String::from_utf8_lossy(&init.stderr));

    let loaded = load_app_config(&config_path).expect("generated config loads cleanly");
    assert_eq!(loaded.data_dir, init_data_dir);

    // Second --init refuses to clobber existing files.
    let second_init = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("--data-dir")
        .arg(&init_data_dir)
        .arg("--init")
        .output()
        .expect("second --init");
    assert!(!second_init.status.success(), "second --init must refuse to overwrite");

    // 2. Import using config's configured data_dir creates store in init_data_dir.
    let example_workflow = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/workflows/daily-digest.ncl");
    let import_default = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("import")
        .arg(&example_workflow)
        .output()
        .expect("import into init data dir");
    assert!(
        import_default.status.success(),
        "import_default stderr: {}",
        String::from_utf8_lossy(&import_default.stderr)
    );
    assert!(init_data_dir.join(STORE_FILE_NAME).exists());
    assert!(!override_data_dir.join(STORE_FILE_NAME).exists());

    // 3. Runtime --data-dir overrides config.ncl's data_dir for import & workflow list.
    let import_override = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("--data-dir")
        .arg(&override_data_dir)
        .arg("import")
        .arg(&example_workflow)
        .output()
        .expect("import with --data-dir override");
    assert!(
        import_override.status.success(),
        "import_override stderr: {}",
        String::from_utf8_lossy(&import_override.stderr)
    );
    assert!(override_data_dir.join(STORE_FILE_NAME).exists());

    let list_override = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("--data-dir")
        .arg(&override_data_dir)
        .arg("workflow")
        .arg("list")
        .arg("--output")
        .arg("json")
        .output()
        .expect("workflow list with --data-dir override");
    assert!(
        list_override.status.success(),
        "list_override stderr: {}",
        String::from_utf8_lossy(&list_override.stderr)
    );
    let listed: serde_json::Value = serde_json::from_slice(&list_override.stdout).expect("parse workflow list json");
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
}

#[test]
fn headless_run_progress_jsonl_and_text_stream_on_stderr_while_stdout_stays_pure_json() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let config_path = temp_dir.path().join("config.ncl");
    let data_dir = temp_dir.path().join("data");
    let branch_marker = temp_dir.path().join("branch-ran.txt");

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

    // Build a workflow exercising shell -> condition (`ne:` and `in:`) -> shell.
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("progress-and-condition-demo", WorkflowTimestamp::epoch());
    let emit = workflow.add_shell_node("emit-verdict", "printf 'RETRY'");
    let gate = workflow.add_condition_node("route-verdict", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "not_pass".to_string(),
                predicate: parse_condition_predicate("ne:PASS").expect("ne predicate parses"),
            },
            ConditionBranch {
                label: "retry_or_hold".to_string(),
                predicate: parse_condition_predicate("in:RETRY,HOLD").expect("in predicate parses"),
            },
            ConditionBranch {
                label: "pass".to_string(),
                predicate: parse_condition_predicate("eq:PASS").expect("eq predicate parses"),
            },
        ],
    });
    let on_retry = workflow.add_shell_node(
        "handle-retry",
        format!(
            "cat > /dev/null; printf 'SECRET_NODE_STDOUT_XYZ'; printf 'routed-retry' > {:?}",
            branch_marker.display().to_string()
        ),
    );
    let emit_stdout = workflow.graph.node(emit).expect("emit").output_ports[0].id;
    let gate_in = workflow.graph.node(gate).expect("gate").input_ports[0].id;
    let gate_retry_out = workflow.graph.node(gate).expect("gate").output_ports[1].id;
    let retry_in = workflow.graph.node(on_retry).expect("on_retry").input_ports[0].id;
    workflow.graph.add_edge(emit_stdout, gate_in).expect("edge emit->gate");
    workflow.graph.add_edge(gate_retry_out, retry_in).expect("edge gate->retry");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // 1. --output json --progress jsonl
    let jsonl_run = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("progress-and-condition-demo")
        .arg("--allow-local-effects")
        .arg("--output")
        .arg("json")
        .arg("--progress")
        .arg("jsonl")
        .output()
        .expect("run --progress jsonl");
    assert!(
        jsonl_run.status.success(),
        "jsonl run failed; stdout={} stderr={}",
        String::from_utf8_lossy(&jsonl_run.stdout),
        String::from_utf8_lossy(&jsonl_run.stderr),
    );
    assert_eq!(std::fs::read_to_string(&branch_marker).expect("branch marker"), "routed-retry");

    // stdout must parse cleanly as exact summary JSON.
    let summary: HeadlessRunSummary = serde_json::from_slice(&jsonl_run.stdout).expect("stdout is pure summary JSON");
    assert_eq!(summary.status, HeadlessRunStatus::Succeeded);
    assert_eq!(summary.failures, 0);
    assert_eq!(summary.completed, 3);

    // stderr must contain valid NDJSON lines with node_started and node_finished and zero secret
    // leakage.
    let stderr_text = String::from_utf8_lossy(&jsonl_run.stderr);
    assert!(!stderr_text.contains("SECRET_NODE_STDOUT_XYZ"), "progress stderr must never leak node stdout");
    let events: Vec<serde_json::Value> = stderr_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("invalid NDJSON line {line:?}: {err}")))
        .collect();
    assert!(
        events.iter().any(|ev| ev["event"] == "node_started" && ev["label"] == "emit-verdict"),
        "expected node_started for emit-verdict; events={events:?}"
    );
    assert!(
        events.iter().any(|ev| ev["event"] == "node_finished"
            && ev["label"] == "handle-retry"
            && ev["status"] == "completed"
            && ev["cached"] == false
            && ev["duration_ms"].is_u64()
            && ev["ts_ms"].is_u64()),
        "expected node_finished for handle-retry; events={events:?}"
    );
    let started_count = events.iter().filter(|ev| ev["event"] == "node_started").count();
    let finished_count = events.iter().filter(|ev| ev["event"] == "node_finished").count();
    assert_eq!(started_count, 3);
    assert_eq!(finished_count, 3);

    // 2. --output json --progress text on saved pure workflow (tests non-local-effects app_config path
    //    too!)
    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("reopen store");
    let mut pure_wf = Workflow::new("pure-progress-demo", WorkflowTimestamp::epoch());
    pure_wf.add_condition_node("pure-gate", ConditionNodeConfig {
        branches: vec![ConditionBranch {
            label: "always".to_string(),
            predicate: parse_condition_predicate("always").expect("always parses"),
        }],
    });
    store.save_workflow(&pure_wf).expect("save pure workflow");
    drop(store);

    let text_run = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("pure-progress-demo")
        .arg("--output")
        .arg("json")
        .arg("--progress")
        .arg("text")
        .output()
        .expect("run --progress text");
    assert!(
        text_run.status.success(),
        "text run failed; stdout={} stderr={}",
        String::from_utf8_lossy(&text_run.stdout),
        String::from_utf8_lossy(&text_run.stderr),
    );
    let pure_summary: HeadlessRunSummary = serde_json::from_slice(&text_run.stdout).expect("pure summary json");
    assert_eq!(pure_summary.status, HeadlessRunStatus::Succeeded);
    let text_stderr = String::from_utf8_lossy(&text_run.stderr);
    assert!(text_stderr.contains("[lattice] node 0 (pure-gate) started"), "stderr={text_stderr}");
    assert!(text_stderr.contains("[lattice] node 0 (pure-gate) completed ("), "stderr={text_stderr}");

    // 3. Default (--progress none) emits no progress lines on stderr.
    let quiet_run = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("pure-progress-demo")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run default quiet");
    assert!(quiet_run.status.success());
    assert!(String::from_utf8_lossy(&quiet_run.stderr).trim().is_empty());
}

#[test]
fn canonical_workflow_contract_library_imports_with_json_eq_and_resists_string_forgery() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let contract_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts/workflow.ncl");
    let contract_literal = serde_json::to_string(&contract_path.display().to_string()).expect("quote path");
    let clean_marker = temp_dir.path().join("clean-branch.txt");
    let forged_marker = temp_dir.path().join("forged-branch.txt");

    // Author a workflow using `contracts/workflow.ncl` and `json_eq:/bugs_found=...` where the
    // shell output contains a forged substring `"bugs_found":true` inside a JSON string field
    // while the actual `/bugs_found` boolean is `false`.
    let clean_cmd = format!("printf 'clean' > {}", serde_json::to_string(&clean_marker.display().to_string()).unwrap());
    let forged_cmd =
        format!("printf 'forged' > {}", serde_json::to_string(&forged_marker.display().to_string()).unwrap());
    let workflow_ncl = format!(
        r#"let W = import {contract_literal} in
{{
  meta = {{
    name = "canonical-contract-json-eq",
    description = "Exercises contracts/workflow.ncl and typed json_eq condition routing.",
  }},
  nodes = [
    {{
      id = 0,
      label = "audit-emit",
      input_ports = [{{ id = 0, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 1, label = "stdout", type_tag = "string" }},
        {{ id = 2, label = "stderr", type_tag = "string" }},
        {{ id = 3, label = "exit", type_tag = "exitcode" }},
      ],
    }},
    {{
      id = 1,
      label = "verdict-gate",
      input_ports = [{{ id = 4, label = "value", type_tag = "any" }}],
      output_ports = [
        {{ id = 5, label = "has_bugs", type_tag = "any" }},
        {{ id = 6, label = "clean", type_tag = "any" }},
      ],
    }},
    {{
      id = 2,
      label = "on-bugs",
      input_ports = [{{ id = 7, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 8, label = "stdout", type_tag = "string" }},
        {{ id = 9, label = "stderr", type_tag = "string" }},
        {{ id = 10, label = "exit", type_tag = "exitcode" }},
      ],
    }},
    {{
      id = 3,
      label = "on-clean",
      input_ports = [{{ id = 11, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 12, label = "stdout", type_tag = "string" }},
        {{ id = 13, label = "stderr", type_tag = "string" }},
        {{ id = 14, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [
    {{ source = 1, target = 4 }},
    {{ source = 5, target = 7 }},
    {{ source = 6, target = 11 }},
  ],
  configs = [
    W.shell_config 0 {emit_cmd},
    W.condition_config 1 [
      {{ label = "has_bugs", predicate = "json_eq:/bugs_found=true" }},
      {{ label = "clean", predicate = "json_eq:/bugs_found=false" }},
    ],
    W.shell_config 2 {forged_cmd_lit},
    W.shell_config 3 {clean_cmd_lit},
  ],
}} | W.Workflow
"#,
        emit_cmd = serde_json::to_string(
            r#"printf '%s\n' '{"bugs_found":false,"path":"/tmp/\"bugs_found\":true/report.json"}'"#,
        )
        .unwrap(),
        forged_cmd_lit = serde_json::to_string(&forged_cmd).unwrap(),
        clean_cmd_lit = serde_json::to_string(&clean_cmd).unwrap(),
    );

    let wf_path = temp_dir.path().join("workflow.ncl");
    std::fs::write(&wf_path, workflow_ncl).expect("write workflow.ncl");

    // Negative contract check: missing required `meta.name` must fail Nickel contract checking.
    let bad_wf_path = temp_dir.path().join("invalid.ncl");
    std::fs::write(
        &bad_wf_path,
        format!(
            "let W = import {contract_literal} in {{ meta = {{ description = \"missing name\" }}, nodes = [], edges = [], configs = [] }} | W.Workflow\n"
        ),
    )
    .expect("write invalid.ncl");
    assert!(
        lattice::workflow_format::load_workflow_nickel_file(&bad_wf_path).is_err(),
        "contracts/workflow.ncl must reject workflow missing required meta.name"
    );

    // Import and run via CLI to verify end-to-end Nickel contract + json_eq execution.
    let config_path = temp_dir.path().join("config.ncl");
    let data_dir = temp_dir.path().join("data");
    let init = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--init",
        ])
        .output()
        .expect("init");
    assert!(init.status.success(), "init stderr: {}", String::from_utf8_lossy(&init.stderr));

    let import = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "import",
            wf_path.to_str().unwrap(),
        ])
        .output()
        .expect("import");
    assert!(import.status.success(), "import stderr: {}", String::from_utf8_lossy(&import.stderr));

    let run = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "canonical-contract-json-eq",
            "--allow-local-effects",
            "--output",
            "json",
        ])
        .output()
        .expect("run");
    assert!(
        run.status.success(),
        "run failed; stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(clean_marker.exists(), "json_eq:/bugs_found=false must execute clean branch");
    assert!(
        !forged_marker.exists(),
        "json_eq:/bugs_found=true must resist forged substring in JSON string field"
    );
}

#[test]
fn workflow_contract_library_matches_portable_defaults_and_optional_schema_fields() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let contract_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contracts/workflow.ncl");
    let contract_literal = serde_json::to_string(&contract_path.display().to_string()).expect("quote path");

    // 1. Hand-authored NodeConfig omitting timeout_secs/pipe_stdin must receive PortableNodeConfig
    //    defaults (60, true), expand `matrix_fanouts`, accept `SecretEnvVar` without explicit `field`,
    //    and pass both `lattice import --check` and `lattice lint --strict`.
    let importable_wf_ncl = format!(
        r#"let W = import {contract_literal} in
{{
  meta = {{
    name = "contract-full-parity",
    description = "Verifies defaults (60, true), matrix_fanouts, signals, continue_as_new, and SecretEnvVar.field default.",
  }},
  nodes = [
    {{
      id = 0,
      label = "defaulted-shell",
      input_ports = [{{ id = 0, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 1, label = "stdout", type_tag = "string" }},
        {{ id = 2, label = "stderr", type_tag = "string" }},
        {{ id = 3, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 0,
      kind = "shell",
      command = "printf 'ok'",
      secret_env = [
        {{
          name = "API_TOKEN",
          provider = "env",
          key = "MY_API_TOKEN",
        }},
      ],
    }},
  ],
  matrix_fanouts = [
    {{
      name = "targets",
      items = [
        {{ key = "alpha", value = "a" }},
        {{ key = "beta", value = "b" }},
      ],
      command = "printf '%s' \"$MATRIX_ITEM\"",
    }},
  ],
  signals = [
    {{
      name = "operator_resume",
      required_keys = ["reason"],
      max_payload_bytes = 1024,
    }},
  ],
  continue_as_new = {{
    max_generations = 5,
    require_operator_approval = true,
  }},
}} | W.WorkflowWithTemporal
"#
    );
    let importable_wf_path = temp_dir.path().join("importable-workflow.ncl");
    std::fs::write(&importable_wf_path, &importable_wf_ncl).expect("write importable-workflow.ncl");

    let loaded = lattice::workflow_format::load_workflow_nickel_file(&importable_wf_path)
        .expect("contracted workflow using contracts/workflow.ncl must load cleanly");
    match loaded.node_config(lattice::engine::workflow::NodeId(0)) {
        Some(lattice::engine::workflow::NodeConfig::Shell {
            timeout_secs,
            pipe_stdin,
            ..
        }) => {
            assert_eq!(*timeout_secs, 60, "NodeConfig default timeout_secs must match PortableNodeConfig (60)");
            assert!(*pipe_stdin, "NodeConfig default pipe_stdin must match PortableNodeConfig (true)");
        }
        other => panic!("expected Shell config for node 0, got {other:?}"),
    }
    // 1 base shell node + 2 matrix item nodes + 1 matrix join merge node = 4 nodes.
    assert_eq!(loaded.graph.node_count(), 4, "matrix_fanouts must expand cleanly via contracts/workflow.ncl");
    assert_eq!(loaded.signals.len(), 1);
    assert!(loaded.continue_as_new.is_some());

    // Verify `lattice import --check` and `lattice lint --strict` both pass on the contracted workflow.
    let config_path = temp_dir.path().join("config.ncl");
    let data_dir = temp_dir.path().join("data");
    let init = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--init",
        ])
        .output()
        .expect("init");
    assert!(init.status.success(), "init stderr: {}", String::from_utf8_lossy(&init.stderr));

    let import_check = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "import",
            "--check",
            importable_wf_path.to_str().unwrap(),
        ])
        .output()
        .expect("import --check");
    assert!(
        import_check.status.success(),
        "import --check failed; stdout={} stderr={}",
        String::from_utf8_lossy(&import_check.stdout),
        String::from_utf8_lossy(&import_check.stderr)
    );

    let lint_strict = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .args([
            "--config",
            config_path.to_str().unwrap(),
            "lint",
            "--strict",
            importable_wf_path.to_str().unwrap(),
        ])
        .output()
        .expect("lint --strict");
    assert!(
        lint_strict.status.success(),
        "lint --strict failed; stdout={} stderr={}",
        String::from_utf8_lossy(&lint_strict.stdout),
        String::from_utf8_lossy(&lint_strict.stderr)
    );

    // 2. Verify all 5 optional NodeConfig temporal fields + top-level `hooks` pass Nickel contract
    //    checking and deserialize cleanly into `PortableWorkflow` (reaching Lattice's own
    //    `UnsupportedTemporalConfig` gate rather than Nickel or serde schema rejection).
    let temporal_fields_wf_ncl = format!(
        r#"let W = import {contract_literal} in
{{
  meta = {{
    name = "contract-temporal-fields",
    description = "Verifies optional retry, heartbeat_timeout_secs, task_queue, compensate_command, scatter, and hooks.",
  }},
  nodes = [
    {{
      id = 0,
      label = "temporal-shell",
      input_ports = [{{ id = 0, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 1, label = "stdout", type_tag = "string" }},
        {{ id = 2, label = "stderr", type_tag = "string" }},
        {{ id = 3, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 0,
      kind = "shell",
      command = "printf 'ok'",
      retry = {{
        max_attempts = 3,
        initial_interval_ms = 500,
        backoff_coefficient = 2.0,
        max_interval_ms = 5000,
        jitter = true,
      }},
      heartbeat_timeout_secs = 30,
      task_queue = "default-workers",
      compensate_command = "printf 'rollback'",
      scatter = {{
        max_parallel = 4,
        max_items = 16,
        require_disjoint_scopes = true,
      }},
    }},
  ],
  hooks = [
    {{
      name = "on-finish",
      event = "on_run_finally",
      command = "printf 'cleaned'",
      timeout_secs = 15,
    }},
  ],
}} | W.Workflow
"#
    );
    let temporal_fields_path = temp_dir.path().join("temporal-fields.ncl");
    std::fs::write(&temporal_fields_path, &temporal_fields_wf_ncl).expect("write temporal-fields.ncl");
    match lattice::workflow_format::load_workflow_nickel_file(&temporal_fields_path) {
        Err(lattice::workflow_format::WorkflowFormatError::UnsupportedTemporalConfig(_)) => {}
        other => panic!(
            "expected Nickel + PortableWorkflow decode to succeed and reach UnsupportedTemporalConfig, got {other:?}"
        ),
    }

    // 3. Negative contract check: `construction_runtime` on `WorkflowWithControls` must reject
    //    malformed objects (previously `Dyn` accepted arbitrary records).
    let bad_runtime_path = temp_dir.path().join("bad-construction-runtime.ncl");
    std::fs::write(
        &bad_runtime_path,
        format!(
            r#"let W = import {contract_literal} in
{{
  meta = {{ name = "bad-runtime", description = "bad construction_runtime" }},
  nodes = [],
  edges = [],
  configs = [],
  construction_profile = true,
  construction_runtime = {{ bogus = 123 }},
}} | W.WorkflowWithControls
"#
        ),
    )
    .expect("write bad-construction-runtime.ncl");
    assert!(
        lattice::workflow_format::load_workflow_nickel_file(&bad_runtime_path).is_err(),
        "WorkflowWithControls.construction_runtime must enforce 4-field ConstructionRuntimeBinding contract"
    );
}
