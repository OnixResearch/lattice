use std::fs;
use std::path::Path;
use std::process::Command;

fn lattice_bin() -> &'static str {
    env!("CARGO_BIN_EXE_lattice")
}

fn strip_inherited_git_env(cmd: &mut Command) {
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_PREFIX",
        "GIT_SUPER_PREFIX",
    ] {
        cmd.env_remove(key);
    }
}

fn lattice_cmd() -> Command {
    let mut cmd = Command::new(lattice_bin());
    cmd.env_remove("LATTICE_PRE_COMMIT_ACTIVE");
    cmd.env_remove("LATTICE_PRE_COMMIT_FIX");
    cmd.env_remove("LATTICE_GUARDD_SOCKET");
    cmd.env_remove("LATTICE_PRECOMMIT_CAS");
    cmd.env("LATTICE_NO_DAEMON", "1");
    cmd.env("LATTICE_NO_SHARED_CAS", "1");
    strip_inherited_git_env(&mut cmd);
    cmd
}

fn git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    strip_inherited_git_env(&mut cmd);
    cmd.arg("-C").arg(repo);
    cmd
}

fn git(repo: &Path, args: &[&str]) {
    let status = git_cmd(repo)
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

    let clean_out = lattice_cmd()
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
    let broken_out = lattice_cmd()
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
        format!("let s = import \"./shared.ncl\" in\n{}", VALID_WORKFLOW.replace("\"echo ok\"", "s.cmd")),
    )
    .expect("write consumer");
    git(repo, &["add", "workflows/shared.ncl", "workflows/uses_shared.ncl"]);
    let initial_ok = lattice_cmd()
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

    let out = lattice_cmd()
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
fn pre_commit_helper_fanout_only_validates_direct_and_transitive_importers() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let wf_dir = repo.join("workflows");
    let lib_dir = wf_dir.join("lib");
    fs::create_dir_all(&lib_dir).expect("mkdir workflows/lib");

    fs::write(lib_dir.join("b.ncl"), "{ cmd = \"echo ok-b\" }\n").expect("write lib/b");
    fs::write(lib_dir.join("a.ncl"), "let b = import \"./b.ncl\" in { cmd = b.cmd }\n").expect("write lib/a");
    fs::write(lib_dir.join("legacy.ncl"), "{ cmd = \"echo legacy\" }\n").expect("write lib/legacy");

    fs::write(
        wf_dir.join("direct.ncl"),
        format!("let b = import \"./lib/b.ncl\" in\n{}", VALID_WORKFLOW.replace("\"echo ok\"", "b.cmd")),
    )
    .expect("write direct");
    fs::write(
        wf_dir.join("transitive.ncl"),
        format!("let a = import \"./lib/a.ncl\" in\n{}", VALID_WORKFLOW.replace("\"echo ok\"", "a.cmd")),
    )
    .expect("write transitive");
    // Unrelated workflow imports legacy.ncl and carries a deliberate syntax/validation defect;
    // staging lib/b.ncl or a brand-new lib/v2_unused.ncl must NEVER drag it into validation.
    fs::write(
        wf_dir.join("unrelated_legacy.ncl"),
        "let old = import \"./lib/legacy.ncl\" in { broken = old.missing_field }\n",
    )
    .expect("write unrelated_legacy");

    git(repo, &["add", "workflows"]);
    git(repo, &["commit", "-q", "-m", "seed workflows and helpers"]);

    // 1. Valid edit to lib/b.ncl -> fans out to direct.ncl + transitive.ncl only, passes cleanly.
    fs::write(lib_dir.join("b.ncl"), "{ cmd = \"echo ok-b-v2\" }\n").expect("update lib/b");
    git(repo, &["add", "workflows/lib/b.ncl"]);
    let pass_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit on valid lib/b edit");
    assert!(
        pass_out.status.success(),
        "valid lib/b edit must pass without dragging unrelated_legacy.ncl: stdout={} stderr={}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr),
    );
    let pass_json: serde_json::Value = serde_json::from_slice(&pass_out.stdout).expect("valid json");
    assert_eq!(pass_json["status"], "pass");
    assert_eq!(pass_json["files_checked"], 2);
    let checked_paths: Vec<&str> = pass_json["files"]
        .as_array()
        .expect("files array")
        .iter()
        .filter_map(|entry| entry["rel_path"].as_str())
        .collect();
    assert_eq!(checked_paths, vec!["workflows/direct.ncl", "workflows/transitive.ncl"]);

    // 2. Breaking edit to lib/b.ncl -> fails both direct.ncl and transitive.ncl (still excluding unrelated).
    fs::write(lib_dir.join("b.ncl"), "{ wrong_field = 123 }\n").expect("break lib/b");
    git(repo, &["add", "workflows/lib/b.ncl"]);
    let fail_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit on broken lib/b edit");
    assert!(
        !fail_out.status.success(),
        "broken lib/b edit must fail direct and transitive importers: stdout={} stderr={}",
        String::from_utf8_lossy(&fail_out.stdout),
        String::from_utf8_lossy(&fail_out.stderr),
    );
    let fail_json: serde_json::Value = serde_json::from_slice(&fail_out.stdout).expect("valid json");
    assert_eq!(fail_json["status"], "fail");
    assert_eq!(fail_json["files_checked"], 2);
    assert_eq!(fail_json["failed_count"], 2);
    let failed_paths: Vec<&str> = fail_json["files"]
        .as_array()
        .expect("files array")
        .iter()
        .filter_map(|entry| entry["rel_path"].as_str())
        .collect();
    assert_eq!(failed_paths, vec!["workflows/direct.ncl", "workflows/transitive.ncl"]);

    // Restore lib/b.ncl so only a brand-new unused helper is staged.
    git(repo, &["checkout", "--", "workflows/lib/b.ncl"]);
    git(repo, &["reset", "-q", "HEAD", "workflows/lib/b.ncl"]);

    // 3. Brand-new unused helper lib/v2_unused.ncl -> typechecks cleanly, 0 workflows fanned out.
    fs::write(lib_dir.join("v2_unused.ncl"), "{ greeting = \"hello\" }\n").expect("write v2_unused");
    git(repo, &["add", "workflows/lib/v2_unused.ncl"]);
    let unused_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit on brand-new unused helper");
    assert!(
        unused_out.status.success(),
        "new unused helper must pass without touching historical workflows: stdout={} stderr={}",
        String::from_utf8_lossy(&unused_out.stdout),
        String::from_utf8_lossy(&unused_out.stderr),
    );
    let unused_json: serde_json::Value = serde_json::from_slice(&unused_out.stdout).expect("valid json");
    assert_eq!(unused_json["status"], "pass");
    assert_eq!(unused_json["files_checked"], 0);
    assert_eq!(unused_json["failed_count"], 0);

    // 4. Non-UTF-8 workflow in fanout_dirs must fail closed when a helper in that dir is staged.
    fs::write(wf_dir.join("non_utf8.ncl"), [0xff_u8, 0xfe_u8, 0x00_u8]).expect("write non_utf8");
    git(repo, &["add", "workflows/non_utf8.ncl"]);
    git(repo, &["commit", "-q", "-m", "commit non-utf8 workflow fixture"]);

    fs::write(lib_dir.join("v2_unused.ncl"), "{ greeting = \"hello-v2\" }\n").expect("update v2_unused");
    git(repo, &["add", "workflows/lib/v2_unused.ncl"]);
    let utf8_fail = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit with non-utf8 workflow in fanout dir");
    assert!(
        !utf8_fail.status.success(),
        "non-UTF-8 workflow in fanout dir must fail closed: stdout={} stderr={}",
        String::from_utf8_lossy(&utf8_fail.stdout),
        String::from_utf8_lossy(&utf8_fail.stderr),
    );
    let stderr = String::from_utf8_lossy(&utf8_fail.stderr);
    assert!(
        stderr.contains("workflows/non_utf8.ncl") && stderr.contains("UTF-8"),
        "expected UTF-8 error for workflows/non_utf8.ncl, got stderr={stderr}"
    );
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
        let out = lattice_cmd()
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

    // 1. First run: executes classify-staged -> route-rs -> check-rs -> merge-settled (skip-rs
    //    skipped).
    let run1 = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("run1");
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
    let run2 = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("run2");
    assert!(run2.status.success(), "run2 must pass");
    let r2: serde_json::Value = serde_json::from_slice(&run2.stdout).expect("json2");
    assert!(
        r2["workflow_run"]["cache_hits"].as_u64().unwrap_or(0) >= 1,
        "expected content-addressed cache hit on identical staged tree, got {r2}"
    );

    // 3. Stage a forbidden token -> LATTICE_STAGED_KEY invalidates cache and check-rs fails closed.
    fs::write(repo.join("src/lib.rs"), "pub fn bad() { /* FORBIDDEN_TOKEN */ }\n").expect("write bad rs");
    git(repo, &["add", "src/lib.rs"]);
    let run3 = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("run3");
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
    let run4 = lattice_cmd()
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

#[test]
fn pre_commit_classify_rules_and_subtree_digests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("crates/core/src")).expect("mkdir core");
    fs::create_dir_all(repo.join("tools/guest")).expect("mkdir guest");
    fs::write(repo.join("workflows/pre-commit.ncl"), VALID_WORKFLOW).expect("write wf");
    fs::write(repo.join("crates/core/src/lib.rs"), "pub fn core_v1() {}\n").expect("write core");
    fs::write(repo.join("tools/guest/main.rs"), "fn main() {}\n").expect("write guest");
    git(repo, &["add", "workflows/pre-commit.ncl", "crates/core/src/lib.rs"]);

    let run_classify = || {
        let out = lattice_cmd()
            .args([
                "pre-commit",
                "classify",
                "--repo",
                repo.to_str().unwrap(),
                "--rule",
                "workflows=workflows/:.ncl",
                "--rule",
                "core=crates/core/src/:*.rs",
                "--rule",
                "guest=tools/guest/",
                "--rule",
                "any_rs=*.rs",
                "--subtree",
                "core=crates/core",
                "--json",
            ])
            .output()
            .expect("run classify");
        assert!(
            out.status.success(),
            "classify failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).expect("classify json")
    };

    let c1 = run_classify();
    assert_eq!(c1["staged_count"], 2);
    assert_eq!(c1["has_workflows"], true);
    assert_eq!(c1["has_core"], true);
    assert_eq!(c1["has_guest"], false);
    assert_eq!(c1["has_any_rs"], true);
    let digest1 = c1["subtrees"]["core"].as_str().expect("core digest").to_owned();
    assert_eq!(digest1.len(), 64, "expected 64-hex BLAKE3 digest: {digest1}");

    // Stage an unrelated file -> staged_count increases, core subtree digest stays identical.
    fs::write(repo.join("README.md"), "# docs\n").expect("write readme");
    git(repo, &["add", "README.md"]);
    let c2 = run_classify();
    assert_eq!(c2["staged_count"], 3);
    assert_eq!(c2["subtrees"]["core"].as_str().unwrap(), digest1);

    // Edit & stage inside crates/core -> core subtree digest changes.
    fs::write(repo.join("crates/core/src/lib.rs"), "pub fn core_v2() {}\n").expect("write core v2");
    git(repo, &["add", "crates/core/src/lib.rs"]);
    let c3 = run_classify();
    assert_ne!(c3["subtrees"]["core"].as_str().unwrap(), digest1);
}

#[test]
fn pre_commit_hygiene_scans_staged_blobs_custom_regex_and_diff_ratchets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    fs::create_dir_all(repo.join("tests")).expect("mkdir tests");
    fs::write(repo.join("src/lib.rs"), "pub fn clean() -> u32 { 1 }\n").expect("write clean");
    git(repo, &["add", "src/lib.rs"]);
    git(repo, &["commit", "-q", "-m", "initial"]);

    // 1. Clean staged file + excluded test path containing synthetic host path + binary NUL blob ->
    //    PASS.
    let synthetic_host = concat!("/", "home", "/alice/project");
    fs::write(repo.join("tests/fixture.txt"), format!("allowed test path: {synthetic_host}\n")).expect("write fixture");
    fs::write(repo.join("src/blob.bin"), [0u8, 1, 2, 3, b'A', b'K', b'I', b'A']).expect("write bin");
    git(repo, &["add", "tests/fixture.txt", "src/blob.bin"]);
    // Also put a secret ONLY in the unstaged working tree to prove exact staged-blob scanning.
    let synthetic_pem = concat!("-----BEGIN RSA ", "PRIVATE KEY-----");
    fs::write(repo.join("src/lib.rs"), format!("// {synthetic_pem}\npub fn clean() -> u32 {{ 1 }}\n"))
        .expect("unstaged dirty secret");

    let clean_out = lattice_cmd()
        .args([
            "pre-commit",
            "hygiene",
            "--repo",
            repo.to_str().unwrap(),
            "--ban-host-paths",
            "--ban-lock-ssh",
            "--ban-secrets",
            "--ban-regex",
            "brand=(?i)forbidden_brand",
            "--exclude-path",
            "tests/",
            "--json",
        ])
        .output()
        .expect("hygiene clean");
    assert!(
        clean_out.status.success(),
        "hygiene should pass on excluded/binary/unstaged: stdout={} stderr={}",
        String::from_utf8_lossy(&clean_out.stdout),
        String::from_utf8_lossy(&clean_out.stderr),
    );

    // 2. Stage host path, PEM secret, AKIA secret, Cargo.lock ssh://, custom regex, and ratchets ->
    //    FAIL.
    let synthetic_akia = concat!("AKIA", "0123456789ABCDEF");
    fs::write(
        repo.join("src/lib.rs"),
        format!(
            "#[allow(clippy::all)]\npub unsafe fn bad() {{ let _ = \"{synthetic_host}\"; let _ = \"{synthetic_pem}\"; let _ = \"{synthetic_akia}\"; let _ = \"FoRbIdDeN_BrAnD\"; }}\n"
        ),
    )
    .expect("write bad rs");
    fs::write(repo.join("Cargo.lock"), "source = \"git+ssh://git@example.com/org/repo.git\"\n")
        .expect("write bad lock");
    git(repo, &["add", "src/lib.rs", "Cargo.lock"]);

    let fail_out = lattice_cmd()
        .args([
            "pre-commit",
            "hygiene",
            "--repo",
            repo.to_str().unwrap(),
            "--ban-host-paths",
            "--ban-lock-ssh",
            "--ban-secrets",
            "--ban-regex",
            "brand=(?i)forbidden_brand",
            "--ratchet-allow-clippy",
            "src",
            "--ratchet-unsafe",
            "src",
            "--exclude-path",
            "tests/",
            "--json",
        ])
        .output()
        .expect("hygiene fail");
    assert!(!fail_out.status.success(), "hygiene must fail on violations");
    let parsed: serde_json::Value = serde_json::from_slice(&fail_out.stdout).expect("hygiene fail json");
    assert_eq!(parsed["status"], "fail");
    let rules: Vec<&str> = parsed["violations"]
        .as_array()
        .expect("violations array")
        .iter()
        .filter_map(|v| v["rule"].as_str())
        .collect();
    assert!(rules.contains(&"ban-host-paths"), "missing ban-host-paths: {rules:?}");
    assert!(rules.contains(&"ban-lock-ssh"), "missing ban-lock-ssh: {rules:?}");
    assert!(rules.contains(&"ban-secrets"), "missing ban-secrets: {rules:?}");
    assert!(rules.contains(&"ban-regex:brand"), "missing ban-regex:brand: {rules:?}");
    assert!(rules.contains(&"ratchet-allow-clippy"), "missing ratchet-allow-clippy: {rules:?}");
    assert!(rules.contains(&"ratchet-unsafe"), "missing ratchet-unsafe: {rules:?}");
}

