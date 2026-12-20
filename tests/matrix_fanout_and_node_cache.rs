use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use lattice::control_flow::MergePolicy;
use lattice::engine::executor::Executor;
use lattice::engine::executor::NodeStatus;
use lattice::engine::executor::node_execution_cache_key;
use lattice::engine::workflow::NodeConfig;
use lattice::headless::summarize_run;
use lattice::node_result_cache::ContentCacheError;
use lattice::node_result_cache::ContentCacheExecutionRequest;
use lattice::node_result_cache::ContentCacheKeyInput;
use lattice::node_result_cache::DiskContentCache;
use lattice::node_result_cache::NodeExecutionOutput;
use lattice::node_result_cache::compute_content_cache_key;
use lattice::node_result_cache::shell_outputs_from_cached;
use lattice::orchestration::workflow_revision;
use lattice::workflow_format::WorkflowFormatError;
use lattice::workflow_format::load_workflow_nickel_file;
use lattice::workflow_validation::has_fatal_diagnostics;
use lattice::workflow_validation::validate_workflow;

fn matrix_workflow_nickel(items_nickel: &str) -> String {
    format!(
        r#"{{
  meta = {{
    name = "fleet-convergence-matrix",
    description = "Multi-repo matrix fan-out with Merge(All) barrier",
    created = "2026-12-20T00:00:00Z",
    modified = "2026-12-20T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "prepare-fleet",
      x = 0,
      y = 0,
      input_ports = [{{ id = 10, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 11, label = "stdout", type_tag = "string" }},
        {{ id = 12, label = "stderr", type_tag = "string" }},
        {{ id = 13, label = "exit", type_tag = "exitcode" }},
      ],
    }},
    {{
      id = 2,
      label = "mneme-publish",
      x = 900,
      y = 0,
      input_ports = [{{ id = 20, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 21, label = "stdout", type_tag = "string" }},
        {{ id = 22, label = "stderr", type_tag = "string" }},
        {{ id = 23, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 1,
      kind = "shell",
      command = "printf 'fleet-ready'",
      cwd = [],
      env = [],
      secret_env = [],
      http_method = "",
      url = "",
      headers = [],
      body = [],
      file_operation = "",
      file_path = "",
      file_content = [],
      overwrite = false,
      allowed_roots = [],
      timeout_secs = 60,
      pipe_stdin = false,
    }},
    {{
      node_id = 2,
      kind = "shell",
      command = "printf 'published'",
      cwd = [],
      env = [],
      secret_env = [],
      http_method = "",
      url = "",
      headers = [],
      body = [],
      file_operation = "",
      file_path = "",
      file_content = [],
      overwrite = false,
      allowed_roots = [],
      timeout_secs = 60,
      pipe_stdin = false,
    }},
  ],
  matrix_fanouts = [
    {{
      name = "repo-verify",
      items = {items_nickel},
      item_env_var = "VEIN_REPO",
      item_key_env_var = "VEIN_REPO_KEY",
      command = "printf '%s:%s' \"$VEIN_REPO_KEY\" \"$VEIN_REPO\"",
      env = [{{ key = "VEIN_AUTO_APPLY", value = "0" }}],
      timeout_secs = 300,
      pipe_stdin = false,
      cache_policy = "content-addressed",
      upstream_source_port = 11,
      downstream_target_port = 20,
      join_label = "repo-verify-barrier",
    }},
  ],
}}"#
    )
}

