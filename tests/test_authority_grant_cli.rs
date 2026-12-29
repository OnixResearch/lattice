//! End-to-end CLI integration tests for `lattice authority grant`.

#[path = "support/run_inputs.rs"]
mod run_inputs_fixture;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use lattice::engine::effect::standalone::core::Profile;
use lattice::engine::workflow::NodeConfig;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::file_node::FileOperationKind;
use lattice::store::Store;

const WORKFLOW_NAME: &str = "authority-grant-e2e";
const ROOT_ALIAS: &str = "workspace";
const INPUT_FILE: &str = "input.txt";
const INPUT_CONTENT: &str = "capability-gated-payload";
const SHELL_SENTINEL: &str = "shell-ran.txt";

fn lattice_binary() -> &'static str {
    env!("CARGO_BIN_EXE_lattice")
}

fn run_cli(cwd: &Path, config: &Path, args: &[&str]) -> Output {
    Command::new(lattice_binary())
        .current_dir(cwd)
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .expect("lattice CLI executes")
}

fn write_base_config(config_path: &Path, data_dir: &Path) {
    let rendered = nickel_eval::to_nickel(&serde_json::json!({
        "data_dir": data_dir.to_string_lossy(),
        "default_timeout_secs": 60,
        "shell": "sh",
    }))
    .expect("base config renders to Nickel");
    std::fs::write(config_path, format!("{rendered}\n")).expect("base config writes");
}

fn setup_shell_and_file_workflow() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir creates");
    let config_path = dir.path().join("config.ncl");
    write_base_config(&config_path, &data_dir);

    let workspace_dir = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).expect("workspace dir creates");
    std::fs::write(workspace_dir.join(INPUT_FILE), INPUT_CONTENT).expect("input file writes");

    let sentinel_path = dir.path().join(SHELL_SENTINEL);
    let quoted_sentinel = format!("'{}'", sentinel_path.to_str().expect("UTF-8 path").replace('\'', "'\"'\"'"));

    let mut workflow = Workflow::new(WORKFLOW_NAME, WorkflowTimestamp::epoch());
    let file_node = workflow.add_file_node("read-input", FileOperationKind::Read, INPUT_FILE);
    workflow.set_node_config(file_node, NodeConfig::File {
        operation: FileOperationKind::Read,
        path: INPUT_FILE.to_owned(),
        content: None,
        overwrite: false,
        allowed_roots: vec![ROOT_ALIAS.to_owned()],
    });
    let shell_node = workflow.add_shell_node("echo-to-sentinel", format!("cat > {quoted_sentinel}"));
    let file_content_port = workflow.graph.node(file_node).expect("file node").output_ports[0].id;
    let shell_stdin_port = workflow.graph.node(shell_node).expect("shell node").input_ports[0].id;
    workflow
        .graph
        .add_edge(file_content_port, shell_stdin_port)
        .expect("connect file content -> shell stdin");

    let store = Store::new(lattice::config::store_path(&data_dir)).expect("store opens");
    store.save_workflow(&workflow).expect("workflow saves");

    (dir, config_path, workspace_dir, sentinel_path)
}

#[test]
fn render_config_preserves_agent_runtime_and_process_limits() {
    let resource_lanes = BTreeMap::from([("gpu".to_owned(), 2)]);
    let app_config = lattice::config::AppConfig {
        default_timeout_secs: 45,
        shell: "bash".to_owned(),
        max_parallelism: 3,
        resource_lanes,
        agent_runtime: lattice::agent_node::RuntimeOptions {
            max_output_bytes: 131_072,
            ..lattice::agent_node::RuntimeOptions::default()
        },
        process_limits: lattice::process::core::LimitConfig {
            stdin_max_bytes: 4_096,
            stdout_max_bytes: 8_192,
            stderr_max_bytes: 2_048,
            command_agent_timeout_secs: 120,
            poll_interval_millis: 25,
            teardown_grace_millis: 500,
        },
        ..lattice::config::AppConfig::default()
    };

    let data_dir = Path::new("/tmp/lattice-grant-config-test/data");
    let authority_path = Path::new("/tmp/lattice-grant-config-test/authority.ncl");
    let rendered =
        lattice::engine::effect::standalone::grant::render_config_nickel(&app_config, data_dir, authority_path)
            .expect("config renders");
    let evaluated = lattice::nickel::evaluate_source(&rendered).expect("rendered config evaluates");
    let decoded: lattice::config::AppConfig = serde_json::from_value(evaluated).expect("evaluated config decodes");

    assert_eq!(decoded.data_dir, data_dir);
    assert_eq!(decoded.effect_authority.as_deref(), Some(authority_path));
    assert_eq!(decoded.default_timeout_secs, 45);
    assert_eq!(decoded.shell, "bash");
    assert_eq!(decoded.max_parallelism, 3);
    assert_eq!(decoded.resource_lanes.get("gpu"), Some(&2));
    assert_eq!(decoded.agent_runtime.max_output_bytes, 131_072);
    assert_eq!(decoded.agent_runtime.runtimes, app_config.agent_runtime.runtimes);
    assert_eq!(decoded.process_limits, app_config.process_limits);
}