#[test]
fn pre_commit_cache_scope_survives_unrelated_edits_and_invalidates_on_scoped_edit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let bin_dir = Path::new(lattice_bin()).parent().expect("bin parent");
    let path_env = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());

    let scoped_wf = r#"{
  meta = {
    name = "scoped-cache-test",
    description = "Verify LATTICE_CACHE_SCOPE survives unrelated edits",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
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
      label = "route-core",
      x = 120,
      y = 0,
      input_ports = [{ id = 20, label = "value", type_tag = "string" }],
      output_ports = [{ id = 21, label = "run_core", type_tag = "string" }],
    },
    {
      id = 3,
      label = "check-core",
      x = 240,
      y = 0,
      input_ports = [{ id = 30, label = "stdin", type_tag = "string" }],
      output_ports = [
        { id = 31, label = "stdout", type_tag = "string" },
        { id = 32, label = "stderr", type_tag = "string" },
        { id = 33, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 4,
      label = "merge-settled",
      x = 360,
      y = 0,
      input_ports = [{ id = 40, label = "core", type_tag = "string" }],
      output_ports = [{ id = 41, label = "merged", type_tag = "string" }],
    },
  ],
  edges = [
    { source = 11, target = 20 },
    { source = 21, target = 30 },
    { source = 31, target = 40 },
  ],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "lattice pre-commit classify --rule core=crates/core/ --json",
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
        { label = "run_core", predicate = "json_eq:/has_core=true" },
      ],
    },
    {
      node_id = 3,
      kind = "shell",
      command = "echo \"$LATTICE_STAGED_KEY\" >> .git/core-runs.log; echo core-ok",
      cwd = [],
      env = [{ key = "LATTICE_CACHE_SCOPE", value = "crates/core" }],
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
      merge_required_inputs = ["core"],
    },
  ],
}
"#;

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("crates/core")).expect("mkdir crates/core");
    fs::write(repo.join("workflows/pre-commit.ncl"), scoped_wf).expect("write scoped wf");
    fs::write(repo.join("crates/core/lib.rs"), "pub fn v1() {}\n").expect("write core v1");
    git(repo, &["add", "workflows/pre-commit.ncl", "crates/core/lib.rs"]);

    let run = || {
        let out = lattice_cmd()
            .args(["pre-commit", "--repo"])
            .arg(repo)
            .arg("--json")
            .env("PATH", &path_env)
            .output()
            .expect("run pre-commit");
        assert!(
            out.status.success(),
            "pre-commit failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).expect("json")
    };

    // Run 1: cold run executes check-core and logs `subtree:<blake3>`.
    let r1 = run();
    assert_eq!(r1["workflow_run"]["cache_hits"], 0);
    let log1 = fs::read_to_string(repo.join(".git/core-runs.log")).expect("read log1");
    assert_eq!(log1.lines().count(), 1);
    assert!(log1.trim().starts_with("subtree:"), "expected subtree key, got: {log1}");

    // Run 2: stage unrelated README.md (changes staged_count & full tree, NOT crates/core) ->
    // check-core HITS CACHE!
    fs::write(repo.join("README.md"), "# unrelated change\n").expect("write readme");
    git(repo, &["add", "README.md"]);
    let r2 = run();
    assert!(
        r2["workflow_run"]["cache_hits"].as_u64().unwrap_or(0) >= 1,
        "expected check-core subtree cache hit across unrelated edit, got {r2}"
    );
    let log2 = fs::read_to_string(repo.join(".git/core-runs.log")).expect("read log2");
    assert_eq!(log2.lines().count(), 1, "check-core must NOT re-execute on unrelated edit");

    // Run 3: edit & stage crates/core/lib.rs -> subtree digest changes -> check-core RE-EXECUTES!
    fs::write(repo.join("crates/core/lib.rs"), "pub fn v2() {}\n").expect("write core v2");
    git(repo, &["add", "crates/core/lib.rs"]);
    let _r3 = run();
    let log3 = fs::read_to_string(repo.join(".git/core-runs.log")).expect("read log3");
    assert_eq!(log3.lines().count(), 2, "check-core must re-execute when scoped subtree changes");
}

#[test]
fn pre_commit_emits_verifiable_receipt_and_failure_incident_and_supports_fix_flag() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let wf = ROUTED_PRE_COMMIT_WORKFLOW.replace(
        "echo rs-ok",
        "if [ \\\"${LATTICE_PRE_COMMIT_FIX:-0}\\\" = \\\"1\\\" ]; then echo fixed > .git/fix-mode.marker; fi; echo rs-ok",
    );
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    fs::write(repo.join("workflows/pre-commit.ncl"), &wf).expect("write wf");
    fs::write(repo.join("src/lib.rs"), "pub fn ok() -> u32 { 1 }\n").expect("write rs");
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);

    // 1. Run without --fix -> succeeds, writes receipt, no fix marker.
    let run1 = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("run1");
    assert!(
        run1.status.success(),
        "run1 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr),
    );
    assert!(!repo.join(".git/fix-mode.marker").exists());
    let r1: serde_json::Value = serde_json::from_slice(&run1.stdout).expect("r1 json");
    let receipt_path = r1["workflow_run"]["receipt_path"].as_str().expect("receipt_path in report");
    assert!(Path::new(receipt_path).is_file(), "receipt file must exist at {receipt_path}");

    // Commit exact staged tree so HEAD^{tree} matches the receipt tree_oid!
    git(repo, &["commit", "-q", "-m", "commit verified tree"]);

    // 2. verify-receipt passes for executed gate `check-rs`, fails closed for skipped gate `skip-rs`.
    let verify_ok = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--gate", "check-rs", "--max-age-secs", "900", "--json"])
        .output()
        .expect("verify ok");
    assert!(
        verify_ok.status.success(),
        "verify-receipt must pass for executed gate: stdout={} stderr={}",
        String::from_utf8_lossy(&verify_ok.stdout),
        String::from_utf8_lossy(&verify_ok.stderr),
    );
    let vok_json: serde_json::Value = serde_json::from_slice(&verify_ok.stdout).expect("vok json");
    assert_eq!(vok_json["verified"], true);

    let verify_skipped = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--gate", "skip-rs", "--max-age-secs", "900", "--json"])
        .output()
        .expect("verify skipped");
    assert!(!verify_skipped.status.success(), "verify-receipt must fail closed for skipped gate");

    // 3. Stale receipt (expired timestamp) fails closed.
    let mut receipt_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(receipt_path).expect("read receipt")).expect("parse receipt");
    receipt_json["timestamp_epoch_secs"] = serde_json::json!(1);
    fs::write(receipt_path, serde_json::to_vec_pretty(&receipt_json).unwrap()).expect("age receipt");
    let verify_stale = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--gate", "check-rs", "--max-age-secs", "900", "--json"])
        .output()
        .expect("verify stale");
    assert!(!verify_stale.status.success(), "expired receipt must fail closed");

    // 4. --fix flag injects LATTICE_PRE_COMMIT_FIX=1 and refreshes receipt.
    fs::write(repo.join("src/lib.rs"), "pub fn ok2() -> u32 { 2 }\n").expect("write rs2");
    git(repo, &["add", "src/lib.rs"]);
    let fix_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--fix", "--json"])
        .output()
        .expect("run --fix");
    assert!(fix_out.status.success(), "--fix run failed: {}", String::from_utf8_lossy(&fix_out.stderr));
    assert!(repo.join(".git/fix-mode.marker").is_file(), "--fix must inject LATTICE_PRE_COMMIT_FIX=1");

    // 5. Commit and verify `verify-receipt` inspects committed `<tree_oid>`, NOT unstaged worktree.
    git(repo, &["commit", "-q", "-m", "commit ok2"]);
    fs::write(repo.join("workflows/pre-commit.ncl"), wf.replace("echo rs-skipped", "echo rs-skipped-v2"))
        .expect("drift on-disk workflow");
    let verify_unstaged_drift = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--gate", "check-rs", "--json"])
        .output()
        .expect("verify unstaged drift");
    assert!(
        verify_unstaged_drift.status.success(),
        "unstaged worktree edit must not invalidate committed tree receipt: stdout={} stderr={}",
        String::from_utf8_lossy(&verify_unstaged_drift.stdout),
        String::from_utf8_lossy(&verify_unstaged_drift.stderr),
    );

    // Committing a modified workflow (new tree T_v2) without re-running pre-commit must fail closed,
    // even if a stale receipt from T_v1 is forged to claim tree_oid=T_v2 while disk is reverted to v1!
    let r2_receipt_path = {
        let fix_json: serde_json::Value = serde_json::from_slice(&fix_out.stdout).expect("fix json");
        fix_json["workflow_run"]["receipt_path"].as_str().expect("fix receipt path").to_owned()
    };
    git(repo, &["add", "workflows/pre-commit.ncl"]);
    git(repo, &["commit", "-q", "-m", "commit modified workflow"]);
    let new_tree =
        String::from_utf8(git_cmd(repo).args(["rev-parse", "HEAD^{tree}"]).output().expect("rev-parse tree").stdout)
            .expect("utf8")
            .trim()
            .to_owned();
    let mut forged_receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&r2_receipt_path).expect("read r2 receipt")).expect("parse");
    forged_receipt["tree_oid"] = serde_json::json!(new_tree);
    let forged_path = repo.join(".git/lattice-precommit-store/receipts").join(format!("{new_tree}.json"));
    fs::write(&forged_path, serde_json::to_vec_pretty(&forged_receipt).unwrap()).expect("write forged");
    // Revert on-disk file back to v1 to prove verify-receipt checks `<tree_oid>` rather than disk.
    fs::write(repo.join("workflows/pre-commit.ncl"), &wf).expect("revert disk to v1");
    let verify_drift = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--gate", "check-rs", "--json"])
        .output()
        .expect("verify committed drift");
    assert!(
        !verify_drift.status.success(),
        "committed workflow_revision drift must fail closed even when worktree matches old receipt"
    );

    // Restore workflow and trigger failure -> last-failure.json incident written!
    fs::write(repo.join("workflows/pre-commit.ncl"), &wf).expect("restore wf");
    fs::write(repo.join("src/lib.rs"), "pub fn bad() { /* FORBIDDEN_TOKEN */ }\n").expect("write bad");
    git(repo, &["add", "src/lib.rs"]);
    let fail_out = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("run fail");
    assert!(!fail_out.status.success());
    let incident_path = repo.join(".git/lattice-precommit-store/incidents/last-failure.json");
    assert!(incident_path.is_file(), "incident JSON must be written on workflow failure");
    let incident: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&incident_path).expect("read incident")).expect("parse incident");
    assert_eq!(incident["schema"], "lattice.pre-commit-incident.v1");
    assert_eq!(incident["failed_nodes"][0]["label"], "check-rs");
    assert!(incident["staged_key"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(incident["replay_hint"].as_str().is_some_and(|s| s.contains("lattice pre-commit")));
}

#[test]
fn pre_commit_step1_sim_blocks_deadlocking_workflow_unless_no_sim() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let deadlocking_wf = ROUTED_PRE_COMMIT_WORKFLOW.replace("merge_policy = \"settled\"", "merge_policy = \"all\"");
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::write(repo.join("workflows/deadlock.ncl"), deadlocking_wf).expect("write deadlocking wf");
    git(repo, &["add", "workflows/deadlock.ncl"]);

    let with_sim = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-run-workflow", "--json"])
        .output()
        .expect("run with sim");
    assert!(!with_sim.status.success(), "deadlocking workflow must fail closed under Step 1 --sim");
    let parsed: serde_json::Value = serde_json::from_slice(&with_sim.stdout).expect("sim json");
    assert_eq!(parsed["status"], "fail");
    assert!(
        parsed["files"][0]["sim_deadlocked_scenarios"].as_u64().unwrap_or(0) > 0,
        "expected deadlocked scenarios > 0: {parsed}"
    );
    let diag_codes: Vec<&str> = parsed["files"][0]["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter_map(|d| d["code"].as_str())
        .collect();
    assert!(diag_codes.contains(&"SimDeadlock"), "expected SimDeadlock diagnostic, got: {diag_codes:?}");

    // With --no-sim, simulation telemetry and SimDeadlock diagnostic are omitted.
    let without_sim = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-sim", "--no-run-workflow", "--json"])
        .output()
        .expect("run without sim");
    let parsed_no_sim: serde_json::Value = serde_json::from_slice(&without_sim.stdout).expect("no-sim json");
    assert!(parsed_no_sim["files"][0].get("sim_deadlocked_scenarios").is_none());
    let no_sim_codes: Vec<&str> = parsed_no_sim["files"][0]["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter_map(|d| d["code"].as_str())
        .collect();
    assert!(
        !no_sim_codes.contains(&"SimDeadlock"),
        "SimDeadlock must be skipped when --no-sim is set: {no_sim_codes:?}"
    );
}

fn git_stdout(repo: &Path, args: &[&str]) -> String {
    let out = git_cmd(repo).args(args).output().expect("git output");
    assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("utf8").trim().to_owned()
}

#[test]
fn pre_commit_verify_receipt_blocks_spoofed_workflow_missing_strict_sim_and_deletes_stale_on_failure() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let external_dir = tempfile::tempdir().expect("external tempdir");
    let noop_wf = external_dir.path().join("noop.ncl");
    fs::write(&noop_wf, VALID_WORKFLOW).expect("write external noop wf");

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    fs::write(repo.join("workflows/pre-commit.ncl"), ROUTED_PRE_COMMIT_WORKFLOW).expect("write wf");
    fs::write(repo.join("src/lib.rs"), "pub fn ok() -> u32 { 1 }\n").expect("write rs");
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);

    // 1. Spoofing attempt: run pre-commit with external `--workflow /tmp/.../noop.ncl`.
    let spoof_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--workflow")
        .arg(&noop_wf)
        .arg("--json")
        .output()
        .expect("spoof pre-commit");
    assert!(spoof_run.status.success(), "external noop workflow runs cleanly");
    git(repo, &["commit", "-q", "-m", "commit with spoofed receipt"]);

    // verify-receipt (without --workflow) expects workflows/pre-commit.ncl and MUST reject!
    let verify_spoof = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("verify spoof");
    assert!(
        !verify_spoof.status.success(),
        "verify-receipt must reject receipt generated by external --workflow: stdout={}",
        String::from_utf8_lossy(&verify_spoof.stdout),
    );
    let vs_json: serde_json::Value = serde_json::from_slice(&verify_spoof.stdout).expect("vs json");
    assert_eq!(vs_json["verified"], false);
    assert!(
        vs_json["reason"].as_str().is_some_and(|r| r.contains("workflow_path")),
        "expected workflow_path mismatch reason, got {vs_json}"
    );

    // 2. Receipt generated with --no-strict or --no-sim MUST fail verification.
    let no_strict_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-strict", "--json"])
        .output()
        .expect("no-strict run");
    assert!(no_strict_run.status.success());
    let verify_no_strict = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("verify no-strict");
    assert!(!verify_no_strict.status.success(), "--no-strict receipt must fail verification");

    let no_sim_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-sim", "--json"])
        .output()
        .expect("no-sim run");
    assert!(no_sim_run.status.success());
    let verify_no_sim = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("verify no-sim");
    assert!(!verify_no_sim.status.success(), "--no-sim receipt must fail verification");

    // 3. Passing strict+sim run writes a valid receipt, then a later failure on the SAME tree
    // MUST delete that stale passing receipt so it cannot survive a later failure.
    let toggle_wf = ROUTED_PRE_COMMIT_WORKFLOW
        .replace("echo rs-ok", "if [ -f .git/force-fail ]; then echo forced-fail >&2; exit 1; fi; echo rs-ok");
    fs::write(repo.join("workflows/pre-commit.ncl"), &toggle_wf).expect("write toggle wf");
    fs::write(repo.join("src/lib.rs"), "pub fn ok2() -> u32 { 2 }\n").expect("write rs2");
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);
    let pass_run = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("pass run");
    assert!(pass_run.status.success());
    let pass_json: serde_json::Value = serde_json::from_slice(&pass_run.stdout).expect("pass json");
    let receipt_path = Path::new(pass_json["workflow_run"]["receipt_path"].as_str().expect("receipt_path"));
    assert!(receipt_path.is_file());

    fs::write(repo.join(".git/force-fail"), "1").expect("trigger failure");
    let fail_same_tree = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-cache", "--json"])
        .output()
        .expect("fail same tree");
    assert!(!fail_same_tree.status.success());
    assert!(
        !receipt_path.exists(),
        "stale passing receipt must be deleted when a later run fails on the same tree"
    );

    // 4. Missing repo-relative workflow in `<tree_oid>` must fail closed even if present on disk.
    fs::remove_file(repo.join(".git/force-fail")).expect("rm marker");
    git(repo, &["rm", "-qf", "workflows/pre-commit.ncl"]);
    git(repo, &["commit", "-q", "-m", "remove workflow from tree"]);
    let tree_without_wf = git_stdout(repo, &["rev-parse", "HEAD^{tree}"]);
    fs::create_dir_all(repo.join("workflows")).expect("recreate workflows dir");
    fs::write(repo.join("workflows/pre-commit.ncl"), &toggle_wf).expect("recreate untracked on disk");
    let run_with_untracked_wf = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run untracked wf");
    assert!(run_with_untracked_wf.status.success());
    let verify_missing_in_tree = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--tree", &tree_without_wf, "--json"])
        .output()
        .expect("verify missing in tree");
    assert!(
        !verify_missing_in_tree.status.success(),
        "verify-receipt must fail closed when repo-relative workflow is absent from <tree_oid>"
    );
}