#[test]
fn matrix_fanout_expands_deterministically_with_identical_workflow_revision_and_merge_all_barrier() {
    let dir = tempfile::tempdir().expect("tempdir");

    let items_a = r#"[
      { key = "vein", value = "/repos/vein" },
      { key = "lattice", value = "/repos/lattice" },
      { key = "octet", value = "/repos/octet" },
    ]"#;
    let items_reordered = r#"[
      { key = "octet", value = "/repos/octet" },
      { key = "vein", value = "/repos/vein" },
      { key = "lattice", value = "/repos/lattice" },
    ]"#;
    let items_changed = r#"[
      { key = "vein", value = "/repos/vein-v2" },
      { key = "lattice", value = "/repos/lattice" },
      { key = "octet", value = "/repos/octet" },
    ]"#;

    let file_a1 = dir.path().join("fleet-a1.ncl");
    let file_a2 = dir.path().join("fleet-a2.ncl");
    let file_reordered = dir.path().join("fleet-reordered.ncl");
    let file_changed = dir.path().join("fleet-changed.ncl");

    std::fs::write(&file_a1, matrix_workflow_nickel(items_a)).expect("write a1");
    std::fs::write(&file_a2, matrix_workflow_nickel(items_a)).expect("write a2");
    std::fs::write(&file_reordered, matrix_workflow_nickel(items_reordered)).expect("write reordered");
    std::fs::write(&file_changed, matrix_workflow_nickel(items_changed)).expect("write changed");

    let wf_a1 = load_workflow_nickel_file(&file_a1).expect("load a1");
    let wf_a2 = load_workflow_nickel_file(&file_a2).expect("load a2");
    let wf_reordered = load_workflow_nickel_file(&file_reordered).expect("load reordered");
    let wf_changed = load_workflow_nickel_file(&file_changed).expect("load changed");

    assert!(!has_fatal_diagnostics(&validate_workflow(&wf_a1)));
    assert!(!has_fatal_diagnostics(&validate_workflow(&wf_reordered)));
    assert!(!has_fatal_diagnostics(&validate_workflow(&wf_changed)));

    // 2 static nodes + 3 matrix repo nodes + 1 Merge(All) barrier = 6 nodes.
    assert_eq!(wf_a1.graph.node_count(), 6);
    // 3 upstream fan-out edges + 3 join edges + 1 downstream barrier edge = 7 edges.
    assert_eq!(wf_a1.graph.edges().len(), 7);

    // Verify Merge(All) barrier node has sorted required inputs matching every matrix item.
    let merge_configs: Vec<_> = wf_a1
        .configs
        .values()
        .filter_map(|config| match config {
            NodeConfig::Merge(merge) => Some(merge),
            _ => None,
        })
        .collect();
    assert_eq!(merge_configs.len(), 1);
    assert_eq!(merge_configs[0].policy, MergePolicy::All);
    assert_eq!(
        merge_configs[0].required_inputs,
        vec!["lattice".to_string(), "octet".to_string(), "vein".to_string()]
    );

    // Identical inputs (and even reordered items) produce bit-for-bit identical workflow_revision.
    let rev_a1 = workflow_revision(&wf_a1).expect("rev a1");
    let rev_a2 = workflow_revision(&wf_a2).expect("rev a2");
    let rev_reordered = workflow_revision(&wf_reordered).expect("rev reordered");
    let rev_changed = workflow_revision(&wf_changed).expect("rev changed");

    assert_eq!(rev_a1.content_hash, rev_a2.content_hash);
    assert_eq!(rev_a1.content_hash, rev_reordered.content_hash);
    assert_ne!(rev_a1.content_hash, rev_changed.content_hash);
}

#[test]
fn matrix_fanout_rejects_empty_items_and_duplicate_keys_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");

    let empty_file = dir.path().join("empty.ncl");
    std::fs::write(&empty_file, matrix_workflow_nickel("[]")).expect("write empty");
    let err = load_workflow_nickel_file(&empty_file).expect_err("empty items must fail");
    assert!(matches!(err, WorkflowFormatError::InvalidMatrixFanout { .. }));

    let dup_file = dir.path().join("dup.ncl");
    std::fs::write(
        &dup_file,
        matrix_workflow_nickel(
            r#"[
              { key = "vein", value = "/repos/vein-1" },
              { key = "vein", value = "/repos/vein-2" },
            ]"#,
        ),
    )
    .expect("write dup");
    let err = load_workflow_nickel_file(&dup_file).expect_err("duplicate keys must fail");
    assert!(matches!(err, WorkflowFormatError::InvalidMatrixFanout { .. }));
}

