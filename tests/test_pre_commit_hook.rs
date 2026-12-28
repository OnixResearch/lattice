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