#[test]
fn pre_commit_fix_restages_reruns_cleanly_emits_only_post_fix_receipt_and_never_poisons_cache() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let fix_wf = ROUTED_PRE_COMMIT_WORKFLOW.replace(
        "if git show :src/lib.rs | grep -q 'FORBIDDEN_TOKEN'; then echo 'forbidden token' >&2; exit 1; fi; echo rs-ok",
        "echo fix=${LATTICE_PRE_COMMIT_FIX:-0} >> .git/fix-runs.log; if [ ${LATTICE_PRE_COMMIT_FIX:-0} = 1 ]; then if grep -q NEEDS_FIX src/lib.rs; then printf 'pub fn fixed() -> u32 { 42 }\\n' > src/lib.rs; git add src/lib.rs; fi; echo fixed; else if git show :src/lib.rs | grep -q NEEDS_FIX; then echo needs_fix >&2; exit 1; fi; echo verified; fi",
    );

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    fs::write(repo.join("workflows/pre-commit.ncl"), &fix_wf).expect("write fix wf");
    fs::write(repo.join("src/lib.rs"), "pub fn broken() { /* NEEDS_FIX */ }\n").expect("write broken");
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);
    let tree_old = git_stdout(repo, &["write-tree"]);

    let fix_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--fix", "--json"])
        .output()
        .expect("run --fix");
    assert!(
        fix_out.status.success(),
        "--fix must fix, restage, and pass clean verification: stdout={} stderr={}",
        String::from_utf8_lossy(&fix_out.stdout),
        String::from_utf8_lossy(&fix_out.stderr),
    );
    let tree_new = git_stdout(repo, &["write-tree"]);
    assert_ne!(tree_old, tree_new, "fixer must have re-staged src/lib.rs");

    let run_log = fs::read_to_string(repo.join(".git/fix-runs.log")).expect("read fix log");
    let log_lines: Vec<&str> = run_log.lines().collect();
    assert_eq!(
        log_lines,
        vec!["fix=1", "fix=0"],
        "expected fix pass (fix=1) followed by clean verification pass (fix=0), got {log_lines:?}"
    );

    let old_receipt = repo.join(".git/lattice-precommit-store/receipts").join(format!("{tree_old}.json"));
    let new_receipt = repo.join(".git/lattice-precommit-store/receipts").join(format!("{tree_new}.json"));
    assert!(!old_receipt.exists(), "must NEVER emit passing receipt for broken T_old");
    assert!(new_receipt.is_file(), "must emit passing receipt for verified T_new");

    git(repo, &["commit", "-q", "-m", "commit fixed tree"]);
    let verify_new = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(repo)
        .args(["--gate", "check-rs", "--json"])
        .output()
        .expect("verify new");
    assert!(
        verify_new.status.success(),
        "verify-receipt must pass for post-fix T_new: stdout={} stderr={}",
        String::from_utf8_lossy(&verify_new.stdout),
        String::from_utf8_lossy(&verify_new.stderr),
    );

    // Revert back to broken NEEDS_FIX content (exact same T_old blob) and run WITHOUT --fix:
    // proves `--fix` NEVER poisoned the cache with a passing result for broken T_old!
    fs::write(repo.join("src/lib.rs"), "pub fn broken() { /* NEEDS_FIX */ }\n").expect("write broken again");
    git(repo, &["add", "src/lib.rs"]);
    let check_broken = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("check broken without fix");
    assert!(
        !check_broken.status.success(),
        "broken tree must fail without --fix (no cache poisoning from --fix)"
    );
}

#[test]
fn pre_commit_detects_renames_deletes_type_changes_disguised_extensions_and_noprefix_ratchets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);
    git(repo, &["config", "diff.noprefix", "true"]);

    fs::create_dir_all(repo.join("crates/core")).expect("mkdir core");
    fs::create_dir_all(repo.join("crates/other")).expect("mkdir other");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    let synthetic_akia = concat!("AKIA", "0123456789ABCDEF");
    fs::write(repo.join("crates/core/old.rs"), format!("pub const K: &str = \"{synthetic_akia}\";\n"))
        .expect("write old");
    fs::write(repo.join("src/lib.rs"), "pub fn base() -> u32 { 1 }\n").expect("write base");
    fs::write(repo.join("src/link_target.txt"), "plain\n").expect("write link_target");
    git(repo, &["add", "crates/core/old.rs", "src/lib.rs", "src/link_target.txt"]);
    git(repo, &["commit", "-q", "-m", "initial"]);

    // 1. Pure rename (R100): classify must trigger BOTH old and new rules, and hygiene must scan
    //    renamed destination!
    git(repo, &["mv", "crates/core/old.rs", "crates/other/new.rs"]);
    let classify_mv = lattice_cmd()
        .args([
            "pre-commit",
            "classify",
            "--repo",
            repo.to_str().unwrap(),
            "--rule",
            "core=crates/core/",
            "--rule",
            "other=crates/other/",
            "--json",
        ])
        .output()
        .expect("classify mv");
    assert!(classify_mv.status.success());
    let cmv: serde_json::Value = serde_json::from_slice(&classify_mv.stdout).expect("cmv json");
    assert_eq!(cmv["has_core"], true, "rename source must trigger core rule: {cmv}");
    assert_eq!(cmv["has_other"], true, "rename destination must trigger other rule: {cmv}");

    let hygiene_mv = lattice_cmd()
        .args([
            "pre-commit",
            "hygiene",
            "--repo",
            repo.to_str().unwrap(),
            "--ban-secrets",
            "--json",
        ])
        .output()
        .expect("hygiene mv");
    assert!(!hygiene_mv.status.success(), "pure rename R100 of secret-bearing file must be caught by hygiene");

    // 2. Delete (D): classify must trigger rule on deleted file!
    git(repo, &["commit", "-q", "-m", "renamed"]);
    git(repo, &["rm", "-q", "crates/other/new.rs"]);
    let classify_rm = lattice_cmd()
        .args([
            "pre-commit",
            "classify",
            "--repo",
            repo.to_str().unwrap(),
            "--rule",
            "other=crates/other/",
            "--json",
        ])
        .output()
        .expect("classify rm");
    assert!(classify_rm.status.success());
    let crm: serde_json::Value = serde_json::from_slice(&classify_rm.stdout).expect("crm json");
    assert_eq!(crm["has_other"], true, "deleted file must trigger classify rule: {crm}");

    // 3. Disguised binary extension (.png containing UTF-8 secret), type-change (T) symlink,
    // and diff.noprefix=true ratchets (#[expect(clippy::...)], #[cfg_attr(..., allow(warnings))],
    // unsafe trait, unsafe async fn, and added line starting with ++).
    fs::write(repo.join("src/disguised.png"), format!("not a png: {synthetic_akia}\n")).expect("write png");
    #[cfg(unix)]
    {
        fs::remove_file(repo.join("src/link_target.txt")).expect("rm plain");
        std::os::unix::fs::symlink(concat!("/", "home", "/alice/secret"), repo.join("src/link_target.txt"))
            .expect("create symlink");
    }
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn base() -> u32 { 1 }\n\
#[expect(clippy::unwrap_used)]\n\
pub fn f1() {}\n\
#[cfg_attr(not(test), allow(warnings))]\n\
pub fn f2() {}\n\
pub unsafe trait Marker {}\n\
pub unsafe async fn danger() {}\n\
++ b/tests/spoof_exclude.rs\n\
++ unsafe { }\n",
    )
    .expect("write ratchet triggers");
    git(repo, &["add", "src/disguised.png", "src/link_target.txt", "src/lib.rs"]);

    let hygiene_out = lattice_cmd()
        .args([
            "pre-commit",
            "hygiene",
            "--repo",
            repo.to_str().unwrap(),
            "--ban-secrets",
            "--ban-host-paths",
            "--ratchet-allow-clippy",
            "src",
            "--ratchet-unsafe",
            "src",
            "--exclude-path",
            "tests/",
            "--json",
        ])
        .output()
        .expect("hygiene combined");
    assert!(!hygiene_out.status.success());
    let h_json: serde_json::Value = serde_json::from_slice(&hygiene_out.stdout).expect("h json");
    let violations = h_json["violations"].as_array().expect("violations");
    assert!(
        violations.iter().any(|v| v["rule"] == "ban-secrets" && v["path"] == "src/disguised.png"),
        "UTF-8 secret disguised as .png must be caught: {h_json}"
    );
    #[cfg(unix)]
    assert!(
        violations.iter().any(|v| v["rule"] == "ban-host-paths" && v["path"] == "src/link_target.txt"),
        "type-changed symlink (T) must be scanned: {h_json}"
    );
    let clippy_count = violations.iter().filter(|v| v["rule"] == "ratchet-allow-clippy").count();
    let unsafe_count = violations.iter().filter(|v| v["rule"] == "ratchet-unsafe").count();
    assert_eq!(
        clippy_count, 2,
        "expected #[expect(clippy::...)] and #[cfg_attr(..., allow(warnings))] under diff.noprefix=true: {h_json}"
    );
    assert_eq!(
        unsafe_count, 3,
        "expected unsafe trait, unsafe async fn, and unsafe block under diff.noprefix=true: {h_json}"
    );
}

#[test]
fn pre_commit_dirty_scope_isolates_cache_and_allows_unrelated_dirty_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let scoped_wf = r#"{
  meta = {
    name = "dirty-scope-test",
    description = "Verify dirty LATTICE_CACHE_SCOPE never poisons clean cache",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "check-core",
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
      command = "echo \"$LATTICE_STAGED_KEY\" >> .git/scope-runs.log; echo ok",
      cwd = [],
      env = [{ key = "LATTICE_CACHE_SCOPE", value = "crates/core" }],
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

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("crates/core")).expect("mkdir core");
    fs::write(repo.join("workflows/pre-commit.ncl"), scoped_wf).expect("write wf");
    fs::write(repo.join("crates/core/lib.rs"), "pub fn v1() {}\n").expect("write core v1");
    git(repo, &["add", "workflows/pre-commit.ncl", "crates/core/lib.rs"]);

    // 1. Introduce unstaged edit INSIDE crates/core -> dirty key, no clean cache write,
    //    worktree_clean=false!
    fs::write(repo.join("crates/core/lib.rs"), "pub fn v1_dirty() {}\n").expect("dirty core");
    let dirty_run = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("dirty run");
    assert!(dirty_run.status.success());
    let log1 = fs::read_to_string(repo.join(".git/scope-runs.log")).expect("log1");
    assert!(
        log1.contains(":dirty:"),
        "expected :dirty: marker in LATTICE_STAGED_KEY for dirty scope, got: {log1}"
    );
    let dirty_json: serde_json::Value = serde_json::from_slice(&dirty_run.stdout).expect("dirty json");
    let dirty_receipt_path = dirty_json["workflow_run"]["receipt_path"].as_str().expect("receipt");
    let dirty_receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dirty_receipt_path).expect("read receipt")).expect("parse");
    assert_eq!(dirty_receipt["worktree_clean"], false);

    // 2. Restore crates/core/lib.rs to match staged index (clean!) -> MUST NOT hit cache from dirty
    //    run!
    git(repo, &["checkout", "--", "crates/core/lib.rs"]);
    let clean_run = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("clean run");
    assert!(clean_run.status.success());
    let clean_json: serde_json::Value = serde_json::from_slice(&clean_run.stdout).expect("clean json");
    assert_eq!(
        clean_json["workflow_run"]["cache_hits"], 0,
        "dirty run must NOT poison clean subtree cache key: {clean_json}"
    );
    let clean_receipt_path = clean_json["workflow_run"]["receipt_path"].as_str().expect("receipt");
    let clean_receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(clean_receipt_path).expect("read receipt")).expect("parse");
    assert_eq!(clean_receipt["worktree_clean"], true);

    // 3. Add an UNRELATED dirty unstaged file outside crates/core -> MUST still hit cache & keep
    //    worktree_clean=true!
    fs::write(repo.join("UNRELATED_DIRTY.md"), "pre-existing dirty file\n").expect("unrelated dirty");
    let unrelated_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("unrelated run");
    assert!(unrelated_run.status.success());
    let unrelated_json: serde_json::Value = serde_json::from_slice(&unrelated_run.stdout).expect("unrelated json");
    assert_eq!(
        unrelated_json["workflow_run"]["cache_hits"], 1,
        "unrelated dirty file outside LATTICE_CACHE_SCOPE must not break caching: {unrelated_json}"
    );
}

#[test]
fn pre_commit_step2_reads_tracked_index_and_writes_scrubbed_0600_incidents_for_step1_and_step2() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::write(repo.join("workflows/pre-commit.ncl"), VALID_WORKFLOW).expect("write wf");
    git(repo, &["add", "workflows/pre-commit.ncl"]);
    git(repo, &["commit", "-q", "-m", "initial valid workflow"]);

    // 1. Corrupt workflows/pre-commit.ncl ONLY in working tree (not staged!).
    // Stage an unrelated file -> Step 2 must load the tracked index blob and PASS!
    fs::write(repo.join("workflows/pre-commit.ncl"), "{ broken syntax = [").expect("corrupt worktree wf");
    fs::write(repo.join("README.md"), "hello\n").expect("write readme");
    git(repo, &["add", "README.md"]);

    let step2_tracked = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("step2 tracked");
    assert!(
        step2_tracked.status.success(),
        "Step 2 must load tracked index blob and ignore unstaged worktree edit: stdout={} stderr={}",
        String::from_utf8_lossy(&step2_tracked.stdout),
        String::from_utf8_lossy(&step2_tracked.stderr),
    );

    // 2. Stage a broken workflow containing synthetic secrets -> Step 1 fails AND writes scrubbed 0600
    //    incident!
    let synthetic_akia = concat!("AKIA", "0123456789ABCDEF");
    let synthetic_ghp = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz123456");
    fs::write(repo.join("workflows/broken.ncl"), format!("{{ broken_{synthetic_akia}_{synthetic_ghp} = [\n"))
        .expect("write broken wf");
    git(repo, &["add", "workflows/broken.ncl"]);

    let step1_fail = lattice_cmd().args(["pre-commit", "--repo"]).arg(repo).arg("--json").output().expect("step1 fail");
    assert!(!step1_fail.status.success());

    let incident_path = repo.join(".git/lattice-precommit-store/incidents/last-failure.json");
    assert!(incident_path.is_file(), "Step 1 failure must write incidents/last-failure.json");
    let incident_raw = fs::read_to_string(&incident_path).expect("read incident");
    assert!(!incident_raw.contains(synthetic_akia), "AKIA must be scrubbed: {incident_raw}");
    assert!(!incident_raw.contains(synthetic_ghp), "ghp_ must be scrubbed: {incident_raw}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&incident_path).expect("stat incident").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "incident file permissions must be 0600, got {:o}", mode);
    }

    // 3. Step 2 static-load failure whose error includes secret markers -> scrubbed in
    //    incidents/last-failure.json!
    git(repo, &["reset", "-q", "HEAD", "workflows/broken.ncl"]);
    fs::remove_file(repo.join("workflows/broken.ncl")).expect("rm broken");
    let synthetic_pem = concat!("-----BEGIN RSA ", "PRIVATE KEY-----");
    let leak_wf = VALID_WORKFLOW
        .replace("kind = \"shell\",", &format!("kind = \"bad_{synthetic_akia}_{synthetic_ghp}_{synthetic_pem}\","));
    let leak_wf_path = repo.join("untracked_leak.ncl");
    fs::write(&leak_wf_path, leak_wf).expect("write leak wf");

    let step2_fail = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--workflow")
        .arg(&leak_wf_path)
        .arg("--json")
        .output()
        .expect("step2 fail");
    assert!(!step2_fail.status.success());
    let step2_incident_raw = fs::read_to_string(&incident_path).expect("read step2 incident");
    assert!(!step2_incident_raw.contains(synthetic_akia), "AKIA must be scrubbed: {step2_incident_raw}");
    assert!(!step2_incident_raw.contains(synthetic_ghp), "ghp_ must be scrubbed: {step2_incident_raw}");
    assert!(!step2_incident_raw.contains("PRIVATE KEY"), "PEM must be scrubbed: {step2_incident_raw}");
    assert!(
        step2_incident_raw.contains("[REDACTED_AWS_KEY]"),
        "expected redacted AWS key in incident: {step2_incident_raw}"
    );
    assert!(
        step2_incident_raw.contains("[REDACTED_GH_TOKEN]"),
        "expected redacted GH token in incident: {step2_incident_raw}"
    );
    assert!(
        step2_incident_raw.contains("[REDACTED_PRIVATE_KEY]"),
        "expected redacted PEM in incident: {step2_incident_raw}"
    );
}

