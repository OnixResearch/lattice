use std::fs;
use std::path::Path;
use std::process::Command;

fn lattice_bin() -> &'static str {
    env!("CARGO_BIN_EXE_lattice")
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Lattice Test")
        .env("GIT_AUTHOR_EMAIL", "lattice@example.com")
        .env("GIT_COMMITTER_NAME", "Lattice Test")
        .env("GIT_COMMITTER_EMAIL", "lattice@example.com")
        .status()
        .expect("git invocation");
    assert!(status.success(), "git {:?} failed", args);
}

const VALID_WORKFLOW: &str = r#"{
  meta = {
    name = "demo-pre-commit",
    description = "Valid workflow",
    created = "2026-12-27T00:00:00Z",
    modified = "2026-12-27T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "step-1",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        { id = 11, label = "stdout", type_tag = "string" },
        { id = 12, label = "stderr", type_tag = "string" },
        { id = 13, label = "exit", type_tag = "exitcode" },
      ],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "echo ok",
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
      timeout_secs = 30,
      pipe_stdin = false,
    },
  ],
}
"#;

#[test]
fn pre_commit_validates_staged_blob_ignores_dirty_worktree_and_blocks_broken_staged_workflow() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let wf_dir = repo.join("workflows");
    fs::create_dir_all(&wf_dir).expect("mkdir workflows");
    let wf_path = wf_dir.join("demo.ncl");

    // 1. Stage a valid workflow, then corrupt the working tree without staging.
    fs::write(&wf_path, VALID_WORKFLOW).expect("write valid");
    git(repo, &["add", "workflows/demo.ncl"]);
    fs::write(&wf_path, "{ broken syntax = [").expect("corrupt working tree");

    let clean_out = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run lattice pre-commit clean");
    assert!(
        clean_out.status.success(),
        "valid staged blob must pass despite dirty worktree: stdout={} stderr={}",
        String::from_utf8_lossy(&clean_out.stdout),
        String::from_utf8_lossy(&clean_out.stderr),
    );
    let clean_json: serde_json::Value = serde_json::from_slice(&clean_out.stdout).expect("valid json");
    assert_eq!(clean_json["status"], "pass");
    assert_eq!(clean_json["files_checked"], 1);
    assert_eq!(clean_json["failed_count"], 0);

    // 2. Stage the broken workflow -> must fail closed.
    git(repo, &["add", "workflows/demo.ncl"]);
    let broken_out = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run lattice pre-commit broken");
    assert!(
        !broken_out.status.success(),
        "broken staged workflow must block commit: stdout={} stderr={}",
        String::from_utf8_lossy(&broken_out.stdout),
        String::from_utf8_lossy(&broken_out.stderr),
    );
    let broken_json: serde_json::Value = serde_json::from_slice(&broken_out.stdout).expect("valid json");
    assert_eq!(broken_json["status"], "fail");
    assert_eq!(broken_json["failed_count"], 1);
}

#[test]
fn pre_commit_fans_out_when_staged_helper_module_breaks_sibling_workflow() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let wf_dir = repo.join("workflows");
    fs::create_dir_all(&wf_dir).expect("mkdir workflows");
    fs::write(wf_dir.join("shared.ncl"), "{ cmd = \"echo ok\" }\n").expect("write shared");
    fs::write(
        wf_dir.join("uses_shared.ncl"),
        format!(
            "let s = import \"./shared.ncl\" in\n{}",
            VALID_WORKFLOW.replace("\"echo ok\"", "s.cmd")
        ),
    )
    .expect("write consumer");
    git(repo, &["add", "workflows/shared.ncl", "workflows/uses_shared.ncl"]);
    let initial_ok = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run lattice pre-commit initial valid");
    assert!(
        initial_ok.status.success(),
        "initial valid shared.ncl + uses_shared.ncl must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&initial_ok.stdout),
        String::from_utf8_lossy(&initial_ok.stderr),
    );
    git(repo, &["commit", "-q", "-m", "initial"]);

    // Stage ONLY a broken change to shared.ncl (shell-injection command or missing field).
    fs::write(wf_dir.join("shared.ncl"), "{ wrong_field = 123 }\n").expect("break shared");
    git(repo, &["add", "workflows/shared.ncl"]);

    let out = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run lattice pre-commit helper fanout");
    assert!(
        !out.status.success(),
        "staging broken shared.ncl must fail dependent workflow via fanout: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(parsed["status"], "fail");
    assert_eq!(parsed["failed_count"], 1);
}

