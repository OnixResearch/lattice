//! Regression tests for first-user CLI/authority/config fixes (#43, #46, #48, #49, #51).

use std::path::Path;
use std::process::Command;

use lattice::config::load_app_config;
use lattice::engine::workflow::NodeConfig;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::file_node::FileOperationKind;
use lattice::headless::HeadlessRunStatus;
use lattice::headless::HeadlessRunSummary;
use lattice::orchestration::workflow_revision;
use lattice::store::Store;

const STORE_FILE_NAME: &str = "lattice.redb";

fn write_isolated_config(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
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

#[test]
fn issue_51_default_run_fails_closed_with_redacted_error_code_and_allow_local_effects_succeeds() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());
    let marker_file = temp_dir.path().join("ran.txt");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("local-shell-demo", WorkflowTimestamp::epoch());
    workflow.add_shell_node(
        "write marker",
        format!("printf 'ok-local' > {:?}", marker_file.display().to_string()),
    );
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // 1. Default run MUST fail closed and surface AuthorityUnavailable in JSON + stderr.
    let denied = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("local-shell-demo")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run default fail-closed");

    assert!(!denied.status.success(), "default run must fail closed");
    assert!(!marker_file.exists(), "denied run must not execute shell side effect");
    let denied_json: serde_json::Value = serde_json::from_slice(&denied.stdout).expect("parse denied json");
    assert_eq!(denied_json["status"], "failed");
    assert_eq!(denied_json["error_codes"], serde_json::json!(["authority_unavailable"]));
    let summary: HeadlessRunSummary = serde_json::from_slice(&denied.stdout).expect("backwards-compatible summary");
    assert_eq!(summary.status, HeadlessRunStatus::Failed);
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(stderr.contains("AuthorityUnavailable"), "stderr should explain denial: {stderr}");
    assert!(stderr.contains("--allow-local-effects"), "stderr should mention opt-in flag: {stderr}");

    // 2. Explicit --allow-local-effects executes the real shell node cleanly.
    let allowed = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("local-shell-demo")
        .arg("--allow-local-effects")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run with --allow-local-effects");

    assert!(
        allowed.status.success(),
        "expected success with --allow-local-effects; stdout={} stderr={}",
        String::from_utf8_lossy(&allowed.stdout),
        String::from_utf8_lossy(&allowed.stderr),
    );
    let ok_summary: HeadlessRunSummary = serde_json::from_slice(&allowed.stdout).expect("parse ok summary");
    assert_eq!(ok_summary.status, HeadlessRunStatus::Succeeded);
    assert_eq!(ok_summary.failures, 0);
    assert_eq!(std::fs::read_to_string(&marker_file).expect("marker written"), "ok-local");
}

#[test]
fn issue_51_allow_local_effects_executes_file_node_with_allowed_root() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());
    let work_root = temp_dir.path().join("files");
    std::fs::create_dir_all(&work_root).expect("create file root");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("local-file-demo", WorkflowTimestamp::epoch());
    let node_id = workflow.add_file_node("write file", FileOperationKind::Write, "files/hello.txt");
    workflow.set_node_config(
        node_id,
        NodeConfig::File {
            operation: FileOperationKind::Write,
            path: "files/hello.txt".to_string(),
            content: Some("file-ok".to_string()),
            overwrite: true,
            allowed_roots: vec![".".to_string()],
        },
    );
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    let output = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .current_dir(temp_dir.path())
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("local-file-demo")
        .arg("--allow-local-effects")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run file workflow");

    assert!(
        output.status.success(),
        "file node should succeed; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        std::fs::read_to_string(work_root.join("hello.txt")).expect("read written file"),
        "file-ok",
    );
}

#[test]
fn issue_43_init_isolates_data_dir_and_load_app_config_expands_tilde() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let pwd_dir = temp_dir.path().join("cwd");
    let cfg_dir = temp_dir.path().join("isolated-cfg");
    std::fs::create_dir_all(&pwd_dir).expect("create cwd");
    let config_path = cfg_dir.join("config.ncl");

    let init = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .current_dir(&pwd_dir)
        .arg("--config")
        .arg(&config_path)
        .arg("--init")
        .output()
        .expect("run --init");
    assert!(init.status.success(), "init stderr: {}", String::from_utf8_lossy(&init.stderr));

    // Import an example workflow from pwd_dir; must NOT create ./~ in pwd_dir, and must store DB in cfg_dir/data.
    let example_workflow = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/workflows/daily-digest.ncl");
    let import = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .current_dir(&pwd_dir)
        .arg("--config")
        .arg(&config_path)
        .arg("import")
        .arg(&example_workflow)
        .output()
        .expect("run import");
    assert!(import.status.success(), "import stderr: {}", String::from_utf8_lossy(&import.stderr));
    assert!(!pwd_dir.join("~").exists(), "must never create literal ./~ directory in $PWD");
    assert!(cfg_dir.join("data").join(STORE_FILE_NAME).exists(), "store must be isolated under <cfg_dir>/data");

    // Also verify explicit tilde data_dir in a config file expands against $HOME.
    let tilde_cfg_path = temp_dir.path().join("tilde.ncl");
    std::fs::write(
        &tilde_cfg_path,
        "{\n  data_dir = \"~/.lattice-tilde-check\",\n  default_timeout_secs = 60,\n  shell = \"sh\",\n}\n",
    )
    .expect("write tilde config");
    let loaded = load_app_config(&tilde_cfg_path).expect("load tilde config");
    let expected = home::home_dir().expect("home dir").join(".lattice-tilde-check");
    assert_eq!(loaded.data_dir, expected);
}