#[test]
fn pre_commit_overrides_inherited_fix_env_in_normal_and_pass2_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    let log_file = repo.join("fix_env.log");
    let wf = VALID_WORKFLOW.replace(
        "command = \"echo ok\",",
        &format!("command = \"printf '%s\\n' \\\"${{LATTICE_PRE_COMMIT_FIX:-unset}}\\\" >> {}\",", log_file.display()),
    );
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::write(repo.join("workflows/pre-commit.ncl"), wf).expect("write wf");
    git(repo, &["add", "workflows/pre-commit.ncl"]);
    git(repo, &["commit", "-q", "-m", "initial"]);

    // Run normal pre-commit WITH hostile inherited LATTICE_PRE_COMMIT_FIX=1.
    let out = lattice_cmd()
        .env("LATTICE_PRE_COMMIT_FIX", "1")
        .args(["pre-commit", "--no-cache", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit with inherited fix env");
    assert!(
        out.status.success(),
        "normal run must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let logged = fs::read_to_string(&log_file).expect("read fix_env.log");
    assert_eq!(
        logged.trim(),
        "0",
        "normal run must explicitly force LATTICE_PRE_COMMIT_FIX=0 even when parent set 1"
    );

    // Now test --fix restaging flow with inherited LATTICE_PRE_COMMIT_FIX=1:
    // Pass 1 sees "1" and restages target.txt; Pass 2 MUST see "0"!
    let _ = fs::remove_file(&log_file);
    fs::write(repo.join("target.txt"), "before\n").expect("write target");
    git(repo, &["add", "target.txt"]);
    let fix_wf = VALID_WORKFLOW.replace(
        "command = \"echo ok\",",
        &format!(
            "command = \"printf '%s\\n' \\\"${{LATTICE_PRE_COMMIT_FIX:-unset}}\\\" >> {} && if [ \\\"${{LATTICE_PRE_COMMIT_FIX:-0}}\\\" = 1 ]; then echo after > target.txt && git add target.txt; fi\",",
            log_file.display()
        ),
    );
    fs::write(repo.join("workflows/pre-commit.ncl"), fix_wf).expect("write fix wf");
    git(repo, &["add", "workflows/pre-commit.ncl"]);

    let fix_out = lattice_cmd()
        .env("LATTICE_PRE_COMMIT_FIX", "1")
        .args(["pre-commit", "--fix", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit --fix with inherited fix env");
    assert!(
        fix_out.status.success(),
        "--fix run must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&fix_out.stdout),
        String::from_utf8_lossy(&fix_out.stderr),
    );
    let lines_owned: Vec<String> = fs::read_to_string(&log_file)
        .expect("read fix_env.log")
        .lines()
        .map(|l| l.trim().to_owned())
        .collect();
    assert_eq!(
        lines_owned,
        vec!["1".to_owned(), "0".to_owned()],
        "Pass 1 must receive LATTICE_PRE_COMMIT_FIX=1 and Pass 2 verification must receive 0"
    );
}

#[test]
fn pre_commit_fix_marks_worktree_dirty_when_scoped_subtree_is_mutated_without_restaging() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("crates/core")).expect("mkdir crates/core");
    fs::write(repo.join("crates/core/lib.rs"), "pub fn ok() {}\n").expect("write lib.rs");
    fs::write(repo.join("README.md"), "initial\n").expect("write readme");

    // Scoped node mutates an UNSTAGED/UNTRACKED file inside its LATTICE_CACHE_SCOPE without restaging!
    let scoped_fix_wf = VALID_WORKFLOW
        .replace(
            "      env = [],",
            "      env = [{ key = \"LATTICE_CACHE_SCOPE\", value = \"crates/core\" }],",
        )
        .replace(
            "command = \"echo ok\",",
            "command = \"if [ \\\"${LATTICE_PRE_COMMIT_FIX:-0}\\\" = 1 ]; then echo generated > crates/core/untracked_gen.rs; fi\",",
        );
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::write(repo.join("workflows/pre-commit.ncl"), scoped_fix_wf).expect("write wf");
    git(repo, &["add", "crates/core/lib.rs", "README.md", "workflows/pre-commit.ncl"]);
    git(repo, &["commit", "-q", "-m", "initial"]);

    // Stage only README.md (outside crates/core), then run --fix:
    // The scoped node creates crates/core/untracked_gen.rs without changing tree_oid!
    fs::write(repo.join("README.md"), "updated\n").expect("update readme");
    git(repo, &["add", "README.md"]);

    let fix_out = lattice_cmd()
        .args(["pre-commit", "--fix", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run pre-commit --fix");
    assert!(
        fix_out.status.success(),
        "--fix run should complete: stdout={} stderr={}",
        String::from_utf8_lossy(&fix_out.stdout),
        String::from_utf8_lossy(&fix_out.stderr),
    );
    let parsed: serde_json::Value = serde_json::from_slice(&fix_out.stdout).expect("parse json");
    let receipt_path = parsed["workflow_run"]["receipt_path"].as_str().expect("receipt written");
    let receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(receipt_path).expect("read receipt")).expect("parse receipt");
    assert_eq!(
        receipt["worktree_clean"], false,
        "creating an untracked file inside an executed node's LATTICE_CACHE_SCOPE during --fix must mark worktree_clean=false: {receipt}"
    );
}

#[test]
fn pre_commit_forwards_parent_workflow_flag_to_verify_receipt() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::write(repo.join("workflows/custom-gate.ncl"), VALID_WORKFLOW).expect("write custom wf");
    git(repo, &["add", "workflows/custom-gate.ncl"]);

    let run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--workflow", "workflows/custom-gate.ncl", "--json"])
        .output()
        .expect("run custom workflow");
    assert!(
        run.status.success(),
        "custom workflow run must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );
    git(repo, &["commit", "-q", "-m", "commit custom workflow"]);

    // Verify receipt by passing `--workflow` on the parent `pre-commit` command (not on
    // `verify-receipt`).
    let verify = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--workflow", "workflows/custom-gate.ncl", "verify-receipt", "--json"])
        .output()
        .expect("verify-receipt with parent --workflow");
    assert!(
        verify.status.success(),
        "parent --workflow must be forwarded to verify-receipt: stdout={} stderr={}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr),
    );
    let parsed: serde_json::Value = serde_json::from_slice(&verify.stdout).expect("parse verify json");
    assert_eq!(parsed["verified"], true);
}

#[test]
fn pre_commit_nickel_check_typechecks_libs_evals_json_assets_and_detects_failures() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("cairn-policy/contracts")).expect("mkdir contracts");
    fs::create_dir_all(repo.join("cairn-policy/generated")).expect("mkdir generated");

    // 1. Contract schema library (contains functions/contracts that cannot be exported to JSON -> needs
    //    --typecheck).
    let schema_lib = r#"{
  PolicyContract = {
    name | String,
    level | Number,
  },
  is_strict : Number -> Bool = fun lvl => lvl >= 2,
}
"#;
    // 2. Standalone contract file importing a JSON asset via relative path -> needs --eval +
    //    --include-asset.
    let policy_eval = r#"let schema = import "./contracts/schema.ncl" in
let data = import "./generated/policy.json" in
let checked = data | schema.PolicyContract in
{
  name = checked.name,
  strict = schema.is_strict checked.level,
}
"#;
    fs::write(repo.join("cairn-policy/contracts/schema.ncl"), schema_lib).expect("write schema");
    fs::write(repo.join("cairn-policy/generated/policy.json"), r#"{"name":"prod-guard","level":3}"#)
        .expect("write json asset");
    fs::write(repo.join("cairn-policy/policy.ncl"), policy_eval).expect("write policy");
    git(repo, &[
        "add",
        "cairn-policy/contracts/schema.ncl",
        "cairn-policy/generated/policy.json",
        "cairn-policy/policy.ncl",
    ]);

    // Corrupt working tree WITHOUT staging to prove nickel-check inspects ONLY exact staged index
    // blobs!
    fs::write(repo.join("cairn-policy/contracts/schema.ncl"), "{ broken = [").expect("corrupt worktree ncl");
    fs::write(repo.join("cairn-policy/generated/policy.json"), "{ not json").expect("corrupt worktree json");

    let pass_out = lattice_cmd()
        .args(["pre-commit", "nickel-check", "--repo"])
        .arg(repo)
        .args([
            "--typecheck",
            "cairn-policy/contracts/schema.ncl",
            "--eval",
            "cairn-policy/policy.ncl",
            "--include-asset",
            "cairn-policy/generated/*.json",
            "--json",
        ])
        .output()
        .expect("run nickel-check pass");
    assert!(
        pass_out.status.success(),
        "staged nickel-check must pass despite dirty worktree: stdout={} stderr={}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr),
    );
    let pass_json: serde_json::Value = serde_json::from_slice(&pass_out.stdout).expect("parse pass json");
    assert_eq!(pass_json["schema"], "lattice.pre-commit-nickel-check.v1");
    assert_eq!(pass_json["status"], "pass");
    assert_eq!(pass_json["checked"], 2);
    assert_eq!(pass_json["failed"], 0);

    // 3. Stage a static type error in schema.ncl -> --typecheck must fail closed!
    fs::write(
        repo.join("cairn-policy/contracts/schema.ncl"),
        "{ bad_fn : Number -> Bool = fun x => \"not-a-bool\" }\n",
    )
    .expect("write type error");
    git(repo, &["add", "cairn-policy/contracts/schema.ncl"]);

    let type_fail = lattice_cmd()
        .args(["pre-commit", "nickel-check", "--repo"])
        .arg(repo)
        .args(["--typecheck", "cairn-policy/contracts/schema.ncl", "--json"])
        .output()
        .expect("run nickel-check type fail");
    assert!(
        !type_fail.status.success(),
        "type error must fail nickel-check --typecheck: stdout={} stderr={}",
        String::from_utf8_lossy(&type_fail.stdout),
        String::from_utf8_lossy(&type_fail.stderr),
    );
    let type_fail_json: serde_json::Value = serde_json::from_slice(&type_fail.stdout).expect("parse fail json");
    assert_eq!(type_fail_json["status"], "fail");
    assert_eq!(type_fail_json["failed"], 1);
    assert_eq!(type_fail_json["results"][0]["mode"], "typecheck");
    assert_eq!(type_fail_json["results"][0]["passed"], false);

    // 4. Restore valid schema, stage broken JSON contract violation -> --eval must fail!
    fs::write(repo.join("cairn-policy/contracts/schema.ncl"), schema_lib).expect("restore schema");
    fs::write(repo.join("cairn-policy/generated/policy.json"), r#"{"name":"prod-guard","level":"wrong-type"}"#)
        .expect("write bad json");
    git(repo, &[
        "add",
        "cairn-policy/contracts/schema.ncl",
        "cairn-policy/generated/policy.json",
    ]);

    let eval_fail = lattice_cmd()
        .args(["pre-commit", "nickel-check", "--repo"])
        .arg(repo)
        .args([
            "--eval",
            "cairn-policy/policy.ncl",
            "--eval",
            "cairn-policy/missing.ncl",
            "--include-asset",
            "cairn-policy/generated/*.json",
            "--json",
        ])
        .output()
        .expect("run nickel-check eval fail");
    assert!(!eval_fail.status.success(), "contract violation + missing file must fail");
    let eval_fail_json: serde_json::Value = serde_json::from_slice(&eval_fail.stdout).expect("parse eval fail json");
    assert_eq!(eval_fail_json["status"], "fail");
    assert_eq!(eval_fail_json["checked"], 2);
    assert_eq!(eval_fail_json["failed"], 2);
}

#[test]
fn pre_commit_hygiene_check_vault_policy_and_expanded_ban_secrets() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    // 1. Valid secretspec.toml, valid workflow secret_env, and placeholder ASPEN_VAULT_MASTER_KEY ->
    //    PASS!
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::write(
        repo.join("secretspec.toml"),
        "[project]\nname = \"lattice-demo\"\n\n[secrets.DEPLOY_TOKEN]\nprovider = \"sops\"\nkey = \"prod/deploy\"\n",
    )
    .expect("write valid secretspec");
    let valid_secret_wf = VALID_WORKFLOW.replace(
        "secret_env = [],",
        "secret_env = [{ name = \"DEPLOY_TOKEN\", provider = \"sops\", key = \"prod/deploy\", field = [\"token\"] }],",
    );
    fs::write(repo.join("workflows/deploy.ncl"), valid_secret_wf).expect("write valid wf");
    fs::write(repo.join(".env.example"), "ASPEN_VAULT_MASTER_KEY=$ASPEN_VAULT_MASTER_KEY\n")
        .expect("write env example");
    git(repo, &["add", "secretspec.toml", "workflows/deploy.ncl", ".env.example"]);

    let pass_out = lattice_cmd()
        .args(["pre-commit", "hygiene", "--repo"])
        .arg(repo)
        .args(["--ban-secrets", "--check-vault-policy", "--json"])
        .output()
        .expect("run hygiene pass");
    assert!(
        pass_out.status.success(),
        "valid vault policy fixtures must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr),
    );

    // 2. Stage hardcoded plaintext secret_env value, hardcoded secretspec value, AGE key, PGP key, AWS
    //    STS ASIA key, Slack xoxb token, and non-placeholder ASPEN_VAULT_MASTER_KEY -> FAIL!
    let bad_wf = VALID_WORKFLOW.replace(
        "secret_env = [],",
        "secret_env = [{ name = \"DEPLOY_TOKEN\", provider = \"sops\", key = \"prod/deploy\", field = [\"token\"], value = \"plain-secret\" }],",
    );
    fs::write(repo.join("workflows/deploy.ncl"), bad_wf).expect("write bad wf");
    fs::write(
        repo.join("secretspec.toml"),
        "[secrets.DEPLOY_TOKEN]\nprovider = \"sops\"\nvalue = \"hardcoded-in-toml\"\n",
    )
    .expect("write bad secretspec");
    let synthetic_age = concat!("AGE-SECRET-", "KEY-1QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ");
    let synthetic_pgp = concat!("-----BEGIN PGP ", "PRIVATE KEY BLOCK-----");
    let synthetic_asia = concat!("AS", "IA0123456789ABCDEF");
    let synthetic_slack = concat!("xox", "b-1234567890-abcdef123456");
    let synthetic_aspen = concat!("ASPEN_VAULT_", "MASTER_KEY=live-aspen-master-9f8e7d6c");
    fs::write(
        repo.join("leaks.txt"),
        format!("{synthetic_age}\n{synthetic_pgp}\n{synthetic_asia}\n{synthetic_slack}\n{synthetic_aspen}\n"),
    )
    .expect("write leaks");
    git(repo, &["add", "workflows/deploy.ncl", "secretspec.toml", "leaks.txt"]);

    let fail_vault = lattice_cmd()
        .args(["pre-commit", "hygiene", "--repo"])
        .arg(repo)
        .args(["--check-vault-policy", "--json"])
        .output()
        .expect("run hygiene vault fail");
    assert!(!fail_vault.status.success(), "vault policy violations must fail");
    let vault_json: serde_json::Value = serde_json::from_slice(&fail_vault.stdout).expect("parse vault json");
    let vault_violations = vault_json["violations"].as_array().expect("violations array");
    assert!(
        vault_violations.len() >= 5,
        "expected >= 5 vault-policy violations (workflow secret_env, secretspec value, AGE, PGP, ASPEN): {vault_json}"
    );
    assert!(vault_violations.iter().all(|v| v["rule"] == "vault-policy"));

    let fail_secrets = lattice_cmd()
        .args(["pre-commit", "hygiene", "--repo"])
        .arg(repo)
        .args(["--ban-secrets", "--json"])
        .output()
        .expect("run hygiene ban-secrets fail");
    assert!(!fail_secrets.status.success(), "expanded ban-secrets must fail");
    let secrets_json: serde_json::Value = serde_json::from_slice(&fail_secrets.stdout).expect("parse secrets json");
    let secret_violations = secrets_json["violations"].as_array().expect("violations array");
    assert!(
        secret_violations.len() >= 4,
        "expected >= 4 ban-secrets violations (AGE, PGP, ASIA, Slack): {secrets_json}"
    );
}

#[test]
fn pre_commit_staged_sandbox_isolates_unstaged_worktree_and_emits_clean_receipt() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    git(repo, &["init", "-q"]);

    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");

    let good_src = "pub fn answer() -> u32 { 42 } // GOOD_STAGED\n";
    let broken_src = "pub fn answer( {{{ BROKEN_UNSTAGED_SYNTAX\n";
    fs::write(repo.join("src/lib.rs"), good_src).expect("write good src");

    let sandbox_wf = r#"{
  meta = {
    name = "sandbox-pre-commit",
    description = "Verify staged-index shadow worktree isolation",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "check-staged-lib",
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
      command = "grep -q GOOD_STAGED src/lib.rs && ! grep -q BROKEN_UNSTAGED src/lib.rs && test -n \"$LATTICE_REAL_REPO_ROOT\" && test \"$CARGO_TARGET_DIR\" = \"$LATTICE_REAL_REPO_ROOT/target\"",
      cwd = [],
      env = [
        { key = "LATTICE_CACHE_SCOPE", value = "src" },
      ],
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
    fs::write(repo.join("workflows/pre-commit.ncl"), sandbox_wf).expect("write wf");
    git(repo, &["add", "src/lib.rs", "workflows/pre-commit.ncl"]);

    // Corrupt working-tree src/lib.rs WITHOUT staging it.
    fs::write(repo.join("src/lib.rs"), broken_src).expect("write broken unstaged");

    let out = lattice_cmd()
        .env_remove("CARGO_TARGET_DIR")
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--staged-sandbox", "--json"])
        .output()
        .expect("run lattice pre-commit --staged-sandbox");
    assert!(
        out.status.success(),
        "--staged-sandbox must pass against staged tree despite broken unstaged worktree: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );

    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse sandbox json");
    assert_eq!(report["status"], "pass");
    assert_eq!(report["used_daemon"], false);
    let receipt_path = report["workflow_run"]["receipt_path"].as_str().expect("receipt path must be present");
    let receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(receipt_path).expect("read receipt")).expect("parse receipt");
    assert_eq!(
        receipt["worktree_clean"], true,
        "shadow-executed nodes must emit worktree_clean: true receipt: {receipt}"
    );
    assert_eq!(
        fs::read_to_string(repo.join("src/lib.rs")).expect("read worktree"),
        broken_src,
        "working-tree src/lib.rs must remain untouched"
    );

    // Also verify per-node LATTICE_STAGED_WORKTREE=1 works without --staged-sandbox!
    let node_env_wf = sandbox_wf.replace(
        r#"{ key = "LATTICE_CACHE_SCOPE", value = "src" },"#,
        "{ key = \"LATTICE_CACHE_SCOPE\", value = \"src\" },\n        { key = \"LATTICE_STAGED_WORKTREE\", value = \"1\" },",
    );
    fs::write(repo.join("workflows/pre-commit.ncl"), node_env_wf).expect("write node env wf");
    git(repo, &["add", "workflows/pre-commit.ncl"]);
    let out2 = lattice_cmd()
        .env_remove("CARGO_TARGET_DIR")
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run lattice pre-commit with per-node LATTICE_STAGED_WORKTREE=1");
    assert!(
        out2.status.success(),
        "per-node LATTICE_STAGED_WORKTREE=1 must pass despite broken unstaged worktree: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr),
    );
    let report2: serde_json::Value = serde_json::from_slice(&out2.stdout).expect("parse node env json");
    let receipt2_path = report2["workflow_run"]["receipt_path"].as_str().expect("receipt2 path");
    let receipt2: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(receipt2_path).expect("read receipt2")).expect("parse receipt2");
    assert_eq!(receipt2["worktree_clean"], true);
}