#[test]
fn authority_grant_admits_and_executes_shell_and_capability_gated_file_read_end_to_end() {
    let (dir, base_config, workspace_dir, sentinel_path) = setup_shell_and_file_workflow();

    // Without effect authority, execution fails closed and executes nothing.
    let denied = run_cli(dir.path(), &base_config, &["run", WORKFLOW_NAME, "--output", "json"]);
    assert!(!denied.status.success(), "run without effect authority must fail closed");
    assert!(!sentinel_path.exists(), "denied shell node must not execute");

    let authority_path = dir.path().join("authority.ncl");
    let granted_config_path = dir.path().join("authorized-config.ncl");
    let root_binding = format!("{ROOT_ALIAS}={}", workspace_dir.display());

    let granted = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--root",
        &root_binding,
        "--ttl",
        "2h",
        "--output",
        authority_path.to_str().expect("UTF-8"),
        "--write-config",
        granted_config_path.to_str().expect("UTF-8"),
    ]);
    assert!(
        granted.status.success(),
        "authority grant should succeed: stderr={}",
        String::from_utf8_lossy(&granted.stderr)
    );
    assert!(authority_path.is_file(), "authority.ncl must be written");
    assert!(granted_config_path.is_file(), "authorized-config.ncl must be written");

    // Verify generated Nickel profile evaluates cleanly back to a typed Profile.
    let evaluated = lattice::nickel::evaluate_file(&authority_path).expect("generated authority.ncl evaluates");
    let profile: Profile = serde_json::from_value(evaluated).expect("authority.ncl decodes as Profile");
    assert_eq!(profile.grants.len(), 2);
    assert_eq!(profile.roots.get(ROOT_ALIAS), Some(&std::fs::canonicalize(&workspace_dir).expect("canonical")));

    // Execute using the generated config and verify BOTH shell and file nodes succeeded.
    let run_out = run_cli(dir.path(), &granted_config_path, &["run", WORKFLOW_NAME, "--output", "json"]);
    assert!(
        run_out.status.success(),
        "authorized run must succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&run_out.stdout).expect("run summary JSON");
    assert_eq!(summary["status"], "succeeded");
    assert_eq!(summary["completed"], 2);
    assert_eq!(std::fs::read_to_string(&sentinel_path).expect("sentinel written"), INPUT_CONTENT);
}

#[test]
fn authority_grant_emits_json_to_stdout_and_json_file_modes() {
    let (dir, base_config, workspace_dir, _) = setup_shell_and_file_workflow();
    let root_binding = format!("{ROOT_ALIAS}={}", workspace_dir.display());

    // Omitting --output prints valid Profile JSON to stdout.
    let stdout_out = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--root",
        &root_binding,
        "--ttl",
        "3600",
    ]);
    assert!(
        stdout_out.status.success(),
        "stdout JSON grant failed: {}",
        String::from_utf8_lossy(&stdout_out.stderr)
    );
    let profile: Profile = serde_json::from_slice(&stdout_out.stdout).expect("stdout must be valid Profile JSON");
    assert_eq!(profile.grants.len(), 2);
    assert_eq!(profile.roots.get(ROOT_ALIAS), Some(&std::fs::canonicalize(&workspace_dir).expect("canonical")));

    // Passing --output with .json writes valid Profile JSON to disk.
    let json_path = dir.path().join("profile.json");
    let file_out = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--root",
        &root_binding,
        "--ttl",
        "30m",
        "--output",
        json_path.to_str().expect("UTF-8"),
    ]);
    assert!(file_out.status.success(), "JSON file grant failed: {}", String::from_utf8_lossy(&file_out.stderr));
    let from_disk: Profile = serde_json::from_str(&std::fs::read_to_string(&json_path).expect("read json"))
        .expect("disk profile JSON decodes");
    assert_eq!(from_disk.workflow_revision, profile.workflow_revision);
    assert_eq!(from_disk.machine_identity, profile.machine_identity);
}

#[test]
fn authority_grant_fails_closed_when_required_allowed_root_is_omitted() {
    let (dir, base_config, _, _) = setup_shell_and_file_workflow();
    let output_path = dir.path().join("should-not-exist.ncl");

    let output = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--output",
        output_path.to_str().expect("UTF-8"),
    ]);
    assert!(!output.status.success(), "grant missing required file root must fail closed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(ROOT_ALIAS), "error must name missing root `{ROOT_ALIAS}`: {stderr}");
    assert!(!output_path.exists(), "failed grant must not write partial output");
}