#[test]
fn issue_46_log_file_appends_without_truncating_and_runs_show_emits_redacted_error_code() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());
    let custom_log = temp_dir.path().join("custom.log");
    std::fs::write(&custom_log, "sentinel-prior-line\n").expect("seed log file");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("runs-show-denied", WorkflowTimestamp::epoch());
    workflow.add_shell_node("secret step", "printf 'SUPER_SECRET_TOKEN_123'");
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    // Run twice with LATTICE_LOG_FILE set: must append, never truncate prior line.
    let run_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .env("LATTICE_LOG_FILE", &custom_log)
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("runs-show-denied")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run workflow");
    assert!(!run_out.status.success());
    let summary: HeadlessRunSummary = serde_json::from_slice(&run_out.stdout).expect("parse summary");

    let show_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .env("LATTICE_LOG_FILE", &custom_log)
        .arg("--config")
        .arg(&config_path)
        .arg("runs")
        .arg("show")
        .arg(summary.run_id.0.to_string())
        .arg("--output")
        .arg("json")
        .output()
        .expect("runs show");
    assert!(show_out.status.success(), "runs show stderr: {}", String::from_utf8_lossy(&show_out.stderr));

    let log_contents = std::fs::read_to_string(&custom_log).expect("read log");
    assert!(log_contents.starts_with("sentinel-prior-line\n"), "log file must append, not truncate");

    let show_text = String::from_utf8_lossy(&show_out.stdout);
    assert!(!show_text.contains("SUPER_SECRET_TOKEN_123"), "runs show must never leak secret payloads");
    let show_json: serde_json::Value = serde_json::from_slice(&show_out.stdout).expect("parse runs show json");
    assert_eq!(show_json["details"]["nodes"][0]["error_present"], true);
    assert_eq!(show_json["details"]["nodes"][0]["error_code"], "authority_unavailable");
}

#[test]
fn issue_48_workflow_list_and_show_report_exact_workflow_revision() {
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("inspect-rev-demo", WorkflowTimestamp::epoch());
    let n0 = workflow.add_shell_node("producer", "printf hi");
    let n1 = workflow.add_shell_node("consumer", "cat");
    let out_port = workflow.graph.node(n0).expect("n0").output_ports[0].id;
    let in_port = workflow.graph.node(n1).expect("n1").input_ports[0].id;
    workflow.graph.add_edge(out_port, in_port).expect("connect");
    store.save_workflow(&workflow).expect("save workflow");
    let expected_hash = workflow_revision(&workflow).expect("revision").content_hash.to_string();
    let expected_rev = format!("blake3:{expected_hash}");
    drop(store);

    let list_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("workflow")
        .arg("list")
        .arg("--output")
        .arg("json")
        .output()
        .expect("workflow list");
    assert!(list_out.status.success(), "list stderr: {}", String::from_utf8_lossy(&list_out.stderr));
    let list_json: serde_json::Value = serde_json::from_slice(&list_out.stdout).expect("parse list json");
    assert_eq!(list_json.as_array().expect("array").len(), 1);
    assert_eq!(list_json[0]["name"], "inspect-rev-demo");
    assert_eq!(list_json[0]["workflow_revision"], expected_rev);
    assert_eq!(list_json[0]["content_hash"], expected_hash);

    let show_out = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("workflow")
        .arg("show")
        .arg("inspect-rev-demo")
        .arg("--output")
        .arg("json")
        .output()
        .expect("workflow show");
    assert!(show_out.status.success(), "show stderr: {}", String::from_utf8_lossy(&show_out.stderr));
    let show_json: serde_json::Value = serde_json::from_slice(&show_out.stdout).expect("parse show json");
    assert_eq!(show_json["name"], "inspect-rev-demo");
    assert_eq!(show_json["workflow_revision"], expected_rev);
    assert_eq!(show_json["content_hash"], expected_hash);
    assert_eq!(show_json["node_count"], 2);
    assert_eq!(show_json["edge_count"], 1);
    assert_eq!(show_json["nodes"].as_array().expect("nodes").len(), 2);
    assert_eq!(show_json["edges"].as_array().expect("edges").len(), 1);
}

#[test]
fn issue_49_version_flag_and_repeatable_run_env_overrides() {
    let ver = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(ver.status.success());
    let ver_stdout = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_stdout.contains("lattice"), "expected lattice version, got: {ver_stdout}");

    let short_ver = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("-V")
        .output()
        .expect("run -V");
    assert!(short_ver.status.success());
    assert_eq!(ver.stdout, short_ver.stdout);

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let (config_path, data_dir) = write_isolated_config(temp_dir.path());
    let env_dump_path = temp_dir.path().join("env.txt");

    let store = Store::new(data_dir.join(STORE_FILE_NAME)).expect("open store");
    let mut workflow = Workflow::new("env-override-demo", WorkflowTimestamp::epoch());
    workflow.add_shell_node(
        "dump env",
        format!("printf '%s|%s' \"$ALPHA\" \"$BETA\" > {:?}", env_dump_path.display().to_string()),
    );
    store.save_workflow(&workflow).expect("save workflow");
    drop(store);

    let run = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("env-override-demo")
        .arg("--allow-local-effects")
        .arg("--env")
        .arg("ALPHA=hello")
        .arg("--env")
        .arg("BETA=world=2")
        .arg("--output")
        .arg("json")
        .output()
        .expect("run with --env");
    assert!(
        run.status.success(),
        "run with --env failed; stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );
    assert_eq!(std::fs::read_to_string(&env_dump_path).expect("read env dump"), "hello|world=2");

    // Malformed --env fails cleanly.
    let bad_env = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("env-override-demo")
        .arg("--env")
        .arg("MISSING_EQUALS")
        .output()
        .expect("run with bad --env");
    assert!(!bad_env.status.success());
}