#[cfg(unix)]
#[test]
fn pre_commit_daemon_serves_warm_requests_in_process_builtins_and_falls_back_on_stale_socket() {
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").expect("write src");

    // Direct single-line built-in commands trigger zero-fork in-process dispatch!
    let builtin_wf = r#"{
  meta = {
    name = "daemon-builtin-wf",
    description = "Direct built-in classify + hygiene workflow for daemon test",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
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
      label = "hygiene-shield",
      x = 220,
      y = 0,
      input_ports = [
        { id = 20, label = "stdin", type_tag = "string" },
      ],
      output_ports = [
        { id = 21, label = "stdout", type_tag = "string" },
        { id = 22, label = "stderr", type_tag = "string" },
        { id = 23, label = "exit", type_tag = "exitcode" },
      ],
    },
  ],
  edges = [
    { source = 11, target = 20 },
  ],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "lattice pre-commit classify --rule rust=src/:.rs --json",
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
      kind = "shell",
      command = "lattice pre-commit hygiene --ban-secrets --ban-lock-ssh --check-vault-policy --json",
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
    fs::write(repo.join("workflows/pre-commit.ncl"), builtin_wf).expect("write wf");
    git(&repo, &["add", "src/lib.rs", "workflows/pre-commit.ncl"]);

    let sock_path = temp.path().join("guardd.sock");
    let mut daemon = lattice_cmd()
        .args(["pre-commit", "daemon", "--socket"])
        .arg(&sock_path)
        .args(["--idle-secs", "60"])
        .spawn()
        .expect("spawn lattice-guardd");

    // Wait for daemon socket to appear.
    let mut ready = false;
    for _ in 0..100 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "lattice-guardd failed to bind {}", sock_path.display());

    // 1. First request through daemon (cold compile).
    let first = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&sock_path)
        .arg("--json")
        .output()
        .expect("first daemon request");
    assert!(
        first.status.success(),
        "first daemon request failed: stdout={} stderr={}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr),
    );
    let first_json: serde_json::Value = serde_json::from_slice(&first.stdout).expect("parse first json");
    assert_eq!(first_json["status"], "pass");
    assert_eq!(first_json["used_daemon"], true);
    assert_eq!(first_json["workflow_run"]["nodes_completed"], 2);

    // 2. Second request through daemon -> warm workflow cache hit!
    let second = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&sock_path)
        .arg("--json")
        .output()
        .expect("second daemon request");
    assert!(
        second.status.success(),
        "second daemon request failed: stdout={} stderr={}",
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr),
    );
    let second_json: serde_json::Value = serde_json::from_slice(&second.stdout).expect("parse second json");
    assert_eq!(second_json["status"], "pass");
    assert_eq!(second_json["used_daemon"], true);
    assert_eq!(
        second_json["daemon_cache_hit"], true,
        "second request against unchanged workflow must hit warm daemon RAM cache: {second_json}"
    );

    // Stop the daemon cleanly.
    let _ = daemon.kill();
    let _ = daemon.wait();

    // 3. Create a stale Unix socket file with no active listener -> must gracefully fall back
    //    in-process!
    let stale_sock = temp.path().join("stale-guardd.sock");
    {
        let _listener = UnixListener::bind(&stale_sock).expect("bind stale socket");
    }
    assert!(stale_sock.exists(), "stale socket file should remain on disk");

    let fallback = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&stale_sock)
        .arg("--json")
        .output()
        .expect("fallback request");
    assert!(
        fallback.status.success(),
        "stale socket must fall back cleanly to in-process execution: stdout={} stderr={}",
        String::from_utf8_lossy(&fallback.stdout),
        String::from_utf8_lossy(&fallback.stderr),
    );
    let fallback_json: serde_json::Value = serde_json::from_slice(&fallback.stdout).expect("parse fallback json");
    assert_eq!(fallback_json["status"], "pass");
    assert_eq!(fallback_json["used_daemon"], false);
}

#[test]
fn pre_commit_shared_cas_reuses_node_outputs_and_receipts_across_worktrees() {
    let temp = tempfile::tempdir().expect("tempdir");
    let wt_a = temp.path().join("wt-a");
    let wt_b = temp.path().join("wt-b");
    let wt_c = temp.path().join("wt-c");
    let shared_cas = temp.path().join("shared-cas");
    let run_counter = temp.path().join("gate-runs.log");

    fs::create_dir_all(wt_a.join("src")).expect("mkdir src");
    fs::create_dir_all(wt_a.join("workflows")).expect("mkdir workflows");
    git(&wt_a, &["init", "-q"]);

    let wf = format!(
        r#"{{
  meta = {{
    name = "cas-cross-worktree",
    description = "Cross-worktree shared proof CAS test",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "subtree-gate",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        {{ id = 11, label = "stdout", type_tag = "string" }},
        {{ id = 12, label = "stderr", type_tag = "string" }},
        {{ id = 13, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 1,
      kind = "shell",
      command = "echo ran >> '{}' && echo gate-ok",
      cwd = [],
      env = [
        {{ key = "LATTICE_CACHE_SCOPE", value = "src" }},
      ],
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
    }},
  ],
}}
"#,
        run_counter.display()
    );

    fs::write(wt_a.join("src/lib.rs"), "pub fn cas_demo() -> u32 { 7 }\n").expect("write src");
    fs::write(wt_a.join("workflows/pre-commit.ncl"), wf).expect("write wf");
    git(&wt_a, &["add", "src/lib.rs", "workflows/pre-commit.ncl"]);
    git(&wt_a, &["commit", "-q", "-m", "initial"]);

    // Create fresh linked worktrees B and C on the exact same commit tree.
    git(&wt_a, &["worktree", "add", "-q", "--detach", wt_b.to_str().unwrap(), "HEAD"]);
    git(&wt_a, &["worktree", "add", "-q", "--detach", wt_c.to_str().unwrap(), "HEAD"]);

    // 1. Run in Worktree A -> populates shared CAS nodes & receipt.
    let run_a = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&wt_a)
        .args(["--shared-cas"])
        .arg(&shared_cas)
        .arg("--json")
        .output()
        .expect("run in wt-a");
    assert!(
        run_a.status.success(),
        "wt-a run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_a.stdout),
        String::from_utf8_lossy(&run_a.stderr),
    );
    let json_a: serde_json::Value = serde_json::from_slice(&run_a.stdout).expect("parse wt-a json");
    assert_eq!(json_a["workflow_run"]["cache_hits"], 0);
    assert_eq!(
        fs::read_to_string(&run_counter).expect("read counter").lines().count(),
        1,
        "gate should have executed once in wt-a"
    );

    // 2. Run in fresh Worktree B -> instant shared CAS cache hit, gate command NEVER re-executes!
    let run_b = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&wt_b)
        .args(["--shared-cas"])
        .arg(&shared_cas)
        .arg("--json")
        .output()
        .expect("run in wt-b");
    assert!(
        run_b.status.success(),
        "wt-b run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_b.stdout),
        String::from_utf8_lossy(&run_b.stderr),
    );
    let json_b: serde_json::Value = serde_json::from_slice(&run_b.stdout).expect("parse wt-b json");
    assert!(
        json_b["workflow_run"]["cache_hits"].as_u64().unwrap_or(0) > 0,
        "fresh Worktree B must get shared CAS cache hit: {json_b}"
    );
    assert_eq!(
        fs::read_to_string(&run_counter).expect("read counter after wt-b").lines().count(),
        1,
        "gate must NOT re-execute in Worktree B on shared CAS hit"
    );

    // 3. Verify receipt in fresh Worktree C (which NEVER ran `lattice pre-commit`) via shared CAS!
    let verify_c = lattice_cmd()
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&wt_c)
        .args(["--shared-cas"])
        .arg(&shared_cas)
        .args(["--gate", "subtree-gate", "--json"])
        .output()
        .expect("verify-receipt in wt-c");
    assert!(
        verify_c.status.success(),
        "verify-receipt in fresh Worktree C must succeed via shared CAS: stdout={} stderr={}",
        String::from_utf8_lossy(&verify_c.stdout),
        String::from_utf8_lossy(&verify_c.stderr),
    );
    let json_c: serde_json::Value = serde_json::from_slice(&verify_c.stdout).expect("parse verify-c json");
    assert_eq!(json_c["verified"], true);
}

#[test]
fn pre_commit_v4_cli_subcommands_and_structured_remediation_incident_with_mneme_bundle() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("workflows")).expect("mkdir workflows");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    git(&repo, &["init", "-q"]);

    // 1. Verify `lattice pre-commit prelude --write` & `--check` work end-to-end.
    let prelude_path = repo.join("workflows/pre-commit-prelude.ncl");
    let write_out = lattice_cmd()
        .args(["pre-commit", "prelude", "--write"])
        .arg(&prelude_path)
        .arg("--json")
        .output()
        .expect("run prelude --write");
    assert!(write_out.status.success(), "prelude --write failed: {}", String::from_utf8_lossy(&write_out.stderr));
    let check_out = lattice_cmd()
        .args(["pre-commit", "prelude", "--check"])
        .arg(&prelude_path)
        .arg("--json")
        .output()
        .expect("run prelude --check");
    assert!(check_out.status.success(), "prelude --check failed: {}", String::from_utf8_lossy(&check_out.stderr));

    // 2. Verify `fleet-sync` (audit -> drift, then `--apply` -> ready), `impact-tests` CLI wiring.
    let fleet_audit = lattice_cmd()
        .args(["pre-commit", "fleet-sync", "--root"])
        .arg(temp.path())
        .arg("--json")
        .output()
        .expect("run fleet-sync audit");
    assert!(!fleet_audit.status.success(), "fresh repo without hooks should report drift");
    let fleet_audit_json: serde_json::Value = serde_json::from_slice(&fleet_audit.stdout).expect("fleet audit json");
    assert_eq!(fleet_audit_json["schema"], "lattice.pre-commit-fleet-sync.v1");
    assert_eq!(fleet_audit_json["drifted_count"], 1);

    let fleet_apply = lattice_cmd()
        .args(["pre-commit", "fleet-sync", "--root"])
        .arg(temp.path())
        .args(["--apply", "--json"])
        .output()
        .expect("run fleet-sync --apply");
    assert!(
        fleet_apply.status.success(),
        "fleet-sync --apply failed: stdout={} stderr={}",
        String::from_utf8_lossy(&fleet_apply.stdout),
        String::from_utf8_lossy(&fleet_apply.stderr),
    );
    let fleet_json: serde_json::Value = serde_json::from_slice(&fleet_apply.stdout).expect("fleet apply json");
    assert_eq!(fleet_json["schema"], "lattice.pre-commit-fleet-sync.v1");
    assert_eq!(fleet_json["drifted_count"], 0);

    let impact_out = lattice_cmd()
        .args(["pre-commit", "impact-tests", "--repo"])
        .arg(&repo)
        .arg("--json")
        .output()
        .expect("run impact-tests");
    assert!(impact_out.status.success(), "impact-tests failed");
    let impact_json: serde_json::Value = serde_json::from_slice(&impact_out.stdout).expect("impact json");
    assert_eq!(impact_json["schema"], "lattice.pre-commit-impact-tests.v1");

    // 3. Trigger a failing hygiene node in Step 2 DAG -> verify `incidents/last-failure.json` contains
    //    structured `violations[]` (with secrets scrubbed) + `mneme_bundle_path`!
    let failing_wf = r#"{
  meta = {
    name = "v4-remediation-incident-test",
    description = "Verify structured remediation violations and Mneme bundle export on failure",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "hygiene-shield",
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
      command = "lattice pre-commit hygiene --ban-secrets --json",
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
    let fake_aws = concat!("AK", "IA0123456789ABCDEF");
    fs::write(repo.join("src/leak.txt"), format!("token = {fake_aws}\n")).expect("write leak");
    fs::write(repo.join("workflows/pre-commit.ncl"), failing_wf).expect("write failing wf");
    git(&repo, &["add", "src/leak.txt", "workflows/pre-commit.ncl"]);

    let fail_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .arg("--json")
        .output()
        .expect("run failing pre-commit");
    assert!(!fail_run.status.success(), "leaked AWS key must fail pre-commit");
    let fail_json: serde_json::Value = serde_json::from_slice(&fail_run.stdout).expect("parse fail json");
    let incident_path = fail_json["workflow_run"]["incident_path"].as_str().expect("incident_path must be emitted");
    let incident_raw = fs::read_to_string(incident_path).expect("read incident");
    assert!(!incident_raw.contains(fake_aws), "incident must never contain raw secret: {incident_raw}");
    let incident: serde_json::Value = serde_json::from_str(&incident_raw).expect("parse incident");
    let violations = incident["violations"].as_array().expect("violations array");
    assert!(!violations.is_empty(), "incident must include parsed violations[]: {incident}");
    assert_eq!(violations[0]["rule"], "ban-secrets");
    assert_eq!(violations[0]["file"], "src/leak.txt");
    assert_eq!(violations[0]["line"], 1);

    let bundle_path = incident["mneme_bundle_path"].as_str().expect("mneme_bundle_path must be written on failure");
    let bundle_raw = fs::read_to_string(bundle_path).expect("read mneme bundle");
    let bundle: serde_json::Value = serde_json::from_str(&bundle_raw).expect("parse mneme bundle");
    assert_eq!(bundle["schema"], "mneme.lab-run.v1");
    assert!(!bundle_raw.contains(fake_aws), "mneme bundle must never leak secret");
}