#[test]
fn content_addressed_node_cache_hits_replays_artifacts_and_invalidates_on_input_or_tool_change() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cache_dir = temp.path().join("cache");
    let repo_dir = temp.path().join("repo");
    let tool_path = temp.path().join("vein-bin");
    let work_out = temp.path().join("work-out");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    std::fs::create_dir_all(&work_out).expect("mkdir work-out");

    std::fs::write(repo_dir.join("lib.rs"), b"pub fn alpha() -> u32 { 1 }\n").expect("write source");
    std::fs::write(&tool_path, b"fake-vein-binary-v1").expect("write tool");

    let cache = DiskContentCache::new(&cache_dir);
    let repo_digest_v1 = DiskContentCache::hash_tree_blake3(&repo_dir).expect("hash tree v1");
    let tool_digest_v1 = DiskContentCache::hash_file_blake3(&tool_path).expect("hash tool v1");

    let mut inputs = BTreeMap::new();
    inputs.insert("repo:vein".to_string(), repo_digest_v1);
    let mut tools = BTreeMap::new();
    tools.insert("vein".to_string(), tool_digest_v1);
    let mut env = BTreeMap::new();
    env.insert("VEIN_AUTO_APPLY".to_string(), "0".to_string());

    let declared_artifacts = vec!["report.json".to_string()];
    let script = "vein --fix-all-drift --json > report.json";
    let executions = AtomicUsize::new(0);

    // 1. Cold run: executes node, writes artifact, records cache_hit == false.
    let request = ContentCacheExecutionRequest {
        node_id: 42,
        enabled: true,
        cache_nonzero_exit: false,
        key_input: ContentCacheKeyInput {
            node_script: script,
            declared_input_hashes: &inputs,
            tool_digests: &tools,
            env: &env,
        },
        artifact_root: Some(&work_out),
        declared_output_artifacts: &declared_artifacts,
    };

    let (first_output, first_receipt) = cache
        .execute_or_replay(&request, || {
            executions.fetch_add(1, Ordering::SeqCst);
            std::fs::write(work_out.join("report.json"), b"{\"drift\":0}\n").expect("write artifact");
            Ok(NodeExecutionOutput {
                exit_code: 0,
                stdout: "vein_drift_fix=report.json\n".to_string(),
                stderr: String::new(),
            })
        })
        .expect("cold run");
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(!first_receipt.cache_hit);
    assert_eq!(first_output.exit_code, 0);
    assert_eq!(first_receipt.artifact_digests.len(), 1);

    // Delete the artifact on disk to prove cache replay actually restores it!
    std::fs::remove_file(work_out.join("report.json")).expect("remove artifact");
    assert!(!work_out.join("report.json").exists());

    // 2. Warm run with identical inputs: MUST hit cache, skip execution, replay artifact, record cache_hit == true.
    let (second_output, second_receipt) = cache
        .execute_or_replay(&request, || {
            panic!("executor must not run on content-addressed cache hit");
        })
        .expect("warm run");
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(second_receipt.cache_hit);
    assert_eq!(second_output.stdout, first_output.stdout);
    assert_eq!(second_output.exit_code, 0);
    assert_eq!(
        std::fs::read_to_string(work_out.join("report.json")).expect("replayed artifact"),
        "{\"drift\":0}\n"
    );

    // 3. Modify source file in repo -> input tree digest changes -> MUST invalidate immediately!
    std::fs::write(repo_dir.join("lib.rs"), b"pub fn alpha() -> u32 { 2 }\n").expect("mutate source");
    let repo_digest_v2 = DiskContentCache::hash_tree_blake3(&repo_dir).expect("hash tree v2");
    let mut inputs_v2 = BTreeMap::new();
    inputs_v2.insert("repo:vein".to_string(), repo_digest_v2);
    let request_source_changed = ContentCacheExecutionRequest {
        node_id: 42,
        enabled: true,
        cache_nonzero_exit: false,
        key_input: ContentCacheKeyInput {
            node_script: script,
            declared_input_hashes: &inputs_v2,
            tool_digests: &tools,
            env: &env,
        },
        artifact_root: Some(&work_out),
        declared_output_artifacts: &declared_artifacts,
    };
    let (_, source_changed_receipt) = cache
        .execute_or_replay(&request_source_changed, || {
            executions.fetch_add(1, Ordering::SeqCst);
            std::fs::write(work_out.join("report.json"), b"{\"drift\":1}\n").expect("write v2 artifact");
            Ok(NodeExecutionOutput {
                exit_code: 0,
                stdout: "vein_drift_fix=report.json:v2\n".to_string(),
                stderr: String::new(),
            })
        })
        .expect("source changed run");
    assert_eq!(executions.load(Ordering::SeqCst), 2);
    assert!(!source_changed_receipt.cache_hit);
    assert_ne!(source_changed_receipt.cache_key, first_receipt.cache_key);

    // 4. Modify pinned tool binary -> tool digest changes -> MUST invalidate immediately!
    std::fs::write(&tool_path, b"fake-vein-binary-v2").expect("mutate tool");
    let tool_digest_v2 = DiskContentCache::hash_file_blake3(&tool_path).expect("hash tool v2");
    let mut tools_v2 = BTreeMap::new();
    tools_v2.insert("vein".to_string(), tool_digest_v2);
    let request_tool_changed = ContentCacheExecutionRequest {
        node_id: 42,
        enabled: true,
        cache_nonzero_exit: false,
        key_input: ContentCacheKeyInput {
            node_script: script,
            declared_input_hashes: &inputs_v2,
            tool_digests: &tools_v2,
            env: &env,
        },
        artifact_root: Some(&work_out),
        declared_output_artifacts: &declared_artifacts,
    };
    let (_, tool_changed_receipt) = cache
        .execute_or_replay(&request_tool_changed, || {
            executions.fetch_add(1, Ordering::SeqCst);
            std::fs::write(work_out.join("report.json"), b"{\"drift\":0,\"tool\":2}\n").expect("write tool v2");
            Ok(NodeExecutionOutput {
                exit_code: 0,
                stdout: "vein_drift_fix=report.json:tool-v2\n".to_string(),
                stderr: String::new(),
            })
        })
        .expect("tool changed run");
    assert_eq!(executions.load(Ordering::SeqCst), 3);
    assert!(!tool_changed_receipt.cache_hit);
    assert_ne!(tool_changed_receipt.cache_key, source_changed_receipt.cache_key);

    // 5. Modify env var -> MUST invalidate immediately!
    let mut env_v2 = env.clone();
    env_v2.insert("VEIN_AUTO_APPLY".to_string(), "1".to_string());
    let key_env_v1 = compute_content_cache_key(&request_tool_changed.key_input).expect("key env v1");
    let key_env_v2 = compute_content_cache_key(&ContentCacheKeyInput {
        node_script: script,
        declared_input_hashes: &inputs_v2,
        tool_digests: &tools_v2,
        env: &env_v2,
    })
    .expect("key env v2");
    assert_ne!(key_env_v1, key_env_v2);

    // 6. Opt-in disabled: never hits cache even for identical keys.
    let disabled_request = ContentCacheExecutionRequest {
        enabled: false,
        ..request
    };
    let (_, disabled_receipt) = cache
        .execute_or_replay(&disabled_request, || {
            executions.fetch_add(1, Ordering::SeqCst);
            std::fs::write(work_out.join("report.json"), b"{\"drift\":0}\n").expect("write disabled");
            Ok(NodeExecutionOutput {
                exit_code: 0,
                stdout: "fresh\n".to_string(),
                stderr: String::new(),
            })
        })
        .expect("disabled run");
    assert_eq!(executions.load(Ordering::SeqCst), 4);
    assert!(!disabled_receipt.cache_hit);
}