#[test]
fn pre_commit_install_honors_core_hooks_path_and_is_idempotent() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);
    git(repo, &["config", "core.hooksPath", ".githooks"]);

    let hooks_dir = repo.join(".githooks");
    fs::create_dir_all(&hooks_dir).expect("mkdir .githooks");
    let hook_file = hooks_dir.join("pre-commit");
    fs::write(
        &hook_file,
        "#!/bin/sh\nset -eu\n\n# BEGIN VEIN-PRE-COMMIT-HOOK\nif command -v vein >/dev/null 2>&1; then\n  vein pre-commit || exit $?\nfi\n# END VEIN-PRE-COMMIT-HOOK\n\nif [ -x ./xtask ]; then\n  exec ./xtask pre-commit\nfi\n",
    )
    .expect("seed hook");

    for _ in 0..2 {
        let out = Command::new(lattice_bin())
            .args(["pre-commit", "--repo"])
            .arg(repo)
            .args(["--install", "--json"])
            .output()
            .expect("run lattice pre-commit --install");
        assert!(out.status.success(), "install failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    let content = fs::read_to_string(&hook_file).expect("read hook");
    assert_eq!(content.matches("# BEGIN LATTICE-PRE-COMMIT-HOOK").count(), 1);
    assert!(!content.contains("/home/"), "hook must be portable:\n{content}");
    let vein_pos = content.find("# BEGIN VEIN-PRE-COMMIT-HOOK").unwrap();
    let lattice_pos = content.find("# BEGIN LATTICE-PRE-COMMIT-HOOK").unwrap();
    let exec_pos = content.find("if [ -x ./xtask ]").unwrap();
    assert!(vein_pos < lattice_pos && lattice_pos < exec_pos, "{content}");
}

const ROUTED_PRE_COMMIT_WORKFLOW: &str = r#"{
  meta = {
    name = "repo-pre-commit",
    description = "Diff-routed pre-commit workflow test",
    created = "2026-12-27T00:00:00Z",
    modified = "2026-12-27T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "classify-staged",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        { id = 11, label = "stdout", type_tag = "string" },
        { id = 12, label = "stderr", type_tag = "string" },
        { id = 13, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 2,
      label = "route-rs",
      x = 120,
      y = 0,
      input_ports = [
        { id = 20, label = "value", type_tag = "string" },
      ],
      output_ports = [
        { id = 21, label = "check_rs", type_tag = "string" },
        { id = 22, label = "skip_rs", type_tag = "string" },
      ],
    },
    {
      id = 3,
      label = "check-rs",
      x = 240,
      y = 0,
      input_ports = [
        { id = 30, label = "stdin", type_tag = "string" },
      ],
      output_ports = [
        { id = 31, label = "stdout", type_tag = "string" },
        { id = 32, label = "stderr", type_tag = "string" },
        { id = 33, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 4,
      label = "skip-rs",
      x = 240,
      y = 80,
      input_ports = [
        { id = 40, label = "stdin", type_tag = "string" },
      ],
      output_ports = [
        { id = 41, label = "stdout", type_tag = "string" },
        { id = 42, label = "stderr", type_tag = "string" },
        { id = 43, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 5,
      label = "merge-settled",
      x = 360,
      y = 0,
      input_ports = [
        { id = 50, label = "rs_checked", type_tag = "string" },
        { id = 51, label = "rs_skipped", type_tag = "string" },
      ],
      output_ports = [
        { id = 52, label = "merged", type_tag = "string" },
      ],
    },
  ],
  edges = [
    { source = 11, target = 20 },
    { source = 21, target = 30 },
    { source = 22, target = 40 },
    { source = 31, target = 50 },
    { source = 41, target = 51 },
  ],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "if git diff --cached --name-only | grep -q '\\.rs$'; then echo '{\"has_rs\":true}'; else echo '{\"has_rs\":false}'; fi",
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
      timeout_secs = 30,
      pipe_stdin = false,
    },
    {
      node_id = 2,
      kind = "condition",
      command = "",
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
      timeout_secs = 0,
      pipe_stdin = false,
      condition_branches = [
        { label = "check_rs", predicate = "json_eq:/has_rs=true" },
        { label = "skip_rs", predicate = "json_eq:/has_rs=false" },
      ],
    },
    {
      node_id = 3,
      kind = "shell",
      command = "if git show :src/lib.rs | grep -q 'FORBIDDEN_TOKEN'; then echo 'forbidden token' >&2; exit 1; fi; echo rs-ok",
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
      timeout_secs = 30,
      pipe_stdin = false,
    },
    {
      node_id = 4,
      kind = "shell",
      command = "echo rs-skipped",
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
      timeout_secs = 30,
      pipe_stdin = false,
    },
    {
      node_id = 5,
      kind = "merge",
      command = "",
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
      timeout_secs = 0,
      pipe_stdin = false,
      merge_policy = "settled",
      merge_required_inputs = ["rs_checked", "rs_skipped"],
    },
  ],
}
"#;

#[test]
fn pre_commit_auto_runs_declarative_workflow_caches_identical_staged_tree_and_blocks_failures() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    fs::write(repo.join("workflows/pre-commit.ncl"), ROUTED_PRE_COMMIT_WORKFLOW).expect("write workflow");
    fs::write(repo.join("src/lib.rs"), "pub fn ok() -> u32 { 1 }\n").expect("write clean rs");
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);

    // 1. First run: executes classify-staged -> route-rs -> check-rs -> merge-settled (skip-rs skipped).
    let run1 = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run1");
    assert!(
        run1.status.success(),
        "run1 must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr),
    );
    let r1: serde_json::Value = serde_json::from_slice(&run1.stdout).expect("json1");
    assert_eq!(r1["status"], "pass");
    assert_eq!(r1["workflow_run"]["succeeded"], true);
    assert_eq!(r1["workflow_run"]["nodes_skipped"], 1);
    assert_eq!(r1["workflow_run"]["cache_hits"], 0);

    // 2. Second run on identical staged tree: content-addressed cache hits cleanly.
    let run2 = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run2");
    assert!(run2.status.success(), "run2 must pass");
    let r2: serde_json::Value = serde_json::from_slice(&run2.stdout).expect("json2");
    assert!(
        r2["workflow_run"]["cache_hits"].as_u64().unwrap_or(0) >= 1,
        "expected content-addressed cache hit on identical staged tree, got {r2}"
    );

    // 3. Stage a forbidden token -> LATTICE_STAGED_KEY invalidates cache and check-rs fails closed.
    fs::write(repo.join("src/lib.rs"), "pub fn bad() { /* FORBIDDEN_TOKEN */ }\n").expect("write bad rs");
    git(repo, &["add", "src/lib.rs"]);
    let run3 = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run3");
    assert!(
        !run3.status.success(),
        "run3 with FORBIDDEN_TOKEN must fail closed: stdout={} stderr={}",
        String::from_utf8_lossy(&run3.stdout),
        String::from_utf8_lossy(&run3.stderr),
    );
    let r3: serde_json::Value = serde_json::from_slice(&run3.stdout).expect("json3");
    assert_eq!(r3["status"], "fail");
    assert_eq!(r3["workflow_run"]["succeeded"], false);
    assert_eq!(r3["workflow_run"]["failed_nodes"][0]["label"], "check-rs");

    // 4. Recursion guard: when LATTICE_PRE_COMMIT_ACTIVE=1, workflow execution is skipped cleanly.
    let run4 = Command::new(lattice_bin())
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .env("LATTICE_PRE_COMMIT_ACTIVE", "1")
        .output()
        .expect("run4");
    assert!(run4.status.success(), "recursion guard must skip workflow execution");
    let r4: serde_json::Value = serde_json::from_slice(&run4.stdout).expect("json4");
    assert!(r4.get("workflow_run").is_none(), "expected no workflow_run under recursion guard: {r4}");
}