#[test]
fn pre_commit_v4_hardening_cas_isolation_keyed_receipts_fix_mode_and_fleet_loop_primitives() {
    let temp = tempfile::tempdir().expect("tempdir");
    let shared_cas = temp.path().join("shared-cas");
    let run_counter = temp.path().join("runs.log");

    let make_wf = |name: &str, cmd: &str, extra_env: &str| {
        format!(
            r#"{{
  meta = {{
    name = "{name}",
    description = "V4 hardening integration test workflow",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "gate-one",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        {{ id = 11, label = "stdout", type_tag = "string" }},
        {{ id = 12, label = "stderr", type_tag = "string" }},
        {{ id = 13, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 1,
      kind = "shell",
      command = "{cmd}",
      cwd = [],
      env = [
        {extra_env}
      ],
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
    }},
  ],
}}
"#
        )
    };

    // 1. Cross-repo CAS isolation: two UNRELATED repos with identical workflow + files MUST NOT
    //    collide!
    let repo_a = temp.path().join("repo-a");
    let repo_b = temp.path().join("repo-b");
    let wf_body = make_wf(
        "same-wf",
        &format!("echo ran >> '{}' && echo ok", run_counter.display()),
        r#"{ key = "LATTICE_CACHE_SCOPE", value = "src" }"#,
    );
    for (repo, msg) in [(&repo_a, "init repo a"), (&repo_b, "init repo b")] {
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join("workflows")).unwrap();
        git(repo, &["init", "-q"]);
        fs::write(repo.join("src/lib.rs"), "pub fn x() -> u32 { 1 }\n").unwrap();
        fs::write(repo.join("workflows/pre-commit.ncl"), &wf_body).unwrap();
        git(repo, &["add", "src/lib.rs", "workflows/pre-commit.ncl"]);
        git(repo, &["commit", "-q", "-m", msg]);
    }

    let out_a = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo_a)
        .args(["--shared-cas"])
        .arg(&shared_cas)
        .arg("--json")
        .output()
        .unwrap();
    assert!(out_a.status.success(), "repo_a failed: {}", String::from_utf8_lossy(&out_a.stderr));
    let out_b = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo_b)
        .args(["--shared-cas"])
        .arg(&shared_cas)
        .arg("--json")
        .output()
        .unwrap();
    assert!(out_b.status.success(), "repo_b failed: {}", String::from_utf8_lossy(&out_b.stderr));
    let json_b: serde_json::Value = serde_json::from_slice(&out_b.stdout).unwrap();
    assert_eq!(
        json_b["workflow_run"]["cache_hits"], 0,
        "unrelated repo_b must NOT hit repo_a's shared CAS entry: {json_b}"
    );
    assert_eq!(
        fs::read_to_string(&run_counter).unwrap().lines().count(),
        2,
        "gate must execute independently in both unrelated repos"
    );

    // 2. `--workflow other.ncl` MUST NOT overwrite default `workflows/pre-commit.ncl` CAS receipt!
    let other_wf = make_wf("other-wf", "echo other-ok", "");
    fs::write(repo_a.join("workflows/other.ncl"), &other_wf).unwrap();
    let other_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo_a)
        .args(["--workflow", "workflows/other.ncl", "--shared-cas"])
        .arg(&shared_cas)
        .arg("--json")
        .output()
        .unwrap();
    assert!(other_run.status.success(), "other workflow run failed");

    // Verify default `workflows/pre-commit.ncl` receipt STILL verifies via keyed shared CAS!
    let attest_out = lattice_cmd()
        .args(["pre-commit", "proof-attest", "--repo"])
        .arg(&repo_a)
        .args(["--shared-cas"])
        .arg(&shared_cas)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        attest_out.status.success(),
        "proof-attest for default workflow must still succeed via keyed CAS: stdout={} stderr={}",
        String::from_utf8_lossy(&attest_out.stdout),
        String::from_utf8_lossy(&attest_out.stderr),
    );
    let attest_json: serde_json::Value = serde_json::from_slice(&attest_out.stdout).unwrap();
    assert_eq!(attest_json["schema"], "lattice.pre-commit-proof-attest.v1");
    assert_eq!(attest_json["verified"], true);
    let proof_hash = attest_json["proof_blake3"].as_str().expect("proof_blake3");
    assert!(proof_hash.starts_with("blake3:"));
    assert_eq!(proof_hash.len(), "blake3:".len() + 64);

    // 3. `cas-export` + `cas-import` round-trip into a brand-new CAS dir, then `proof-attest` in fresh
    //    worktree!
    let bundle_path = temp.path().join("cas-bundle.json");
    let export_out = lattice_cmd()
        .args(["pre-commit", "cas-export", "--shared-cas"])
        .arg(&shared_cas)
        .args(["--out"])
        .arg(&bundle_path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(export_out.status.success(), "cas-export failed: {}", String::from_utf8_lossy(&export_out.stderr));
    let export_json: serde_json::Value = serde_json::from_slice(&export_out.stdout).unwrap();
    assert_eq!(export_json["schema"], "lattice.pre-commit-cas-export.v1");
    assert!(export_json["exported_nodes"].as_u64().unwrap() >= 1);
    assert!(export_json["exported_receipts"].as_u64().unwrap() >= 1);

    let imported_cas = temp.path().join("imported-cas");
    let import_out = lattice_cmd()
        .args(["pre-commit", "cas-import", "--shared-cas"])
        .arg(&imported_cas)
        .args(["--bundle"])
        .arg(&bundle_path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(import_out.status.success(), "cas-import failed: {}", String::from_utf8_lossy(&import_out.stderr));
    let import_json: serde_json::Value = serde_json::from_slice(&import_out.stdout).unwrap();
    assert_eq!(import_json["schema"], "lattice.pre-commit-cas-import.v1");
    assert!(import_json["imported_receipts"].as_u64().unwrap() >= 1);

    let wt_verify = temp.path().join("wt-imported-verify");
    git(&repo_a, &["worktree", "add", "-q", "--detach", wt_verify.to_str().unwrap(), "HEAD"]);
    let attest_imported = lattice_cmd()
        .args(["pre-commit", "proof-attest", "--repo"])
        .arg(&wt_verify)
        .args(["--shared-cas"])
        .arg(&imported_cas)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        attest_imported.status.success(),
        "proof-attest from imported CAS bundle must pass: stdout={} stderr={}",
        String::from_utf8_lossy(&attest_imported.stdout),
        String::from_utf8_lossy(&attest_imported.stderr),
    );
    let attest_imp_json: serde_json::Value = serde_json::from_slice(&attest_imported.stdout).unwrap();
    assert_eq!(attest_imp_json["proof_blake3"], attest_json["proof_blake3"]);

    // 4. `--fix` mode suppresses global `--staged-sandbox` for non-annotated auto-fixers so
    // they still edit the real working tree (while explicit `LATTICE_STAGED_WORKTREE=1`
    // read-only verification nodes stay isolated in the shadow worktree).
    let fix_repo = temp.path().join("fix-repo");
    fs::create_dir_all(fix_repo.join("workflows")).unwrap();
    git(&fix_repo, &["init", "-q"]);
    let fix_wf = make_wf("fix-shadow-test", "echo fixed > healed.txt", "");
    fs::write(fix_repo.join("workflows/pre-commit.ncl"), &fix_wf).unwrap();
    git(&fix_repo, &["add", "workflows/pre-commit.ncl"]);
    let fix_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&fix_repo)
        .args(["--fix", "--staged-sandbox", "--no-shared-cas", "--json"])
        .output()
        .unwrap();
    assert!(fix_run.status.success(), "fix run failed: {}", String::from_utf8_lossy(&fix_run.stderr));
    assert!(
        fix_repo.join("healed.txt").is_file(),
        "--fix must suppress global --staged-sandbox for non-annotated fixers so they edit the real working tree"
    );

    // 5. Partial staging with built-in index-only commands MUST keep `worktree_clean = true`!
    let partial_repo = temp.path().join("partial-repo");
    fs::create_dir_all(partial_repo.join("workflows")).unwrap();
    fs::create_dir_all(partial_repo.join("src")).unwrap();
    git(&partial_repo, &["init", "-q"]);
    let builtin_only_wf = make_wf("index-only-clean", "lattice pre-commit hygiene --ban-secrets --json", "");
    fs::write(partial_repo.join("workflows/pre-commit.ncl"), &builtin_only_wf).unwrap();
    fs::write(partial_repo.join("src/app.rs"), "pub fn staged() {}\n").unwrap();
    git(&partial_repo, &["add", "workflows/pre-commit.ncl", "src/app.rs"]);
    // Create an unstaged edit on the staged file (partial staging!).
    fs::write(partial_repo.join("src/app.rs"), "pub fn unstaged_dirty() {}\n").unwrap();
    let partial_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&partial_repo)
        .args(["--no-shared-cas", "--json"])
        .output()
        .unwrap();
    assert!(
        partial_run.status.success(),
        "partial staging index-only run failed: {}",
        String::from_utf8_lossy(&partial_run.stderr)
    );
    let partial_json: serde_json::Value = serde_json::from_slice(&partial_run.stdout).unwrap();
    let receipt_path = partial_json["workflow_run"]["receipt_path"].as_str().expect("receipt_path");
    let receipt: serde_json::Value = serde_json::from_str(&fs::read_to_string(receipt_path).unwrap()).unwrap();
    assert_eq!(
        receipt["worktree_clean"], true,
        "built-in index-only command must not poison worktree_clean under partial staging: {receipt}"
    );

    // 6. `mneme-ingest` CLI skips gracefully when `mneme` is absent from PATH.
    let ingest_store = temp.path().join("ingest-store");
    fs::create_dir_all(ingest_store.join("mneme-observations")).unwrap();
    let ingest_out = lattice_cmd()
        .args(["pre-commit", "mneme-ingest", "--store"])
        .arg(&ingest_store)
        .arg("--json")
        .env("PATH", temp.path().join("empty-bin"))
        .output()
        .unwrap();
    assert!(
        ingest_out.status.success(),
        "mneme-ingest must exit 0 gracefully when mneme missing: {}",
        String::from_utf8_lossy(&ingest_out.stderr)
    );
    let ingest_json: serde_json::Value = serde_json::from_slice(&ingest_out.stdout).unwrap();
    assert_eq!(ingest_json["schema"], "lattice.pre-commit-mneme-ingest.v1");
    assert_eq!(ingest_json["status"], "skipped");

    // 7. Failing run deletes stale shared CAS receipt!
    let cas_del_repo = temp.path().join("cas-del-repo");
    let cas_del_dir = temp.path().join("cas-del");
    let toggle_flag = temp.path().join("fail-now.flag");
    fs::create_dir_all(cas_del_repo.join("workflows")).unwrap();
    git(&cas_del_repo, &["init", "-q"]);
    let toggle_wf = make_wf("cas-delete-stale-test", &format!("test ! -f '{}'", toggle_flag.display()), "");
    fs::write(cas_del_repo.join("workflows/pre-commit.ncl"), &toggle_wf).unwrap();
    git(&cas_del_repo, &["add", "workflows/pre-commit.ncl"]);
    git(&cas_del_repo, &["commit", "-q", "-m", "init cas delete test"]);
    let pass_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&cas_del_repo)
        .args(["--shared-cas"])
        .arg(&cas_del_dir)
        .arg("--json")
        .output()
        .unwrap();
    assert!(pass_out.status.success());
    let wt_cas_del = temp.path().join("wt-cas-del");
    git(&cas_del_repo, &[
        "worktree",
        "add",
        "-q",
        "--detach",
        wt_cas_del.to_str().unwrap(),
        "HEAD",
    ]);
    // Verify receipt passes via shared CAS before failure.
    assert!(
        lattice_cmd()
            .args(["pre-commit", "verify-receipt", "--repo"])
            .arg(&wt_cas_del)
            .args(["--shared-cas"])
            .arg(&cas_del_dir)
            .output()
            .unwrap()
            .status
            .success()
    );
    // Flip flag so next run fails with `--no-cache` -> MUST delete stale CAS receipt too!
    fs::write(&toggle_flag, "1").unwrap();
    let fail_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&cas_del_repo)
        .args(["--no-cache", "--shared-cas"])
        .arg(&cas_del_dir)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    assert!(
        !lattice_cmd()
            .args(["pre-commit", "verify-receipt", "--repo"])
            .arg(&wt_cas_del)
            .args(["--shared-cas"])
            .arg(&cas_del_dir)
            .output()
            .unwrap()
            .status
            .success(),
        "stale shared CAS receipt must be deleted after a failing run"
    );
}

#[cfg(unix)]
#[test]
fn pre_commit_daemon_propagates_errors_invalidates_json_assets_and_ingests_mneme_async() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;

    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("workflows")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);

    let wf_with_json_import = r#"
let cfg = import "config.json" in
{
  meta = {
    name = cfg.name,
    description = "Daemon JSON import cache invalidation & async mneme ingest test",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "hygiene-gate",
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
      command = "lattice pre-commit hygiene --ban-secrets --json",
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
    fs::write(repo.join("workflows/config.json"), r#"{"name": "wf-v1"}"#).unwrap();
    fs::write(repo.join("workflows/pre-commit.ncl"), wf_with_json_import).unwrap();
    fs::write(repo.join("src/ok.txt"), "clean\n").unwrap();
    git(&repo, &["add", "workflows/config.json", "workflows/pre-commit.ncl", "src/ok.txt"]);

    let sock_path = temp.path().join("guardd-harden.sock");
    let mut daemon = lattice_cmd()
        .args(["pre-commit", "daemon", "--socket"])
        .arg(&sock_path)
        .args(["--idle-secs", "60"])
        .spawn()
        .expect("spawn lattice-guardd");

    let mut ready = false;
    for _ in 0..100 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "daemon failed to bind");

    // 1. Cold run with config.json = wf-v1.
    let r1 = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&sock_path)
        .args(["--no-shared-cas", "--json"])
        .output()
        .unwrap();
    assert!(r1.status.success(), "r1 failed: {}", String::from_utf8_lossy(&r1.stderr));
    let j1: serde_json::Value = serde_json::from_slice(&r1.stdout).unwrap();
    assert_eq!(j1["used_daemon"], true);
    assert_eq!(j1["workflow_run"]["workflow_name"], "wf-v1");

    // 2. Stage edit to `workflows/config.json` -> MUST invalidate daemon Step 2 workflow cache!
    fs::write(repo.join("workflows/config.json"), r#"{"name": "wf-v2"}"#).unwrap();
    git(&repo, &["add", "workflows/config.json"]);
    let r2 = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&sock_path)
        .args(["--no-shared-cas", "--json"])
        .output()
        .unwrap();
    assert!(r2.status.success(), "r2 failed: {}", String::from_utf8_lossy(&r2.stderr));
    let j2: serde_json::Value = serde_json::from_slice(&r2.stdout).unwrap();
    assert_eq!(j2["used_daemon"], true);
    assert_eq!(
        j2["workflow_run"]["workflow_name"], "wf-v2",
        "staged JSON asset change must invalidate daemon workflow cache: {j2}"
    );
    assert_eq!(j2["daemon_cache_hit"], false);

    // 3. Request targeting nonexistent explicit workflow -> daemon returns ok=false and client returns
    //    error directly!
    let err_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&sock_path)
        .args(["--workflow", "workflows/does-not-exist.ncl", "--no-shared-cas"])
        .output()
        .unwrap();
    assert!(!err_out.status.success());
    let err_stderr = String::from_utf8_lossy(&err_out.stderr);
    assert!(
        err_stderr.contains("pre-commit workflow not found"),
        "expected daemon error propagated directly: {err_stderr}"
    );

    // 4. Failing run with LATTICE_MNEME_INGEST=1 triggers detached background Mneme ingestion!
    let fake_bin = temp.path().join("fake-bin");
    let fake_vault = temp.path().join("fake-vault");
    let ingest_marker = temp.path().join("ingested.marker");
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(&fake_vault).unwrap();
    fs::write(fake_vault.join("ledger.sqlite3"), b"sqlite").unwrap();
    let fake_mneme = fake_bin.join("mneme");
    fs::write(&fake_mneme, format!("#!/bin/sh\necho \"$*\" > '{}'\nexit 0\n", ingest_marker.display())).unwrap();
    fs::set_permissions(&fake_mneme, fs::Permissions::from_mode(0o755)).unwrap();

    let fake_aws = concat!("AK", "IA0123456789ABCDEF");
    fs::write(repo.join("src/secret.txt"), format!("k={fake_aws}\n")).unwrap();
    git(&repo, &["add", "src/secret.txt"]);
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let combined_path = format!("{}:{orig_path}", fake_bin.display());

    let fail_ingest = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--daemon-socket"])
        .arg(&sock_path)
        .args(["--no-shared-cas", "--json"])
        .env("PATH", &combined_path)
        .env("MNEME_VAULT", &fake_vault)
        .env("LATTICE_MNEME_INGEST", "1")
        .output()
        .unwrap();
    assert!(!fail_ingest.status.success());

    // Poll briefly for detached background ingest thread to invoke fake `mneme lab ingest`.
    let mut ingested = false;
    for _ in 0..80 {
        if ingest_marker.is_file() {
            ingested = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ingested, "lattice-guardd with LATTICE_MNEME_INGEST=1 must asynchronously invoke mneme lab ingest");
    let logged = fs::read_to_string(&ingest_marker).unwrap();
    assert!(logged.contains("lab ingest"), "unexpected mneme args: {logged}");

    let _ = daemon.kill();
    let _ = daemon.wait();
}

