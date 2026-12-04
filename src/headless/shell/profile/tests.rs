//! Headless AppConfig runs must enforce non-zero shell exit failure under standalone authority.

const EXPIRY_UNIX_MS: u64 = 4_102_444_800_000;

fn write_standalone_authority_profile(
    workflow: &crate::engine::workflow::Workflow,
    root: &std::path::Path,
) -> std::path::PathBuf {
    let inspection =
        crate::engine::effect::standalone::inspect_workflow(workflow).expect("workflow authority inspects");
    let profile = crate::engine::effect::standalone::core::Profile {
        schema: inspection.schema,
        workflow_revision: inspection.workflow_revision,
        machine_identity: inspection.machine_identity,
        policy_ref: inspection.policy_ref,
        expires_at_unix_ms: EXPIRY_UNIX_MS,
        grants: inspection.grants,
        roots: std::collections::BTreeMap::new(),
    };
    let json_path = root.join("authority.json");
    let ncl_path = root.join("authority.ncl");
    std::fs::write(&json_path, serde_json::to_vec(&profile).expect("authority profile serializes"))
        .expect("authority json writes");
    std::fs::write(&ncl_path, "import \"authority.json\"\n").expect("authority nickel source writes");
    ncl_path
}

fn app_config_with_standalone_authority(
    data_dir: std::path::PathBuf,
    authority_path: std::path::PathBuf,
) -> crate::config::AppConfig {
    crate::config::AppConfig {
        data_dir,
        effect_authority: Some(authority_path),
        ..crate::config::AppConfig::default()
    }
}

// r[verify lattice.workflow_interchange.shell_success]
// r[verify lattice.workflow_interchange.shell_success.scenario.nonzero]
#[tokio::test]
async fn saved_workflow_with_standalone_authority_fails_closed_on_nonzero_shell_exit() {
    let temp_dir = tempfile::tempdir().expect("tempdir creates");
    let data_dir = temp_dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir creates");

    let mut workflow = crate::engine::workflow::Workflow::new(
        "standalone-shell-nonzero",
        crate::engine::workflow::WorkflowTimestamp::epoch(),
    );
    workflow.add_shell_node("fail-step", "exit 7");

    let authority_path = write_standalone_authority_profile(&workflow, temp_dir.path());
    let app_config = app_config_with_standalone_authority(data_dir.clone(), authority_path);

    let store = crate::store::Store::new(crate::config::store_path(&data_dir)).expect("store opens");
    store.save_workflow(&workflow).expect("workflow saves");

    let run_id = crate::engine::executor::RunId(1);
    let summary = super::run_saved_workflow_with_app_config(&store, &workflow.meta.name, run_id, &app_config)
        .await
        .expect("saved workflow run completes with summary");

    assert_eq!(summary.status, crate::headless::HeadlessRunStatus::Failed);
    assert_eq!(summary.completed, 0);
    assert_eq!(summary.failures, 1);
    assert_eq!(
        crate::headless::process_result_for_summary(&summary),
        crate::headless::HeadlessProcessResult::Failure
    );

    let details = store.load_run_details(run_id).expect("details load").expect("details exist");
    assert_eq!(details.nodes.len(), 1);
    assert_eq!(details.nodes[0].status, crate::store::RunNodeDetailStatus::Failed);
    assert_eq!(details.nodes[0].error.as_deref(), Some("shell command exited with status 7"));
}

// r[verify lattice.workflow_interchange.shell_success.scenario.zero]
#[tokio::test]
async fn saved_workflow_with_standalone_authority_succeeds_on_zero_shell_exit() {
    let temp_dir = tempfile::tempdir().expect("tempdir creates");
    let data_dir = temp_dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir creates");

    let mut workflow = crate::engine::workflow::Workflow::new(
        "standalone-shell-zero",
        crate::engine::workflow::WorkflowTimestamp::epoch(),
    );
    workflow.add_shell_node("ok-step", "printf ok");

    let authority_path = write_standalone_authority_profile(&workflow, temp_dir.path());
    let app_config = app_config_with_standalone_authority(data_dir.clone(), authority_path);

    let store = crate::store::Store::new(crate::config::store_path(&data_dir)).expect("store opens");
    store.save_workflow(&workflow).expect("workflow saves");

    let run_id = crate::engine::executor::RunId(1);
    let summary = super::run_saved_workflow_with_app_config(&store, &workflow.meta.name, run_id, &app_config)
        .await
        .expect("saved workflow run succeeds");

    assert_eq!(summary.status, crate::headless::HeadlessRunStatus::Succeeded);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.failures, 0);
    assert_eq!(
        crate::headless::process_result_for_summary(&summary),
        crate::headless::HeadlessProcessResult::Success
    );
}
