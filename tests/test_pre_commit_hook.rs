use std::fs;
use std::path::Path;
use std::process::Command;

fn lattice_bin() -> &'static str {
    env!("CARGO_BIN_EXE_lattice")
}

fn lattice_cmd() -> Command {
    let mut cmd = Command::new(lattice_bin());
    cmd.env_remove("LATTICE_PRE_COMMIT_ACTIVE");
    cmd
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
        format!(
            "let s = import \"./shared.ncl\" in\n{}",
            VALID_WORKFLOW.replace("\"echo ok\"", "s.cmd")
        ),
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

    // 1. First run: executes classify-staged -> route-rs -> check-rs -> merge-settled (skip-rs skipped).
    let run1 = lattice_cmd()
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
    let run2 = lattice_cmd()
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
    let run3 = lattice_cmd()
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

    // 1. Clean staged file + excluded test path containing synthetic host path + binary NUL blob -> PASS.
    let synthetic_host = concat!("/", "home", "/alice/project");
    fs::write(repo.join("tests/fixture.txt"), format!("allowed test path: {synthetic_host}\n"))
        .expect("write fixture");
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

    // 2. Stage host path, PEM secret, AKIA secret, Cargo.lock ssh://, custom regex, and ratchets -> FAIL.
    let synthetic_akia = concat!("AKIA", "0123456789ABCDEF");
    fs::write(
        repo.join("src/lib.rs"),
        format!(
            "#[allow(clippy::all)]\npub unsafe fn bad() {{ let _ = \"{synthetic_host}\"; let _ = \"{synthetic_pem}\"; let _ = \"{synthetic_akia}\"; let _ = \"FoRbIdDeN_BrAnD\"; }}\n"
        ),
    )
    .expect("write bad rs");
    fs::write(
        repo.join("Cargo.lock"),
        "source = \"git+ssh://git@example.com/org/repo.git\"\n",
    )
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
    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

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

    // Run 2: stage unrelated README.md (changes staged_count & full tree, NOT crates/core) -> check-core HITS CACHE!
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
    let run1 = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run1");
    assert!(
        run1.status.success(),
        "run1 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr),
    );
    assert!(!repo.join(".git/fix-mode.marker").exists());
    let r1: serde_json::Value = serde_json::from_slice(&run1.stdout).expect("r1 json");
    let receipt_path = r1["workflow_run"]["receipt_path"]
        .as_str()
        .expect("receipt_path in report");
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
    fs::write(
        repo.join("workflows/pre-commit.ncl"),
        wf.replace("echo rs-skipped", "echo rs-skipped-v2"),
    )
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
        fix_json["workflow_run"]["receipt_path"]
            .as_str()
            .expect("fix receipt path")
            .to_owned()
    };
    git(repo, &["add", "workflows/pre-commit.ncl"]);
    git(repo, &["commit", "-q", "-m", "commit modified workflow"]);
    let new_tree = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "HEAD^{tree}"])
            .output()
            .expect("rev-parse tree")
            .stdout,
    )
    .expect("utf8")
    .trim()
    .to_owned();
    let mut forged_receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&r2_receipt_path).expect("read r2 receipt")).expect("parse");
    forged_receipt["tree_oid"] = serde_json::json!(new_tree);
    let forged_path = repo
        .join(".git/lattice-precommit-store/receipts")
        .join(format!("{new_tree}.json"));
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
    let fail_out = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("run fail");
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

    let deadlocking_wf = ROUTED_PRE_COMMIT_WORKFLOW.replace(
        "merge_policy = \"settled\"",
        "merge_policy = \"all\"",
    );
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
    assert!(
        diag_codes.contains(&"SimDeadlock"),
        "expected SimDeadlock diagnostic, got: {diag_codes:?}"
    );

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
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git output");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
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
        vs_json["reason"]
            .as_str()
            .is_some_and(|r| r.contains("workflow_path")),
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
    let toggle_wf = ROUTED_PRE_COMMIT_WORKFLOW.replace(
        "echo rs-ok",
        "if [ -f .git/force-fail ]; then echo forced-fail >&2; exit 1; fi; echo rs-ok",
    );
    fs::write(repo.join("workflows/pre-commit.ncl"), &toggle_wf).expect("write toggle wf");
    fs::write(repo.join("src/lib.rs"), "pub fn ok2() -> u32 { 2 }\n").expect("write rs2");
    git(repo, &["add", "workflows/pre-commit.ncl", "src/lib.rs"]);
    let pass_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("pass run");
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

    let old_receipt = repo
        .join(".git/lattice-precommit-store/receipts")
        .join(format!("{tree_old}.json"));
    let new_receipt = repo
        .join(".git/lattice-precommit-store/receipts")
        .join(format!("{tree_new}.json"));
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

    // 1. Pure rename (R100): classify must trigger BOTH old and new rules, and hygiene must scan renamed destination!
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
    assert!(
        !hygiene_mv.status.success(),
        "pure rename R100 of secret-bearing file must be caught by hygiene"
    );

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
        std::os::unix::fs::symlink(
            concat!("/", "home", "/alice/secret"),
            repo.join("src/link_target.txt"),
        )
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
        violations
            .iter()
            .any(|v| v["rule"] == "ban-secrets" && v["path"] == "src/disguised.png"),
        "UTF-8 secret disguised as .png must be caught: {h_json}"
    );
    #[cfg(unix)]
    assert!(
        violations
            .iter()
            .any(|v| v["rule"] == "ban-host-paths" && v["path"] == "src/link_target.txt"),
        "type-changed symlink (T) must be scanned: {h_json}"
    );
    let clippy_count = violations
        .iter()
        .filter(|v| v["rule"] == "ratchet-allow-clippy")
        .count();
    let unsafe_count = violations
        .iter()
        .filter(|v| v["rule"] == "ratchet-unsafe")
        .count();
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

    // 1. Introduce unstaged edit INSIDE crates/core -> dirty key, no clean cache write, worktree_clean=false!
    fs::write(repo.join("crates/core/lib.rs"), "pub fn v1_dirty() {}\n").expect("dirty core");
    let dirty_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("dirty run");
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

    // 2. Restore crates/core/lib.rs to match staged index (clean!) -> MUST NOT hit cache from dirty run!
    git(repo, &["checkout", "--", "crates/core/lib.rs"]);
    let clean_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("clean run");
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

    // 3. Add an UNRELATED dirty unstaged file outside crates/core -> MUST still hit cache & keep worktree_clean=true!
    fs::write(repo.join("UNRELATED_DIRTY.md"), "pre-existing dirty file\n").expect("unrelated dirty");
    let unrelated_run = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("unrelated run");
    assert!(unrelated_run.status.success());
    let unrelated_json: serde_json::Value =
        serde_json::from_slice(&unrelated_run.stdout).expect("unrelated json");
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

    // 2. Stage a broken workflow containing synthetic secrets -> Step 1 fails AND writes scrubbed 0600 incident!
    let synthetic_akia = concat!("AKIA", "0123456789ABCDEF");
    let synthetic_ghp = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz123456");
    fs::write(
        repo.join("workflows/broken.ncl"),
        format!("{{ broken_{synthetic_akia}_{synthetic_ghp} = [\n"),
    )
    .expect("write broken wf");
    git(repo, &["add", "workflows/broken.ncl"]);

    let step1_fail = lattice_cmd()
        .args(["pre-commit", "--repo"])
        .arg(repo)
        .arg("--json")
        .output()
        .expect("step1 fail");
    assert!(!step1_fail.status.success());

    let incident_path = repo.join(".git/lattice-precommit-store/incidents/last-failure.json");
    assert!(incident_path.is_file(), "Step 1 failure must write incidents/last-failure.json");
    let incident_raw = fs::read_to_string(&incident_path).expect("read incident");
    assert!(!incident_raw.contains(synthetic_akia), "AKIA must be scrubbed: {incident_raw}");
    assert!(!incident_raw.contains(synthetic_ghp), "ghp_ must be scrubbed: {incident_raw}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&incident_path)
            .expect("stat incident")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "incident file permissions must be 0600, got {:o}", mode);
    }

    // 3. Step 2 static-load failure whose error includes secret markers -> scrubbed in incidents/last-failure.json!
    git(repo, &["reset", "-q", "HEAD", "workflows/broken.ncl"]);
    fs::remove_file(repo.join("workflows/broken.ncl")).expect("rm broken");
    let synthetic_pem = concat!("-----BEGIN RSA ", "PRIVATE KEY-----");
    let leak_wf = VALID_WORKFLOW.replace(
        "kind = \"shell\",",
        &format!("kind = \"bad_{synthetic_akia}_{synthetic_ghp}_{synthetic_pem}\","),
    );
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