#[test]
fn pre_commit_lazy_shadow_worktree_skips_sync_when_skipped_or_cached_and_syncs_on_miss() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path();
    fs::create_dir_all(repo.join("workflows")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    git(repo, &["init", "-q"]);

    let routed_shadow_wf = r#"{
  meta = {
    name = "lazy-shadow-test",
    description = "Verify LATTICE_STAGED_WORKTREE=1 syncs lazily only on actual cache-miss execution",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "classify",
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
      x = 200,
      y = 0,
      input_ports = [{ id = 20, label = "input", type_tag = "string" }],
      output_ports = [
        { id = 21, label = "run", type_tag = "string" },
        { id = 22, label = "skip", type_tag = "string" },
      ],
    },
    {
      id = 3,
      label = "shadow-rs-check",
      x = 400,
      y = 0,
      input_ports = [{ id = 30, label = "trigger", type_tag = "string" }],
      output_ports = [
        { id = 31, label = "stdout", type_tag = "string" },
        { id = 32, label = "stderr", type_tag = "string" },
        { id = 33, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 4,
      label = "join-all",
      x = 600,
      y = 0,
      input_ports = [
        { id = 40, label = "rs", type_tag = "string" },
        { id = 41, label = "skip", type_tag = "string" },
      ],
      output_ports = [{ id = 42, label = "output", type_tag = "any" }],
    },
  ],
  edges = [
    { source = 11, target = 20 },
    { source = 21, target = 30 },
    { source = 31, target = 40 },
    { source = 22, target = 41 },
  ],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "lattice pre-commit classify --rule rs=src/ --json",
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
        { label = "run", predicate = "json_eq:/has_rs=true" },
        { label = "skip", predicate = "json_eq:/has_rs=false" },
      ],
    },
    {
      node_id = 3,
      kind = "shell",
      command = "test -n \"$LATTICE_SHADOW_WORKTREE_DIR\" && grep -q 'pub fn clean_staged' src/lib.rs && ! grep -q 'BROKEN_WIP' src/lib.rs && echo shadow-ok",
      cwd = [],
      env = [
        { key = "LATTICE_STAGED_WORKTREE", value = "1" },
        { key = "LATTICE_CACHE_SCOPE", value = "src" },
      ],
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
      merge_required_inputs = [],
    },
  ],
}
"#;

    fs::write(repo.join("workflows/pre-commit.ncl"), routed_shadow_wf).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn clean_staged() -> u32 { 1 }\n").unwrap();
    fs::write(repo.join("docs/README.md"), "hello v1\n").unwrap();
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs", "docs/README.md"]);
    git(repo, &["commit", "-q", "-m", "initial"]);

    let shadow_dir = repo.join(".git/lattice-precommit-worktree");
    let shadow_lock = repo.join(".git/lattice-precommit-worktree.lock");

    // 1. Stage ONLY a docs change -> `shadow-rs-check` is SKIPPED -> shadow worktree MUST NOT be
    //    created or synced!
    fs::write(repo.join("docs/README.md"), "hello v2\n").unwrap();
    git(repo, &["add", "docs/README.md"]);
    let skipped_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-shared-cas", "--json"])
        .output()
        .expect("skipped shadow run");
    assert!(
        skipped_run.status.success(),
        "docs-only run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&skipped_run.stdout),
        String::from_utf8_lossy(&skipped_run.stderr),
    );
    let skipped_json: serde_json::Value = serde_json::from_slice(&skipped_run.stdout).unwrap();
    assert_eq!(skipped_json["workflow_run"]["nodes_skipped"], 1);
    assert!(
        !shadow_dir.exists(),
        "skipped LATTICE_STAGED_WORKTREE=1 node must NEVER create {}",
        shadow_dir.display()
    );
    assert!(
        !shadow_lock.exists(),
        "skipped LATTICE_STAGED_WORKTREE=1 node must NEVER touch {}",
        shadow_lock.display()
    );

    // 2. Stage a Rust change AND pollute unstaged working tree with BROKEN_WIP -> cache miss MUST
    //    lazily sync & isolate!
    fs::write(repo.join("src/lib.rs"), "pub fn clean_staged() -> u32 { 2 }\n").unwrap();
    git(repo, &["add", "src/lib.rs"]);
    fs::write(repo.join("src/lib.rs"), "BROKEN_WIP [[[\n").unwrap();

    let miss_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-shared-cas", "--json"])
        .output()
        .expect("cache-miss shadow run");
    assert!(
        miss_run.status.success(),
        "cache-miss shadow run must isolate from BROKEN_WIP: stdout={} stderr={}",
        String::from_utf8_lossy(&miss_run.stdout),
        String::from_utf8_lossy(&miss_run.stderr),
    );
    let miss_json: serde_json::Value = serde_json::from_slice(&miss_run.stdout).unwrap();
    assert_eq!(miss_json["workflow_run"]["cache_hits"], 0);
    assert!(
        shadow_dir.is_dir(),
        "cache-miss LATTICE_STAGED_WORKTREE=1 node must lazily materialize shadow worktree"
    );

    // 3. Delete the shadow directory and re-run on the SAME staged tree -> cache HIT must NOT recreate
    //    shadow dir!
    fs::remove_dir_all(&shadow_dir).unwrap();
    let _ = fs::remove_file(&shadow_lock);
    let hit_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .args(["--no-shared-cas", "--json"])
        .output()
        .expect("cache-hit shadow run");
    assert!(
        hit_run.status.success(),
        "cache-hit shadow run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&hit_run.stdout),
        String::from_utf8_lossy(&hit_run.stderr),
    );
    let hit_json: serde_json::Value = serde_json::from_slice(&hit_run.stdout).unwrap();
    assert!(
        hit_json["workflow_run"]["cache_hits"].as_u64().unwrap_or(0) >= 1,
        "repeat run on same staged tree must hit cache: {hit_json}"
    );
    assert!(!shadow_dir.exists(), "cache-hit LATTICE_STAGED_WORKTREE=1 node must NEVER recreate shadow worktree");
}

#[test]
fn pre_commit_v5_signed_receipts_proof_attest_cas_share_pull_and_failure_bao_evidence() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let state_home = temp.path().join("xdg-state");
    let cas_a = temp.path().join("cas-a");
    let cas_b = temp.path().join("cas-b");
    fs::create_dir_all(repo.join("workflows")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);

    let wf = VALID_WORKFLOW.replace(
        "      command = \"echo ok\",",
        "      command = \"if [ -f .git/fail-v5 ]; then echo 'V5_FAIL_LOG_LINE' >&2; exit 1; fi; echo v5-ok\",",
    );
    fs::write(repo.join("workflows/pre-commit.ncl"), wf).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn v5() -> u32 { 5 }\n").unwrap();
    git(&repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);
    git(&repo, &["commit", "-q", "-m", "v5 init"]);

    // 1. Passing run auto-signs receipt in-process with Ed25519 + Bao root!
    let pass_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--shared-cas"])
        .arg(&cas_a)
        .arg("--json")
        .output()
        .expect("v5 pass run");
    assert!(
        pass_out.status.success(),
        "v5 pass run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr),
    );
    let pass_json: serde_json::Value = serde_json::from_slice(&pass_out.stdout).unwrap();
    let receipt_path =
        std::path::PathBuf::from(pass_json["workflow_run"]["receipt_path"].as_str().expect("receipt_path"));
    let receipt_json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt_json["signature_alg"], "ed25519-blake3-v1");
    let pubkey_hex = receipt_json["signer_pubkey_hex"].as_str().expect("signer_pubkey_hex").to_owned();
    assert_eq!(pubkey_hex.len(), 64);
    assert_eq!(receipt_json["ed25519_signature_hex"].as_str().unwrap().len(), 128);
    assert_eq!(receipt_json["bao_root_blake3"].as_str().unwrap().len(), 64);

    // 2. `verify-receipt --require-signed --trusted-pubkey <pubkey>` passes; wrong pubkey fails closed!
    let verify_ok = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&repo)
        .args(["--require-signed", "--trusted-pubkey", &pubkey_hex, "--json"])
        .output()
        .expect("verify-receipt signed");
    assert!(
        verify_ok.status.success(),
        "verify-receipt --require-signed failed: stdout={} stderr={}",
        String::from_utf8_lossy(&verify_ok.stdout),
        String::from_utf8_lossy(&verify_ok.stderr),
    );
    let verify_json: serde_json::Value = serde_json::from_slice(&verify_ok.stdout).unwrap();
    assert_eq!(verify_json["verified"], true);
    assert_eq!(verify_json["signed"], true);
    assert_eq!(verify_json["signature_verified"], true);
    assert_eq!(verify_json["signer_pubkey_hex"], pubkey_hex);

    let wrong_pubkey = "0".repeat(64);
    let verify_untrusted = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&repo)
        .args(["--require-signed", "--trusted-pubkey", &wrong_pubkey, "--json"])
        .output()
        .expect("verify-receipt untrusted");
    assert!(!verify_untrusted.status.success(), "verify-receipt must fail closed on untrusted pubkey");

    // 3. `proof-attest --sign --require-signed --json` emits signed_envelope!
    let attest_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "proof-attest", "--repo"])
        .arg(&repo)
        .args(["--sign", "--require-signed", "--json"])
        .output()
        .expect("proof-attest --sign");
    assert!(
        attest_out.status.success(),
        "proof-attest --sign failed: stdout={} stderr={}",
        String::from_utf8_lossy(&attest_out.stdout),
        String::from_utf8_lossy(&attest_out.stderr),
    );
    let attest_json: serde_json::Value = serde_json::from_slice(&attest_out.stdout).unwrap();
    assert_eq!(attest_json["verified"], true);
    assert_eq!(attest_json["signed_envelope"]["schema"], "lattice.pre-commit-signed-proof.v1");
    assert_eq!(attest_json["signed_envelope"]["signer_pubkey_hex"], pubkey_hex);

    // 4. `cas-share --no-serve --sign` -> `cas-pull --require-signed --trusted-pubkey` into fresh CAS
    //    B!
    let bundle_out = temp.path().join("shared-v5.bundle.json");
    let share_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "cas-share", "--cas-dir"])
        .arg(&cas_a)
        .args(["--out"])
        .arg(&bundle_out)
        .args(["--no-serve", "--sign", "--json"])
        .output()
        .expect("cas-share");
    assert!(
        share_out.status.success(),
        "cas-share failed: stdout={} stderr={}",
        String::from_utf8_lossy(&share_out.stdout),
        String::from_utf8_lossy(&share_out.stderr),
    );
    let share_json: serde_json::Value = serde_json::from_slice(&share_out.stdout).unwrap();
    assert_eq!(share_json["schema"], "lattice.pre-commit-cas-share.v1");
    assert_eq!(share_json["signed"], true);
    let bao_root = share_json["bao_root_blake3"].as_str().expect("bao_root");

    let pull_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "cas-pull"])
        .arg(&bundle_out)
        .args(["--cas-dir"])
        .arg(&cas_b)
        .args([
            "--require-signed",
            "--trusted-pubkey",
            &pubkey_hex,
            "--expected-bao-root",
            bao_root,
            "--json",
        ])
        .output()
        .expect("cas-pull");
    assert!(
        pull_out.status.success(),
        "cas-pull failed: stdout={} stderr={}",
        String::from_utf8_lossy(&pull_out.stdout),
        String::from_utf8_lossy(&pull_out.stderr),
    );
    let pull_json: serde_json::Value = serde_json::from_slice(&pull_out.stdout).unwrap();
    assert_eq!(pull_json["schema"], "lattice.pre-commit-cas-pull.v1");
    assert_eq!(pull_json["verification"]["bao_verified"], true);
    assert_eq!(pull_json["verification"]["signature_verified"], true);
    assert!(
        pull_json["import"]["imported_receipts"].as_u64().unwrap_or(0) >= 1,
        "cas-pull must import verified receipts into cas_b: {pull_json}"
    );

    // 5. Tampering with a signed receipt on disk MUST cause `verify-receipt` to fail closed!
    let mut tampered_receipt = receipt_json.clone();
    tampered_receipt["passed_nodes"] = serde_json::json!(["forged-gate"]);
    fs::write(&receipt_path, serde_json::to_string_pretty(&tampered_receipt).unwrap()).unwrap();
    let verify_tampered = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&repo)
        .arg("--json")
        .output()
        .expect("verify tampered receipt");
    assert!(
        !verify_tampered.status.success(),
        "tampered signed receipt must fail closed even without --require-signed"
    );

    // 6. Trigger Step 2 failure -> `incidents/last-failure.json` attaches `bao_evidence` over `0600`
    //    log!
    fs::write(repo.join(".git/fail-v5"), "1").unwrap();
    let fail_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .env("LATTICE_NO_MANTLE_CAS", "1")
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--no-cache", "--no-shared-cas", "--json"])
        .output()
        .expect("trigger v5 failure");
    assert!(!fail_out.status.success());
    let fail_json: serde_json::Value = serde_json::from_slice(&fail_out.stdout).unwrap();
    let incident_path = fail_json["workflow_run"]["incident_path"].as_str().expect("incident_path");
    let incident: serde_json::Value = serde_json::from_str(&fs::read_to_string(incident_path).unwrap()).unwrap();
    let bao = &incident["bao_evidence"];
    assert_eq!(bao["schema"], "lattice.pre-commit-failure-bao-evidence.v1");
    let log_artifact = Path::new(bao["artifact_path"].as_str().expect("artifact_path"));
    let manifest_file = Path::new(bao["manifest_path"].as_str().expect("manifest_path"));
    assert!(log_artifact.is_file(), "failure log artifact must exist");
    assert!(manifest_file.is_file(), "Bao manifest file must exist");
    assert!(fs::read_to_string(log_artifact).unwrap().contains("V5_FAIL_LOG_LINE"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(log_artifact).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(manifest_file).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn pre_commit_v5_hardening_c1_c2_c3_h6_h8_regressions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let victim_state = temp.path().join("victim-xdg-state");
    let empty_state = temp.path().join("empty-xdg-state");
    let attacker_state = temp.path().join("attacker-xdg-state");
    let cas_a = temp.path().join("cas-a");
    let cas_b = temp.path().join("cas-b");
    fs::create_dir_all(repo.join("workflows")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);

    // Workflow that can emit >20 KiB failure log to verify H6 preview_slice_range == 0:16384.
    let wf = VALID_WORKFLOW.replace(
        "      command = \"echo ok\",",
        "      command = \"if [ -f .git/fail-big ]; then head -c 20000 /dev/zero | tr '\\\\0' 'Z' >&2; exit 1; fi; echo v5-harden-ok\",",
    );
    fs::write(repo.join("workflows/pre-commit.ncl"), wf).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn harden() -> u32 { 1 }\n").unwrap();
    git(&repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);
    git(&repo, &["commit", "-q", "-m", "v5 harden init"]);

    // C2: Non-strict (--no-strict) and --no-sim runs MUST NOT sign receipts!
    let no_strict = lattice_cmd()
        .env("XDG_STATE_HOME", &victim_state)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--no-strict", "--no-cache", "--no-shared-cas", "--json"])
        .output()
        .expect("no-strict run");
    assert!(no_strict.status.success());
    let no_strict_json: serde_json::Value = serde_json::from_slice(&no_strict.stdout).unwrap();
    let receipt_path =
        std::path::PathBuf::from(no_strict_json["workflow_run"]["receipt_path"].as_str().expect("receipt_path"));
    let no_strict_receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert!(
        no_strict_receipt.get("ed25519_signature_hex").is_none(),
        "non-strict receipt MUST NOT be signed: {no_strict_receipt}"
    );

    // Clean strict run with victim key creates a valid signed receipt in both local store and cas_a.
    let pass_out = lattice_cmd()
        .env("XDG_STATE_HOME", &victim_state)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--no-cache", "--shared-cas"])
        .arg(&cas_a)
        .arg("--json")
        .output()
        .expect("clean strict run");
    assert!(pass_out.status.success());
    let valid_receipt_raw = fs::read_to_string(&receipt_path).unwrap();
    let valid_receipt: serde_json::Value = serde_json::from_str(&valid_receipt_raw).unwrap();
    let victim_pubkey = valid_receipt["signer_pubkey_hex"].as_str().expect("victim pubkey").to_owned();
    assert_eq!(
        valid_receipt["timestamp_epoch_secs"], valid_receipt["signed_at_epoch_secs"],
        "C2: timestamp_epoch_secs must equal signed_at_epoch_secs"
    );

    // C1a: verify-receipt --require-signed with NO --trusted-pubkey and NO local key (empty
    // XDG_STATE_HOME) MUST FAIL CLOSED and MUST NOT auto-create a key!
    let verify_no_trust = lattice_cmd()
        .env("XDG_STATE_HOME", &empty_state)
        .env_remove("LATTICE_TRUSTED_PUBKEYS")
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&repo)
        .args(["--no-shared-cas", "--require-signed", "--json"])
        .output()
        .expect("verify no trust");
    assert!(
        !verify_no_trust.status.success(),
        "C1: --require-signed with empty trust allowlist must fail closed: {}",
        String::from_utf8_lossy(&verify_no_trust.stdout)
    );
    assert!(
        !empty_state.join("lattice/precommit-signing-key.ed25519").exists(),
        "C1: verify-receipt must NEVER auto-create a signing key"
    );

    // C1b: Key-substitution forgery! Attacker signs a valid receipt with attacker's key;
    // victim runs `verify-receipt --require-signed` (no --trusted-pubkey) -> defaults to victim's
    // local host key and REJECTS attacker's key!
    let attacker_run = lattice_cmd()
        .env("XDG_STATE_HOME", &attacker_state)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--no-cache", "--no-shared-cas", "--json"])
        .output()
        .expect("attacker signed run");
    assert!(attacker_run.status.success());
    let verify_rejects_attacker = lattice_cmd()
        .env("XDG_STATE_HOME", &victim_state)
        .env_remove("LATTICE_TRUSTED_PUBKEYS")
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&repo)
        .args(["--no-shared-cas", "--require-signed", "--json"])
        .output()
        .expect("victim rejects attacker");
    assert!(
        !verify_rejects_attacker.status.success(),
        "C1: attacker-signed receipt MUST fail closed under victim's --require-signed!"
    );

    // Restore victim's valid signed receipt and verify tampering ANY C2 field fails closed!
    fs::write(&receipt_path, &valid_receipt_raw).unwrap();
    for (field, tampered_val) in [
        (
            "timestamp_epoch_secs",
            serde_json::json!(valid_receipt["timestamp_epoch_secs"].as_u64().unwrap() + 1),
        ),
        ("skipped_nodes", serde_json::json!(["tampered-skip"])),
    ] {
        let mut tampered = valid_receipt.clone();
        tampered[field] = tampered_val;
        fs::write(&receipt_path, serde_json::to_string_pretty(&tampered).unwrap()).unwrap();
        let res = lattice_cmd()
            .env("XDG_STATE_HOME", &victim_state)
            .args(["pre-commit", "verify-receipt", "--repo"])
            .arg(&repo)
            .args(["--no-shared-cas", "--require-signed", "--json"])
            .output()
            .expect("verify tampered field");
        assert!(
            !res.status.success(),
            "C2: tampering '{field}' on signed receipt MUST fail closed: {}",
            String::from_utf8_lossy(&res.stdout)
        );
    }

    // H8: Stale unsigned local receipt under --require-signed MUST fall back to valid signed CAS
    // receipt!
    let mut unsigned_local = valid_receipt.clone();
    let obj = unsigned_local.as_object_mut().unwrap();
    obj.remove("signature_alg");
    obj.remove("signer_pubkey_hex");
    obj.remove("ed25519_signature_hex");
    obj.remove("bao_root_blake3");
    obj.remove("signed_at_epoch_secs");
    obj.remove("aspen_signed_path");
    fs::write(&receipt_path, serde_json::to_string_pretty(&unsigned_local).unwrap()).unwrap();

    let fallback_ok = lattice_cmd()
        .env("XDG_STATE_HOME", &victim_state)
        .args(["pre-commit", "verify-receipt", "--repo"])
        .arg(&repo)
        .args(["--shared-cas"])
        .arg(&cas_a)
        .args(["--require-signed", "--trusted-pubkey", &victim_pubkey, "--json"])
        .output()
        .expect("local->cas fallback");
    assert!(
        fallback_ok.status.success(),
        "H8: stale unsigned local receipt must fall back to valid signed CAS receipt: stdout={} stderr={}",
        String::from_utf8_lossy(&fallback_ok.stdout),
        String::from_utf8_lossy(&fallback_ok.stderr)
    );

    // C3 LIVE TEST: cas-share --sign --no-serve --out a.json -> copy ONLY a.json to b.json (NO
    // sidecar!) -> cas-pull b.json --require-signed --trusted-pubkey <pk> PASSES and imports
    // cleanly into cas_b!
    let bundle_a = temp.path().join("a.json");
    let bundle_b = temp.path().join("b.json");
    let share_out = lattice_cmd()
        .env("XDG_STATE_HOME", &victim_state)
        .args(["pre-commit", "cas-share", "--cas-dir"])
        .arg(&cas_a)
        .args(["--sign", "--no-serve", "--out"])
        .arg(&bundle_a)
        .arg("--json")
        .output()
        .expect("cas-share a.json");
    assert!(
        share_out.status.success(),
        "cas-share failed: stdout={} stderr={}",
        String::from_utf8_lossy(&share_out.stdout),
        String::from_utf8_lossy(&share_out.stderr)
    );
    fs::copy(&bundle_a, &bundle_b).expect("copy only a.json -> b.json with zero sidecars");
    assert!(!bundle_b.with_extension("json.sig.json").exists());

    let pull_b = lattice_cmd()
        .env("XDG_STATE_HOME", &empty_state)
        .args(["pre-commit", "cas-pull"])
        .arg(&bundle_b)
        .args(["--cas-dir"])
        .arg(&cas_b)
        .args(["--require-signed", "--trusted-pubkey", &victim_pubkey, "--json"])
        .output()
        .expect("cas-pull b.json");
    assert!(
        pull_b.status.success(),
        "C3: self-contained signed bundle b.json (no sidecar) must pass cas-pull --require-signed: stdout={} stderr={}",
        String::from_utf8_lossy(&pull_b.stdout),
        String::from_utf8_lossy(&pull_b.stderr)
    );
    let pull_b_json: serde_json::Value = serde_json::from_slice(&pull_b.stdout).unwrap();
    assert_eq!(pull_b_json["verification"]["signed"], true);
    assert_eq!(pull_b_json["verification"]["signature_verified"], true);
    assert!(
        pull_b_json["import"]["imported_receipts"].as_u64().unwrap_or(0) >= 1,
        "C3: self-contained signed bundle must unwrap and import receipts: {pull_b_json}"
    );

    // H6: Large (>16 KiB) failure log emits preview_slice_range == "0:16384" that passes
    // verify_bao_slice!
    fs::write(repo.join(".git/fail-big"), "1").unwrap();
    let fail_big = lattice_cmd()
        .env("XDG_STATE_HOME", &victim_state)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--no-cache", "--no-shared-cas", "--json"])
        .output()
        .expect("fail big log");
    assert!(!fail_big.status.success());
    let fail_big_json: serde_json::Value = serde_json::from_slice(&fail_big.stdout).unwrap();
    let incident_path = fail_big_json["workflow_run"]["incident_path"].as_str().expect("incident_path");
    let incident: serde_json::Value = serde_json::from_str(&fs::read_to_string(incident_path).unwrap()).unwrap();
    let bao = &incident["bao_evidence"];
    assert_eq!(bao["preview_slice_range"], "0:16384");
    let log_bytes = fs::read(bao["artifact_path"].as_str().unwrap()).unwrap();
    let manifest: lattice::pre_commit_mesh::BaoChunkManifest =
        serde_json::from_str(&fs::read_to_string(bao["manifest_path"].as_str().unwrap()).unwrap()).unwrap();
    lattice::pre_commit_mesh::verify_bao_slice(&manifest, 0, &log_bytes[..16_384])
        .expect("H6: preview_slice_range 0:16384 must pass verify_bao_slice");
}