#[test]
fn content_cache_rejects_tampered_entries_and_invalid_digests_fail_closed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cache = DiskContentCache::new(temp.path().join("cache"));

    // Invalid digest fails closed.
    let mut bad_inputs = BTreeMap::new();
    bad_inputs.insert("repo".to_string(), "not-a-blake3-digest".to_string());
    let err = compute_content_cache_key(&ContentCacheKeyInput {
        node_script: "true",
        declared_input_hashes: &bad_inputs,
        tool_digests: &BTreeMap::new(),
        env: &BTreeMap::new(),
    })
    .expect_err("invalid digest must fail closed");
    assert!(matches!(err, ContentCacheError::InvalidDigest { .. }));

    // Tampered on-disk entry fails closed.
    let mut good_inputs = BTreeMap::new();
    good_inputs.insert(
        "repo".to_string(),
        format!("b3:{}", blake3::hash(b"clean-tree").to_hex()),
    );
    let key_input = ContentCacheKeyInput {
        node_script: "echo ok",
        declared_input_hashes: &good_inputs,
        tool_digests: &BTreeMap::new(),
        env: &BTreeMap::new(),
    };
    let req = ContentCacheExecutionRequest {
        node_id: 7,
        enabled: true,
        cache_nonzero_exit: false,
        key_input: key_input.clone(),
        artifact_root: None,
        declared_output_artifacts: &[],
    };
    let (entry, _) = cache
        .execute_or_replay(&req, || {
            Ok(NodeExecutionOutput {
                exit_code: 0,
                stdout: "ok\n".to_string(),
                stderr: String::new(),
            })
        })
        .expect("store clean entry");

    let key = compute_content_cache_key(&key_input).expect("key");
    let entry_path = cache.root().join(format!("{}.json", key.hex_digest()));
    let mut tampered_value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entry_path).expect("read entry")).expect("parse json");
    tampered_value["stdout"] = serde_json::Value::String(format!("tampered:{}", entry.stdout));
    std::fs::write(
        &entry_path,
        serde_json::to_vec_pretty(&tampered_value).expect("serialize tampered"),
    )
    .expect("write tampered entry");

    let tamper_err = cache.lookup(&key).expect_err("tampered entry must fail closed");
    assert!(matches!(tamper_err, ContentCacheError::TamperedEntry { .. }));
}