#[test]
fn authority_grant_fails_closed_on_invalid_ttl_and_root_bindings() {
    let (dir, base_config, workspace_dir, _) = setup_shell_and_file_workflow();
    let valid_root = format!("{ROOT_ALIAS}={}", workspace_dir.display());
    let missing_dir = dir.path().join("does-not-exist");
    let regular_file = dir.path().join("not-a-dir.txt");
    std::fs::write(&regular_file, "file").expect("regular file writes");

    for bad_ttl in ["0", "0s", "0h", "-5m", "not-a-duration", "1.5h"] {
        let out = run_cli(dir.path(), &base_config, &[
            "authority",
            "grant",
            WORKFLOW_NAME,
            "--root",
            &valid_root,
            "--ttl",
            bad_ttl,
        ]);
        assert!(!out.status.success(), "TTL `{bad_ttl}` must fail closed");
    }

    let traversal_root = format!("{ROOT_ALIAS}={}/../workspace", workspace_dir.display());
    let missing_root = format!("{ROOT_ALIAS}={}", missing_dir.display());
    let file_root = format!("{ROOT_ALIAS}={}", regular_file.display());
    for bad_root in [
        format!("{ROOT_ALIAS}=relative/path"),
        "missing-equals".to_owned(),
        format!("={}", workspace_dir.display()),
        format!("bad/name={}", workspace_dir.display()),
        traversal_root,
        missing_root,
        file_root,
    ] {
        let out = run_cli(dir.path(), &base_config, &["authority", "grant", WORKFLOW_NAME, "--root", &bad_root]);
        assert!(!out.status.success(), "root `{bad_root}` must fail closed");
    }

    // Duplicate --root binding fails closed.
    let dup_out = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--root",
        &valid_root,
        "--root",
        &valid_root,
    ]);
    assert!(!dup_out.status.success(), "duplicate --root must fail closed");

    // --write-config without --output or with non-.ncl --output fails closed.
    let cfg_path = dir.path().join("bad-config.ncl");
    let no_out = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--root",
        &valid_root,
        "--write-config",
        cfg_path.to_str().expect("UTF-8"),
    ]);
    assert!(!no_out.status.success(), "--write-config without --output must fail closed");

    let json_out_path = dir.path().join("bad-for-config.json");
    let non_ncl = run_cli(dir.path(), &base_config, &[
        "authority",
        "grant",
        WORKFLOW_NAME,
        "--root",
        &valid_root,
        "--output",
        json_out_path.to_str().expect("UTF-8"),
        "--write-config",
        cfg_path.to_str().expect("UTF-8"),
    ]);
    assert!(!non_ncl.status.success(), "--write-config with non-.ncl --output must fail closed");
    assert!(!json_out_path.exists(), "must fail before writing profile");
    assert!(!cfg_path.exists(), "must fail before writing config");
}

#[test]
fn authority_grant_does_not_create_missing_data_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing_data = dir.path().join("missing-data");
    let config_path = dir.path().join("config.ncl");
    write_base_config(&config_path, &missing_data);

    let out = run_cli(dir.path(), &config_path, &["authority", "grant", "missing-workflow"]);
    assert!(!out.status.success(), "missing workflow must fail");
    assert!(!missing_data.exists(), "authority grant must remain read-only against the store");
}

#[test]
fn authority_grant_with_template_inputs_authorizes_only_bound_revision() {
    let fixture = run_inputs_fixture::Fixture::new();
    let authority_path = fixture.dir.path().join("bound-authority.ncl");
    let authorized_config = fixture.dir.path().join("bound-config.ncl");

    let granted = fixture.cli(&[
        "authority",
        "grant",
        run_inputs_fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        "count=2",
        "--ttl",
        "1h",
        "--output",
        authority_path.to_str().expect("UTF-8"),
        "--write-config",
        authorized_config.to_str().expect("UTF-8"),
    ]);
    assert!(
        granted.status.success(),
        "parameterized authority grant must succeed: {}",
        String::from_utf8_lossy(&granted.stderr)
    );

    // Running with the exact granted inputs succeeds.
    let ran = run_cli(fixture.dir.path(), &authorized_config, &[
        "run",
        run_inputs_fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        "count=2",
        "--output",
        "json",
    ]);
    assert!(
        ran.status.success(),
        "bound run with matching inputs must succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(fixture.marker.exists(), "authorized bound run must execute its node");

    // Running with different inputs fails closed because workflow_revision differs.
    let wrong_inputs = run_cli(fixture.dir.path(), &authorized_config, &[
        "run",
        run_inputs_fixture::BUNDLE,
        "--input",
        "format=json",
        "--input",
        "count=3",
        "--output",
        "json",
    ]);
    assert!(!wrong_inputs.status.success(), "bound profile must reject different input values");
}