#[test]
fn pre_commit_v5_h3_concurrent_shadow_nodes_isolated_and_cleaned() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let state_home = temp.path().join("xdg-state");
    fs::create_dir_all(repo.join("workflows")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);

    let wf = r#"{
  meta = {
    name = "shadow-concurrency-test",
    description = "H3 concurrent shadow isolation",
    created = "2026-12-28T00:00:00Z",
    modified = "2026-12-28T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "shadow_a",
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
      label = "shadow_b",
      x = 200,
      y = 0,
      input_ports = [],
      output_ports = [
        { id = 21, label = "stdout", type_tag = "string" },
        { id = 22, label = "stderr", type_tag = "string" },
        { id = 23, label = "exit", type_tag = "exitcode" },
      ],
    },
  ],
  edges = [],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "test ! -e .polluted_by_b && grep -q 'CLEAN_STAGED_VALUE' src/lib.rs && echo dirty > .polluted_by_a && echo MUTATED > src/lib.rs && sleep 0.15",
      cwd = [],
      env = [
        { key = "LATTICE_STAGED_WORKTREE", value = "1" },
      ],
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
      kind = "shell",
      command = "test ! -e .polluted_by_a && grep -q 'CLEAN_STAGED_VALUE' src/lib.rs && echo dirty > .polluted_by_b && echo MUTATED > src/lib.rs && sleep 0.15",
      cwd = [],
      env = [
        { key = "LATTICE_STAGED_WORKTREE", value = "1" },
      ],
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
    fs::write(repo.join("workflows/pre-commit.ncl"), wf).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub const MARKER: &str = \"CLEAN_STAGED_VALUE\";\n").unwrap();
    git(&repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);
    git(&repo, &["commit", "-q", "-m", "h3 init"]);

    let out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--jobs", "4", "--no-cache", "--no-shared-cas", "--no-daemon", "--json"])
        .output()
        .expect("h3 concurrent shadow run");
    assert!(
        out.status.success(),
        "H3: concurrent shadow nodes must be serialized & cleaned between runs: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn pre_commit_fix_preserves_explicit_node_staged_worktree_and_blocks_toctou() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let state_home = temp.path().join("state");
    fs::create_dir_all(repo.join("workflows")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);

    // Part A: Read-only verification node with `LATTICE_STAGED_WORKTREE=1` under `--fix` when
    // `T_old == T_new` (Pass 2 does not run). Stage `BAD`, overwrite working tree with `GOOD`
    // without `git add`, and assert `--fix` FAILS CLOSED by observing staged `BAD`.
    let observed_path = temp.path().join("observed-staged.txt");
    let wf_toctou = format!(
        r#"{{
  meta = {{
    name = "r2-p0-1-fix-shadow-toctou",
    description = "Read-only LATTICE_STAGED_WORKTREE=1 node must inspect staged index even under --fix",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "verify_staged",
      x = 0,
      y = 0,
      input_ports = [],
      output_ports = [
        {{ id = 11, label = "stdout", type_tag = "string" }},
        {{ id = 12, label = "stderr", type_tag = "string" }},
        {{ id = 13, label = "exit", type_tag = "exitcode" }},
      ],
    }},
  ],
  edges = [],
  configs = [
    {{
      node_id = 1,
      kind = "shell",
      command = "cp src/target.txt '{observed}' && grep -qx 'GOOD' src/target.txt",
      cwd = [],
      env = [
        {{ key = "LATTICE_STAGED_WORKTREE", value = "1" }},
      ],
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
    }},
  ],
}}
"#,
        observed = observed_path.display()
    );
    fs::write(repo.join("workflows/pre-commit.ncl"), &wf_toctou).unwrap();
    fs::write(repo.join("src/target.txt"), "BAD\n").unwrap();
    git(&repo, &["add", "workflows/pre-commit.ncl", "src/target.txt"]);
    // Overwrite working tree with GOOD without staging (classic staged-vs-worktree TOCTOU).
    fs::write(repo.join("src/target.txt"), "GOOD\n").unwrap();

    let toctou_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--fix", "--no-shared-cas", "--no-daemon", "--json"])
        .output()
        .expect("run pre-commit --fix with staged BAD and worktree GOOD");
    assert!(
        !toctou_out.status.success(),
        "R2-P0-1: --fix with T_old==T_new must fail closed when staged blob is BAD even if worktree is GOOD: stdout={} stderr={}",
        String::from_utf8_lossy(&toctou_out.stdout),
        String::from_utf8_lossy(&toctou_out.stderr)
    );
    let toctou_json: serde_json::Value = serde_json::from_slice(&toctou_out.stdout).unwrap();
    assert_eq!(toctou_json["status"], "fail");
    assert_eq!(
        toctou_json["files"][0]["passed"], true,
        "Step 1 static validation must pass so failure is strictly from verify_staged: {toctou_json}"
    );
    assert_eq!(toctou_json["workflow_run"]["succeeded"], false);
    assert_eq!(toctou_json["workflow_run"]["failed_nodes"][0]["label"], "verify_staged");
    assert_eq!(
        fs::read_to_string(&observed_path).expect("verify_staged must have executed and recorded observed file"),
        "BAD\n",
        "verify_staged must observe staged BAD blob (not worktree GOOD)"
    );

    // Part B: Mixed workflow with non-annotated fixer + explicit `LATTICE_STAGED_WORKTREE=1`
    // read-only verifier under `--fix --staged-sandbox`.
    // Pass 1: fixer runs in real working tree, heals & restages `src/target.txt` (`T_old -> T_new`),
    // and writes untracked `healed.txt` in the real working tree.
    // Pass 2: re-syncs shadow worktree to `T_new`, verifier observes staged `GOOD` and does NOT
    // see untracked `healed.txt` from the live working tree.
    let wf_mixed = r#"{
  meta = {
    name = "r2-p0-1-fix-mixed-shadow",
    description = "Fixer edits real repo while LATTICE_STAGED_WORKTREE=1 verifier stays shadow-isolated across Pass 1 and Pass 2",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "auto_fixer",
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
      label = "shadow_verifier",
      x = 200,
      y = 0,
      input_ports = [
        { id = 20, label = "trigger", type_tag = "string" },
      ],
      output_ports = [
        { id = 21, label = "stdout", type_tag = "string" },
        { id = 22, label = "stderr", type_tag = "string" },
        { id = 23, label = "exit", type_tag = "exitcode" },
      ],
    },
  ],
  edges = [
    { source = 11, target = 20 },
  ],
  configs = [
    {
      node_id = 1,
      kind = "shell",
      command = "if [ \"$LATTICE_PRE_COMMIT_FIX\" = \"1\" ]; then printf 'GOOD\\n' > src/target.txt && git add src/target.txt && printf 'healed\\n' > healed.txt; fi",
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
      kind = "shell",
      command = "test ! -e healed.txt && grep -qx 'GOOD' src/target.txt",
      cwd = [],
      env = [
        { key = "LATTICE_STAGED_WORKTREE", value = "1" },
      ],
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
    fs::write(repo.join("workflows/pre-commit.ncl"), wf_mixed).unwrap();
    fs::write(repo.join("src/target.txt"), "BAD\n").unwrap();
    git(&repo, &["add", "workflows/pre-commit.ncl", "src/target.txt"]);

    let mixed_out = lattice_cmd()
        .env("XDG_STATE_HOME", &state_home)
        .args(["pre-commit", "--repo"])
        .arg(&repo)
        .args(["--fix", "--staged-sandbox", "--no-shared-cas", "--no-daemon", "--json"])
        .output()
        .expect("run mixed --fix --staged-sandbox");
    assert!(
        mixed_out.status.success(),
        "mixed fixer + LATTICE_STAGED_WORKTREE=1 verifier must pass after restaging T_old -> T_new: stdout={} stderr={}",
        String::from_utf8_lossy(&mixed_out.stdout),
        String::from_utf8_lossy(&mixed_out.stderr)
    );
    assert!(
        repo.join("healed.txt").is_file(),
        "non-annotated fixer must execute in real repo working tree even with --fix --staged-sandbox"
    );
    assert_eq!(fs::read_to_string(repo.join("src/target.txt")).unwrap(), "GOOD\n");
}