#[tokio::test]
async fn cached_node_outputs_replay_through_executor_with_cache_hit_telemetry() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cache = DiskContentCache::new(temp.path().join("cache"));

    let mut workflow = lattice::engine::Workflow::new(
        "cached-shell-replay",
        lattice::engine::workflow::WorkflowTimestamp::epoch(),
    );
    let node_id = workflow.add_shell_node("verify-repo", "printf 'should-not-run'");

    let mut inputs = BTreeMap::new();
    inputs.insert(
        "repo:vein".to_string(),
        format!("b3:{}", blake3::hash(b"tree-v1").to_hex()),
    );
    let req = ContentCacheExecutionRequest {
        node_id: node_id.0,
        enabled: true,
        cache_nonzero_exit: false,
        key_input: ContentCacheKeyInput {
            node_script: "printf 'should-not-run'",
            declared_input_hashes: &inputs,
            tool_digests: &BTreeMap::new(),
            env: &BTreeMap::new(),
        },
        artifact_root: None,
        declared_output_artifacts: &[],
    };

    let (cached_output, _) = cache
        .execute_or_replay(&req, || {
            Ok(NodeExecutionOutput {
                exit_code: 0,
                stdout: "replayed-from-content-cache".to_string(),
                stderr: String::new(),
            })
        })
        .expect("populate cache");

    let node = workflow.graph.node(node_id).expect("node");
    let config = workflow.node_config(node_id).expect("config");
    let exec_key = node_execution_cache_key(node_id, config, &HashMap::new());
    let replayed_ports = shell_outputs_from_cached(node, &cached_output).expect("map ports");

    let mut executor_cache = HashMap::new();
    executor_cache.insert(exec_key, replayed_ports);

    let mut executor = Executor::new();
    let (run_id, results) = executor.run(&workflow, &executor_cache).await;
    let summary = summarize_run(run_id, &workflow, &results);

    assert_eq!(summary.cache_hits, 1);
    assert_eq!(summary.failures, 0);
    assert!(matches!(
        results[0].status,
        NodeStatus::Completed { cached: true, .. }
    ));
}

#[tokio::test]
async fn expanded_matrix_fanout_executes_parallel_branches_through_merge_all_barrier() {
    let dir = tempfile::tempdir().expect("tempdir");
    let wf_path = dir.path().join("matrix-exec.ncl");
    std::fs::write(
        &wf_path,
        matrix_workflow_nickel(
            r#"[
              { key = "vein", value = "/repos/vein" },
              { key = "lattice", value = "/repos/lattice" },
              { key = "octet", value = "/repos/octet" },
            ]"#,
        ),
    )
    .expect("write workflow");

    let workflow = load_workflow_nickel_file(&wf_path).expect("load matrix workflow");
    assert!(!has_fatal_diagnostics(&validate_workflow(&workflow)));

    let mut executor = Executor::new();
    let (run_id, results) = executor.run(&workflow, &HashMap::new()).await;
    let summary = summarize_run(run_id, &workflow, &results);

    assert_eq!(summary.node_count, 6);
    assert_eq!(summary.completed, 6);
    assert_eq!(summary.failures, 0);
}
