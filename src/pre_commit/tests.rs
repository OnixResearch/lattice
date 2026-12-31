use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use super::classify::*;
use super::git::*;
use super::hygiene::*;
use super::nickel::*;
use super::receipt::*;
use super::workflow::*;
use super::*;

#[test]
fn merge_hook_content_coexists_with_vein_before_exec_and_is_idempotent() {
    let existing = "\
#!/bin/sh
set -eu

REPO_ROOT=\"$(git rev-parse --show-toplevel)\"
cd \"$REPO_ROOT\"

# BEGIN VEIN-PRE-COMMIT-HOOK
if command -v vein >/dev/null 2>&1; then
  vein pre-commit || exit $?
fi
# END VEIN-PRE-COMMIT-HOOK

if [ -x \"$REPO_ROOT/target/debug/xtask\" ]; then
  exec \"$REPO_ROOT/target/debug/xtask\" pre-commit
fi
";
    let block = "\
# BEGIN LATTICE-PRE-COMMIT-HOOK
if command -v lattice >/dev/null 2>&1; then
  lattice pre-commit || exit $?
fi
# END LATTICE-PRE-COMMIT-HOOK";
    let first = merge_hook_content(Some(existing), block);
    let vein_pos = first.find("# BEGIN VEIN-PRE-COMMIT-HOOK").expect("vein preserved");
    let lattice_pos = first.find(HOOK_BEGIN_MARKER).expect("lattice inserted");
    let exec_if_pos = first.find("if [ -x \"$REPO_ROOT/target/debug/xtask\" ]").expect("xtask exec preserved");
    assert!(vein_pos < lattice_pos && lattice_pos < exec_if_pos, "{first}");
    assert_eq!(first, merge_hook_content(Some(&first), block));
}

#[test]
fn classify_spec_supports_prefix_suffix_glob_and_comma_clauses() {
    assert!(path_matches_classify_spec("workflows/pre-commit.ncl", "workflows/:.ncl"));
    assert!(!path_matches_classify_spec("workflows/README.md", "workflows/:.ncl"));
    assert!(path_matches_classify_spec("crates/core/src/lib.rs", "crates/core/src/:*.rs"));
    assert!(path_matches_classify_spec("src/lib.rs", "*.rs"));
    assert!(!path_matches_classify_spec("src/lib.toml", "*.rs"));
    assert!(path_matches_classify_spec("tools/guest/src/main.rs", "tools/guest/"));
    assert!(path_matches_classify_spec("crates/sec/src/a.rs", "crates/core/src/sec:.rs,crates/sec/:.rs"));
    assert!(path_matches_classify_spec("crates/core/src/sec.rs", "crates/core/src/sec:.rs,crates/sec/:.rs"));
    assert!(path_matches_classify_spec("src/pre_commit.rs", "src/pre_commit.rs"));
    assert!(!path_matches_classify_spec("src/pre_commit.rs.bak", "src/pre_commit.rs"));
}

#[test]
fn split_scope_paths_normalizes_and_deduplicates() {
    assert_eq!(split_scope_paths(" ./crates/b/ , crates/a , crates/b "), vec![
        "crates/a".to_owned(),
        "crates/b".to_owned()
    ]);
}

#[test]
fn excluded_path_matches_file_and_directory_prefixes() {
    let excludes = vec!["tests/".to_owned(), "fixtures/legacy".to_owned()];
    assert!(is_excluded_path("tests/unit.rs", &excludes));
    assert!(is_excluded_path("fixtures/legacy", &excludes));
    assert!(is_excluded_path("fixtures/legacy/a.rs", &excludes));
    assert!(!is_excluded_path("fixtures/legacy_v2/a.rs", &excludes));
    assert!(!is_excluded_path("src/lib.rs", &excludes));
}

#[test]
fn parse_hunk_header_handles_single_and_multi_line_hunks() {
    assert_eq!(parse_hunk_header("@@ -10,0 +42,3 @@ fn foo()"), Some((0, 42, 3)));
    assert_eq!(parse_hunk_header("@@ -0,0 +1 @@"), Some((0, 1, 1)));
    assert_eq!(parse_hunk_header("@@ -5 +5,0 @@"), Some((1, 5, 0)));
    assert_eq!(parse_hunk_header("@@ -1,2 +10,4 @@"), Some((2, 10, 4)));
    assert_eq!(parse_hunk_header("invalid"), None);
}

#[test]
fn classify_clause_enforces_prefix_boundary_and_strips_dot_slash() {
    assert!(path_matches_classify_clause("crates/core/a.rs", "crates/core:.rs"));
    assert!(!path_matches_classify_clause("crates/core_v2/a.rs", "crates/core:.rs"));
    assert!(!path_matches_classify_clause("crates/core_v2.rs", "crates/core:.rs"));
    assert!(path_matches_classify_clause("./crates/core/a.rs", "./crates/core:.rs"));
    assert!(path_matches_classify_clause("workflows/pre-commit.ncl", "./workflows/:.ncl"));
    assert!(path_matches_classify_clause("crates/core/src/sec.rs", "crates/core/src/sec:.rs"));
    assert!(!path_matches_classify_clause("crates/core/src/sec_v2/a.rs", "crates/core/src/sec:.rs"));
}

#[test]
fn classify_clause_supports_embedded_single_star_globs() {
    assert!(path_matches_classify_clause("docs/vault/01-overview.adoc", "docs/vault/*.adoc"));
    assert!(path_matches_classify_clause("./docs/vault/foo.adoc", "./docs/vault/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault/sub/foo.adoc", "docs/vault/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault/foo.md", "docs/vault/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault_extra/foo.adoc", "docs/vault/*.adoc"));

    assert!(path_matches_classify_clause("workflows/pre-commit.ncl", "workflows/*.ncl"));
    assert!(!path_matches_classify_clause("workflows/sub/pre-commit.ncl", "workflows/*.ncl"));
    assert!(!path_matches_classify_clause("workflows/README.md", "workflows/*.ncl"));

    assert!(path_matches_classify_clause("crates/noble-pcc/Cargo.toml", "crates/*/Cargo.toml"));
    assert!(!path_matches_classify_clause("crates/a/b/Cargo.toml", "crates/*/Cargo.toml"));
    assert!(!path_matches_classify_clause("crates/Cargo.toml", "crates/*/Cargo.toml"));

    assert!(path_matches_classify_clause("docs/vault/02-audit.adoc", "docs/vault/0*-*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault/02/audit.adoc", "docs/vault/0*-*.adoc"));

    assert!(path_matches_classify_clause("a/foo.rs", "*/foo.rs"));
    assert!(!path_matches_classify_clause("a/b/foo.rs", "*/foo.rs"));
    assert!(!path_matches_classify_clause("foo.rs", "*/foo.rs"));

    assert!(path_matches_classify_clause("crates/core/src/lib.rs", "crates/*/"));
    assert!(!path_matches_classify_clause("crates/Cargo.toml", "crates/*/"));
}

#[test]
fn classify_clause_supports_double_star_recursive_globs() {
    assert!(path_matches_classify_clause("docs/vault/foo.adoc", "docs/vault/**/*.adoc"));
    assert!(path_matches_classify_clause("docs/vault/sub/foo.adoc", "docs/vault/**/*.adoc"));
    assert!(path_matches_classify_clause("docs/vault/a/b/foo.adoc", "docs/vault/**/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault/sub/foo.md", "docs/vault/**/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault_other/foo.adoc", "docs/vault/**/*.adoc"));
    assert!(!path_matches_classify_clause("docs/foo.adoc", "docs/vault/**/*.adoc"));

    assert!(path_matches_classify_clause("foo.adoc", "**/*.adoc"));
    assert!(path_matches_classify_clause("docs/foo.adoc", "**/*.adoc"));
    assert!(path_matches_classify_clause("docs/vault/sub/foo.adoc", "**/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault/foo.md", "**/*.adoc"));

    assert!(path_matches_classify_clause("docs/vault/foo.adoc", "docs/vault/**"));
    assert!(path_matches_classify_clause("docs/vault/sub/foo.adoc", "docs/vault/**"));
    assert!(!path_matches_classify_clause("docs/vault_other/foo.adoc", "docs/vault/**"));

    assert!(path_matches_classify_clause("docs/vault/foo.adoc", "docs/**/vault/*.adoc"));
    assert!(path_matches_classify_clause("docs/a/b/vault/foo.adoc", "docs/**/vault/*.adoc"));
    assert!(!path_matches_classify_clause("docs/xvault/foo.adoc", "docs/**/vault/*.adoc"));
    assert!(!path_matches_classify_clause("docs/a/vault/sub/foo.adoc", "docs/**/vault/*.adoc"));

    assert!(path_matches_classify_spec("docs/vault/02-audit.adoc", "workflows/*.ncl,docs/vault/*.adoc"));
    assert!(path_matches_classify_spec("workflows/pre-commit.ncl", "workflows/*.ncl,docs/vault/*.adoc"));
    assert!(!path_matches_classify_spec("docs/vault/nested/02-audit.adoc", "workflows/*.ncl,docs/vault/*.adoc"));
    assert!(path_matches_classify_spec(
        "docs/vault/nested/02-audit.adoc",
        "workflows/*.ncl,docs/vault/**/*.adoc"
    ));
    assert!(!path_matches_classify_clause("", "docs/vault/*.adoc"));
    assert!(!path_matches_classify_clause("docs/vault/foo.adoc", ""));
}

#[test]
fn source_needs_filesystem_context_detects_whitespace_imports() {
    assert!(source_needs_filesystem_context("let s = import \"./shared.ncl\" in s"));
    assert!(source_needs_filesystem_context("let s = import\"./shared.ncl\" in s"));
    assert!(source_needs_filesystem_context("let s = import\n  \"./shared.ncl\" in s"));
    assert!(source_needs_filesystem_context("let s = import\t\"./shared.ncl\" in s"));
    assert!(source_needs_filesystem_context("agent_prompt_file = \"prompt.md\""));
    assert!(source_needs_filesystem_context(
        "kind = \"operation_pack\", operation_pack = { pack_path = \"packs/demo\" }"
    ));
    assert!(!source_needs_filesystem_context("let reimport = \"x\" in reimport"));
    assert!(!source_needs_filesystem_context("{ meta = { name = \"simple\" } }"));
}

#[test]
fn snapshot_workflow_resolves_operation_pack_paths_against_repo_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let workflows = repo.join("workflows");
    fs::create_dir_all(workflows.join("packs/demo")).expect("pack directory");
    fs::write(workflows.join("packs/demo.lock.json"), "{}").expect("lock file");
    fs::write(workflows.join("packs/instances.ncl"), "{}").expect("instances file");
    let mut workflow = Workflow::new("snapshot-pack", crate::engine::workflow::WorkflowTimestamp::epoch());
    workflow.add_operation_pack_node("pack", crate::operation_pack::OperationPackNodeConfig {
        pack_path: "packs/demo".to_owned(),
        lock_path: "packs/demo.lock.json".to_owned(),
        instances_path: "packs/instances.ncl".to_owned(),
        instance_id: "demo".to_owned(),
        method: "inspect_state".to_owned(),
        arguments: serde_json::json!({}),
        input_bindings: BTreeMap::new(),
        allow_licenses: vec!["Apache-2.0".to_owned()],
        confirm_trust_local: true,
        confirm_read_only: true,
        mutation_approval_digest: None,
        mutation_approval_binding: None,
        side_effect: crate::operation::model::SideEffectClass::ReadOnly,
        timeout_secs: Some(60),
        sequence: 1,
        ca_store_path: None,
    });
    let source = crate::workflow_format::try_workflow_to_nickel(&workflow).expect("workflow Nickel");
    let logical_path = workflows.join("pack.ncl");
    fs::write(&logical_path, &source).expect("write workflow");
    let snapshot_path = temp.path().join("snapshot/workflows/pack.ncl");
    fs::create_dir_all(snapshot_path.parent().expect("snapshot parent")).expect("snapshot dir");
    fs::create_dir_all(temp.path().join("snapshot/workflows/packs/demo")).expect("snapshot pack dir");
    fs::write(&snapshot_path, &source).expect("write snapshot workflow");

    assert!(
        load_snapshot_workflow(&repo, &snapshot_path, "workflows/pack.ncl").is_err(),
        "staged pre-commit snapshots must fail closed on operation_pack nodes"
    );
    let resolved = crate::shift_left::load_workflow_from_nickel_file_with_operation_pack_root(
        &logical_path,
        logical_path.parent().expect("logical workflow parent"),
    )
    .expect("explicit logical root resolution");
    let node = resolved.graph.nodes().next().expect("node");
    let Some(NodeConfig::OperationPack(config)) = resolved.node_config(node.id) else {
        panic!("expected operation pack node");
    };
    let expected_pack = std::fs::canonicalize(&workflows).expect("canonical workflows").join("packs/demo");
    assert_eq!(config.pack_path, expected_pack.to_string_lossy());
    assert!(!config.pack_path.contains("snapshot"));
}

#[test]
fn parse_raw_diff_z_and_nul_paths_fail_closed_on_non_utf8() {
    let valid = b":000000 100644 0000000 1111111 A\0src/lib.rs\0:000000 160000 0000000 2222222 A\0submod\0";
    let entries = parse_raw_diff_z(valid).expect("valid raw diff");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, "src/lib.rs");
    assert_eq!(entries[0].new_mode, "100644");
    assert_eq!(entries[1].path, "submod");
    assert_eq!(entries[1].new_mode, "160000");

    let invalid_raw = b":000000 100644 0000000 1111111 A\0src/\xffbad.rs\0";
    assert!(parse_raw_diff_z(invalid_raw).is_err(), "non-UTF-8 raw diff path must fail closed");

    let invalid_nul = b"ok.ncl\0bad/\xff.ncl\0";
    assert!(parse_nul_paths(invalid_nul).is_err(), "non-UTF-8 nul path must fail closed");
}

#[test]
fn scrub_secret_markers_redacts_hyphenated_auth_and_secret_headers() {
    let raw = concat!(
        "X-Api-Key: header_api_key_secret_111\n",
        "X-Auth-Token: header_auth_token_secret_222\n",
        "X-Client-Secret: header_client_secret_333\n",
        "{\"X-Api-Key\": \"json_header_api_key_secret_444\"}\n",
        "X-Trace-Id: trace_id_keep_555\n"
    );
    let scrubbed = scrub_secret_markers(raw);
    for secret in [
        "header_api_key_secret_111",
        "header_auth_token_secret_222",
        "header_client_secret_333",
        "json_header_api_key_secret_444",
    ] {
        assert!(!scrubbed.contains(secret), "secret leaked: {scrubbed}");
    }
    assert!(scrubbed.contains("trace_id_keep_555"), "non-secret header was scrubbed: {scrubbed}");
    assert!(scrubbed.contains("X-Api-Key:"), "header key was lost: {scrubbed}");
}

#[test]
fn scrub_secret_markers_redacts_pem_akia_and_gh_tokens() {
    let pem = concat!("-----BEGIN RSA ", "PRIVATE KEY-----\nSECRET\n-----END RSA ", "PRIVATE KEY-----");
    let akia = concat!("AK", "IA0123456789ABCDEF");
    let ghp = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz123456");
    let raw = format!("err: {pem} and {akia} and {ghp}");
    let scrubbed = scrub_secret_markers(&raw);
    assert!(!scrubbed.contains("PRIVATE KEY"), "{scrubbed}");
    assert!(!scrubbed.contains(concat!("AK", "IA")), "{scrubbed}");
    assert!(!scrubbed.contains("ghp_"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_PRIVATE_KEY]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_AWS_KEY]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_GH_TOKEN]"), "{scrubbed}");
}

#[test]
fn scrub_secret_markers_redacts_truncated_pem_slack_bearer_sts_api_age_and_url_creds() {
    let trunc_pem = concat!(
        "-----BEGIN OPENSSH ",
        "PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\nSECOND_BASE64_LINE\n\nsafe-after-blank"
    );
    let trunc_eof = concat!("-----BEGIN PGP ", "PRIVATE KEY BLOCK-----\nlQOYBF1234567890");
    let asia = concat!("AS", "IA0123456789ABCDEF");
    let slack = concat!("xox", "b-1234567890-abcdef123456");
    let bearer = "bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.payload";
    let api_ant = concat!("sk", "-ant-api03-abcdefghijklmnopqrstuvwx");
    let api_proj = concat!("sk", "-proj-0123456789abcdefghijklmno");
    let age = concat!("AGE-SECRET-", "KEY-1QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ");
    let url = "https://alice:super_secret_pw@registry.example.com/pkg";

    let raw = format!("{trunc_pem}\n{asia}\n{slack}\n{bearer}\n{api_ant}\n{api_proj}\n{age}\n{url}\n{trunc_eof}");
    let scrubbed = scrub_secret_markers(&raw);
    assert!(!scrubbed.contains("b3BlbnNzaC1rZXktdjE"), "truncated PEM base64 leaked: {scrubbed}");
    assert!(!scrubbed.contains("SECOND_BASE64_LINE"), "truncated PEM body leaked: {scrubbed}");
    assert!(scrubbed.contains("safe-after-blank"), "text after blank line should survive: {scrubbed}");
    assert!(!scrubbed.contains("lQOYBF1234567890"), "truncated PGP body leaked: {scrubbed}");
    assert!(!scrubbed.contains(concat!("AS", "IA")), "AWS STS leaked: {scrubbed}");
    assert!(!scrubbed.contains(concat!("xox", "b-")), "Slack token leaked: {scrubbed}");
    assert!(!scrubbed.contains("eyJhbGci"), "Bearer token leaked: {scrubbed}");
    assert!(!scrubbed.contains("api03-abcd"), "Anthropic API key leaked: {scrubbed}");
    assert!(!scrubbed.contains("0123456789abcdef"), "Project API key leaked: {scrubbed}");
    assert!(!scrubbed.contains(concat!("AGE-SECRET-", "KEY-1")), "Age key leaked: {scrubbed}");
    assert!(!scrubbed.contains("super_secret_pw"), "URL credentials leaked: {scrubbed}");
    assert!(scrubbed.contains("://[REDACTED_CREDENTIALS]@registry.example.com"), "{scrubbed}");
    assert!(scrubbed.contains("Bearer [REDACTED_TOKEN]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_SLACK_TOKEN]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_AGE_KEY]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_API_KEY]"), "{scrubbed}");
}

#[test]
fn vault_policy_helpers_validate_placeholders_secretspec_and_workflow_secret_env() {
    assert!(is_placeholder_secret_value("$ASPEN_VAULT_MASTER_KEY"));
    assert!(is_placeholder_secret_value("\"<REDACTED>\""));
    assert!(is_placeholder_secret_value("changeme"));
    assert!(is_placeholder_secret_value("\"\""));
    assert!(!is_placeholder_secret_value("aspen-live-master-9f8e7d6c5b4a"));

    assert!(is_plaintext_vault_keyfile_path("keys/aspen-vault.key"));
    assert!(!is_plaintext_vault_keyfile_path("keys/aspen-vault.sops.key"));
    assert!(!is_plaintext_vault_keyfile_path("keys/tls.pub"));

    let mut ok_spec = Vec::new();
    scan_secretspec_toml(
        "secretspec.toml",
        "[project]\nname = \"demo\"\n[secrets.API_KEY]\nprovider = \"sops\"\nkey = \"prod/api\"\n",
        &mut ok_spec,
    );
    assert!(ok_spec.is_empty(), "valid secretspec should pass: {ok_spec:?}");

    let mut bad_spec = Vec::new();
    scan_secretspec_toml("secretspec.toml", "[secrets.API_KEY]\nvalue = \"hardcoded-plaintext\"\n", &mut bad_spec);
    assert_eq!(bad_spec.len(), 1, "{bad_spec:?}");
    assert_eq!(bad_spec[0].rule, "vault-policy");

    let mut bad_toml = Vec::new();
    scan_secretspec_toml("secretspec.toml", "[broken\n", &mut bad_toml);
    assert_eq!(bad_toml.len(), 1, "{bad_toml:?}");
    assert_eq!(bad_toml[0].rule, "vault-policy");

    let mut ok_wf = Vec::new();
    scan_workflow_secret_env(
        "workflows/demo.ncl",
        r#"
        {
          env = [ { key = "FOO", value = "ok-non-secret" } ],
          # secret_env = [ { value = "commented" } ]
          secret_env = [
            { name = "TOKEN", provider = "sops", key = "prod", field = ["value"] },
          ],
        }
        "#,
        &mut ok_wf,
    );
    assert!(ok_wf.is_empty(), "valid workflow secret_env must pass: {ok_wf:?}");

    let mut bad_wf = Vec::new();
    scan_workflow_secret_env(
        "workflows/demo.ncl",
        r#"
        {
          secret_env = [
            { name = "TOKEN", provider = "sops", key = "prod", field = ["token"], value = "plaintext-leak" },
          ],
        }
        "#,
        &mut bad_wf,
    );
    assert_eq!(bad_wf.len(), 1, "{bad_wf:?}");
    assert_eq!(bad_wf[0].rule, "vault-policy");
}

#[test]
fn hook_block_shell_quotes_workflow_dir_values() {
    assert_eq!(posix_shell_quote("workflows"), "workflows");
    assert_eq!(posix_shell_quote("my workflows;rm -rf /"), "'my workflows;rm -rf /'");
    assert_eq!(posix_shell_quote("dir's/wf"), "'dir'\\''s/wf'");
}

#[test]
fn classify_workflow_target_distinguishes_repo_relative_and_external() {
    let root = Path::new("/repo");
    assert_eq!(
        classify_workflow_target(root, None),
        WorkflowTarget::RepoRelative("workflows/pre-commit.ncl".to_owned())
    );
    assert_eq!(
        classify_workflow_target(root, Some(Path::new("./workflows/pre-commit.ncl"))),
        WorkflowTarget::RepoRelative("workflows/pre-commit.ncl".to_owned())
    );
    assert_eq!(
        classify_workflow_target(root, Some(Path::new("/repo/workflows/custom.ncl"))),
        WorkflowTarget::RepoRelative("workflows/custom.ncl".to_owned())
    );
    assert_eq!(
        classify_workflow_target(root, Some(Path::new("../outside.ncl"))),
        WorkflowTarget::External(PathBuf::from("/outside.ncl"))
    );
    assert_eq!(
        classify_workflow_target(root, Some(Path::new("/tmp/noop.ncl"))),
        WorkflowTarget::External(PathBuf::from("/tmp/noop.ncl"))
    );
}

#[test]
fn executor_cache_key_ignores_unpiped_inputs_only_with_scope_and_subtree_staged_key() {
    use crate::engine::executor::node_execution_cache_key;
    use crate::engine::value::Value;
    use crate::engine::workflow::PortId;

    let make_cfg = |env_pairs: &[(&str, &str)]| NodeConfig::Shell {
        command: "echo ok".to_owned(),
        cwd: None,
        env: env_pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        timeout_secs: 30,
        pipe_stdin: false,
    };
    let mut inputs_a = HashMap::new();
    inputs_a.insert(PortId(1), Value::from_string("trigger-a".to_owned()));
    let mut inputs_b = HashMap::new();
    inputs_b.insert(PortId(1), Value::from_string("trigger-b".to_owned()));

    // Without LATTICE_STAGED_KEY=subtree:..., LATTICE_CACHE_SCOPE alone MUST NOT ignore inputs.
    let non_precommit_cfg = make_cfg(&[("LATTICE_CACHE_SCOPE", "crates/core")]);
    assert_ne!(
        node_execution_cache_key(NodeId(3), &non_precommit_cfg, &inputs_a),
        node_execution_cache_key(NodeId(3), &non_precommit_cfg, &inputs_b),
        "non-pre-commit workflow with LATTICE_CACHE_SCOPE alone must still hash inputs"
    );

    // With BOTH LATTICE_CACHE_SCOPE and LATTICE_STAGED_KEY=subtree:..., unpiped trigger inputs are
    // ignored.
    let scoped_cfg = make_cfg(&[
        ("LATTICE_CACHE_SCOPE", "crates/core"),
        ("LATTICE_STAGED_KEY", "subtree:deadbeef"),
    ]);
    assert_eq!(
        node_execution_cache_key(NodeId(3), &scoped_cfg, &inputs_a),
        node_execution_cache_key(NodeId(3), &scoped_cfg, &inputs_b),
        "pre-commit subtree-scoped node should ignore unpiped trigger input drift"
    );

    // Dirty subtree marker produces a distinct cache key from the clean subtree key.
    let dirty_scoped_cfg = make_cfg(&[
        ("LATTICE_CACHE_SCOPE", "crates/core"),
        ("LATTICE_STAGED_KEY", "subtree:deadbeef:dirty:cafebabe"),
    ]);
    assert_ne!(
        node_execution_cache_key(NodeId(3), &scoped_cfg, &inputs_a),
        node_execution_cache_key(NodeId(3), &dirty_scoped_cfg, &inputs_a),
        "dirty subtree key must never collide with clean subtree cache key"
    );
}

#[test]
fn absolutize_colon_paths_splits_git_alternate_object_directories() {
    let base = Path::new("/tmp/repo-root");
    assert_eq!(
        absolutize_colon_paths("rel/a:/abs/b:./rel/c", base),
        "/tmp/repo-root/rel/a:/abs/b:/tmp/repo-root/./rel/c"
    );
}

#[test]
fn node_is_index_only_recognizes_builtins_env_and_marker() {
    let empty = HashMap::new();
    assert!(node_is_index_only("lattice pre-commit classify --json", &empty));
    assert!(node_is_index_only("lattice pre-commit hygiene --ban-secrets", &empty));
    assert!(node_is_index_only("lattice pre-commit schema-diff --json", &empty));
    assert!(node_is_index_only("lattice pre-commit claim-fence --json", &empty));
    assert!(node_is_index_only("# lattice:index-only\nset -eu\ngit diff --cached --name-only\n", &empty));
    assert!(!node_is_index_only("cargo test --locked", &empty));

    let mut env = HashMap::new();
    env.insert(PRE_COMMIT_INDEX_ONLY_ENV.to_owned(), "1".to_owned());
    assert!(node_is_index_only("cargo-octet guard --stdin", &env));
}

#[test]
fn proof_attest_blake3_is_canonical_and_order_independent() {
    let h1 = compute_proof_attest_blake3(
        "0123456789abcdef0123456789abcdef01234567",
        "workflows/pre-commit.ncl",
        "rev-abc",
        &["gate-b".to_owned(), "gate-a".to_owned()],
    );
    let h2 = compute_proof_attest_blake3(
        "0123456789abcdef0123456789abcdef01234567",
        "./workflows/pre-commit.ncl",
        "rev-abc",
        &["gate-a".to_owned(), "gate-b".to_owned()],
    );
    assert_eq!(h1, h2);
    assert!(h1.starts_with("blake3:"));
    assert_eq!(h1.len(), "blake3:".len() + 64);
}

#[cfg(unix)]
#[test]
fn rustc_wrapper_auto_injection_respects_opt_out_and_explicit_override_and_preserves_cache_key() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::engine::executor::node_execution_cache_key;

    let temp = tempfile::tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let wrapper = bin_dir.join("mantle-rustc-wrapper");
    fs::write(&wrapper, "#!/bin/sh\nexec \"$@\"\n").unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let status = Command::new("git").arg("-C").arg(&repo).args(["init", "-q"]).status().expect("git init");
    assert!(status.success());

    let make_wf = |cmd: &str, extra_env: &[(&str, &str)]| {
        let mut wf = Workflow::new("rustc-wrapper-test", crate::engine::workflow::WorkflowTimestamp::epoch());
        let id = wf.add_shell_node("gate", cmd);
        wf.set_node_config(id, NodeConfig::Shell {
            command: cmd.to_owned(),
            cwd: None,
            env: extra_env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            timeout_secs: 30,
            pipe_stdin: false,
        });
        (wf, id)
    };

    let mut base_caller_env = BTreeMap::new();
    base_caller_env.insert("PATH".to_owned(), bin_dir.display().to_string());
    let empty_git_env = BTreeMap::new();

    // 0. By default (WITHOUT LATTICE_RUST_CACHE=1 or MANTLE_RUSTC_MANIFEST*), cargo nodes do NOT get
    //    auto-injected RUSTC_WRAPPER.
    let (mut wf_default, id_default) = make_wf("./scripts/cargo-serial.sh clippy --locked", &[]);
    inject_pre_commit_shell_context(&mut wf_default, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &base_caller_env,
        git_env: &empty_git_env,
    })
    .expect("inject default");
    let NodeConfig::Shell { env: env_default, .. } = wf_default.node_config(id_default).unwrap() else {
        panic!("expected shell");
    };
    assert!(
        !env_default.contains_key("RUSTC_WRAPPER"),
        "cargo node must NOT auto-inject mantle-rustc-wrapper without explicit opt-in or manifest"
    );

    // 1. With LATTICE_RUST_CACHE=1 (or active MANTLE_RUSTC_MANIFEST), cargo node gets auto-injected
    //    RUSTC_WRAPPER.
    let mut opt_in_env = base_caller_env.clone();
    opt_in_env.insert("LATTICE_RUST_CACHE".to_owned(), "1".to_owned());
    let (mut wf_cargo, id_cargo) = make_wf("./scripts/cargo-serial.sh clippy --locked", &[]);
    inject_pre_commit_shell_context(&mut wf_cargo, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &opt_in_env,
        git_env: &empty_git_env,
    })
    .expect("inject cargo");
    let cfg_auto = wf_cargo.node_config(id_cargo).expect("cfg").clone();
    let NodeConfig::Shell { env: env_auto, .. } = &cfg_auto else {
        panic!("expected shell");
    };
    assert_eq!(
        env_auto.get("RUSTC_WRAPPER").map(String::as_str),
        Some(wrapper.to_str().unwrap()),
        "cargo node should auto-inject mantle-rustc-wrapper when LATTICE_RUST_CACHE=1"
    );

    // 1b. Active MANTLE_RUSTC_MANIFEST also enables auto-injection.
    let mut manifest_env = base_caller_env.clone();
    manifest_env.insert("MANTLE_RUSTC_MANIFEST".to_owned(), "/tmp/rustc-manifest.json".to_owned());
    let (mut wf_manifest, id_manifest) = make_wf("cargo test --locked", &[]);
    inject_pre_commit_shell_context(&mut wf_manifest, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &manifest_env,
        git_env: &empty_git_env,
    })
    .expect("inject manifest");
    let NodeConfig::Shell { env: env_manifest, .. } = wf_manifest.node_config(id_manifest).unwrap() else {
        panic!("expected shell");
    };
    assert_eq!(
        env_manifest.get("RUSTC_WRAPPER").map(String::as_str),
        Some(wrapper.to_str().unwrap()),
        "MANTLE_RUSTC_MANIFEST should enable mantle-rustc-wrapper auto-injection"
    );

    // 2. LATTICE_NO_RUST_CACHE=1 disables auto-injection AND produces the exact same cache key!
    let mut opt_out_env = opt_in_env.clone();
    opt_out_env.insert("LATTICE_NO_RUST_CACHE".to_owned(), "1".to_owned());
    let (mut wf_opt_out, id_opt_out) = make_wf("./scripts/cargo-serial.sh clippy --locked", &[]);
    inject_pre_commit_shell_context(&mut wf_opt_out, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &opt_out_env,
        git_env: &empty_git_env,
    })
    .expect("inject opt-out");
    let cfg_opt_out = wf_opt_out.node_config(id_opt_out).expect("cfg").clone();
    let NodeConfig::Shell { env: env_opt_out, .. } = &cfg_opt_out else {
        panic!("expected shell");
    };
    assert!(!env_opt_out.contains_key("RUSTC_WRAPPER"), "LATTICE_NO_RUST_CACHE=1 must suppress auto-injection");
    assert_eq!(
        node_execution_cache_key(id_cargo, &cfg_auto, &HashMap::new()),
        node_execution_cache_key(id_opt_out, &cfg_opt_out, &HashMap::new()),
        "RUSTC_WRAPPER must not churn pre-commit cache keys"
    );

    // 3. Explicit caller RUSTC_WRAPPER (including empty "") is NEVER overridden!
    let mut explicit_env = opt_in_env.clone();
    explicit_env.insert("RUSTC_WRAPPER".to_owned(), "/custom/sccache".to_owned());
    let (mut wf_explicit, id_explicit) = make_wf("cargo test --locked", &[]);
    inject_pre_commit_shell_context(&mut wf_explicit, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &explicit_env,
        git_env: &empty_git_env,
    })
    .expect("inject explicit");
    let NodeConfig::Shell { env: env_explicit, .. } = wf_explicit.node_config(id_explicit).unwrap() else {
        panic!("expected shell");
    };
    assert_eq!(
        env_explicit.get("RUSTC_WRAPPER").map(String::as_str),
        Some("/custom/sccache"),
        "explicit caller RUSTC_WRAPPER must never be overridden"
    );

    let mut empty_wrapper_env = opt_in_env.clone();
    empty_wrapper_env.insert("RUSTC_WRAPPER".to_owned(), String::new());
    let (mut wf_empty_wrapper, id_empty_wrapper) = make_wf("cargo test --locked", &[]);
    inject_pre_commit_shell_context(&mut wf_empty_wrapper, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &empty_wrapper_env,
        git_env: &empty_git_env,
    })
    .expect("inject empty wrapper");
    let NodeConfig::Shell {
        env: env_empty_wrapper, ..
    } = wf_empty_wrapper.node_config(id_empty_wrapper).unwrap()
    else {
        panic!("expected shell");
    };
    assert_eq!(
        env_empty_wrapper.get("RUSTC_WRAPPER").map(String::as_str),
        Some(""),
        "explicit empty RUSTC_WRAPPER=\"\" must be preserved and suppress auto-injection"
    );

    // 4. Non-cargo shadow node AND cargo-octet do NOT get auto-injected RUSTC_WRAPPER even with
    //    LATTICE_RUST_CACHE=1.
    let (mut wf_shadow, id_shadow) = make_wf("./scripts/verify.sh", &[("LATTICE_STAGED_WORKTREE", "1")]);
    inject_pre_commit_shell_context(&mut wf_shadow, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &opt_in_env,
        git_env: &empty_git_env,
    })
    .expect("inject shadow");
    let NodeConfig::Shell { env: env_shadow, .. } = wf_shadow.node_config(id_shadow).unwrap() else {
        panic!("expected shell");
    };
    assert!(
        !env_shadow.contains_key("RUSTC_WRAPPER"),
        "non-cargo shadow node must NOT auto-inject mantle-rustc-wrapper"
    );

    let (mut wf_octet, id_octet) = make_wf("cargo-octet guard --check src/lib.rs", &[]);
    inject_pre_commit_shell_context(&mut wf_octet, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &opt_in_env,
        git_env: &empty_git_env,
    })
    .expect("inject cargo-octet");
    let NodeConfig::Shell { env: env_octet, .. } = wf_octet.node_config(id_octet).unwrap() else {
        panic!("expected shell");
    };
    assert!(!env_octet.contains_key("RUSTC_WRAPPER"), "cargo-octet must NOT match command_targets_cargo");

    // 5. Built-in index-only command does NOT get RUSTC_WRAPPER.
    let (mut wf_builtin, id_builtin) = make_wf("lattice pre-commit hygiene --ban-secrets --json", &[]);
    inject_pre_commit_shell_context(&mut wf_builtin, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: false,
        staged_sandbox: false,
        caller_env: &opt_in_env,
        git_env: &empty_git_env,
    })
    .expect("inject builtin");
    let NodeConfig::Shell { env: env_builtin, .. } = wf_builtin.node_config(id_builtin).unwrap() else {
        panic!("expected shell");
    };
    assert!(!env_builtin.contains_key("RUSTC_WRAPPER"));
}

#[test]
fn scrub_secret_markers_redacts_auth_basic_token_jwt_env_secrets_and_tab_pem() {
    let jwt =
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
    let raw = format!(
        concat!(
            "Authorization: Basic dXNlcjpwYXNzd29yZA==\n",
            "Authorization: Token ghp_exampletoken123456\n",
            "jwt={jwt}\n",
            "API_SECRET=my_super_secret_value_123\n",
            "DB_PASSWORD=\"hunter2_password\"\n",
            "AWS_SECRET_",
            "ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n",
            "-----BEGIN\tRSA\tPRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END\tRSA\tPRIVATE KEY-----\n"
        ),
        jwt = jwt
    );
    let scrubbed = scrub_secret_markers(&raw);
    assert!(!scrubbed.contains("dXNlcjpwYXNzd29yZA=="), "{scrubbed}");
    assert!(!scrubbed.contains("ghp_exampletoken"), "{scrubbed}");
    assert!(!scrubbed.contains("SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"), "{scrubbed}");
    assert!(!scrubbed.contains("my_super_secret_value_123"), "{scrubbed}");
    assert!(!scrubbed.contains("hunter2_password"), "{scrubbed}");
    assert!(!scrubbed.contains("wJalrXUtnFEMI"), "{scrubbed}");
    assert!(!scrubbed.contains("MIIEpAIBAAKCAQEA"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_JWT]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_SECRET]"), "{scrubbed}");
    assert!(scrubbed.contains("[REDACTED_PRIVATE_KEY]"), "{scrubbed}");
}

#[test]
fn fix_mode_suppresses_global_staged_sandbox_but_preserves_explicit_node_shadow() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");

    let mut wf = Workflow::new("fix-shadow-mix", crate::engine::workflow::WorkflowTimestamp::epoch());
    let fixer_id = wf.add_shell_node("fixer", "./scripts/fix.sh");
    wf.set_node_config(fixer_id, NodeConfig::Shell {
        command: "./scripts/fix.sh".to_owned(),
        cwd: None,
        env: HashMap::new(),
        timeout_secs: 30,
        pipe_stdin: false,
    });
    let verify_id = wf.add_shell_node("verify", "./scripts/verify.sh");
    let mut verify_env = HashMap::new();
    verify_env.insert("LATTICE_STAGED_WORKTREE".to_owned(), "1".to_owned());
    wf.set_node_config(verify_id, NodeConfig::Shell {
        command: "./scripts/verify.sh".to_owned(),
        cwd: None,
        env: verify_env,
        timeout_secs: 30,
        pipe_stdin: false,
    });

    let mut fixer_only = Workflow::new("fixer-only", crate::engine::workflow::WorkflowTimestamp::epoch());
    let fixer_only_id = fixer_only.add_shell_node("fixer", "./scripts/fix.sh");
    fixer_only.set_node_config(fixer_only_id, NodeConfig::Shell {
        command: "./scripts/fix.sh".to_owned(),
        cwd: None,
        env: HashMap::new(),
        timeout_secs: 30,
        pipe_stdin: false,
    });

    // Global `--staged-sandbox` is suppressed during `fix_mode` for non-annotated fixer nodes.
    assert!(!workflow_needs_shadow_worktree(&fixer_only, true, true));
    assert!(workflow_needs_shadow_worktree(&fixer_only, true, false));
    assert!(!workflow_needs_shadow_worktree(&fixer_only, false, false));

    // Explicit per-node `LATTICE_STAGED_WORKTREE=1` is ALWAYS honored in `fix_mode`.
    assert!(workflow_needs_shadow_worktree(&wf, false, true));
    assert!(workflow_needs_shadow_worktree(&wf, true, true));
    assert!(workflow_needs_shadow_worktree(&wf, false, false));

    // Context injection marks ONLY the explicit shadow node with `LATTICE_REAL_REPO_ROOT`
    // during `fix_mode = true` even when global `staged_sandbox = true`.
    let empty_env = BTreeMap::new();
    inject_pre_commit_shell_context(&mut wf, &ShellContextInput {
        repo_root: &repo,
        staged_key: "head:tree",
        staged_files: &[],
        fix_mode: true,
        staged_sandbox: true,
        caller_env: &empty_env,
        git_env: &empty_env,
    })
    .expect("inject fix+sandbox context");

    let NodeConfig::Shell {
        env: injected_fixer_env,
        ..
    } = wf.node_config(fixer_id).unwrap()
    else {
        panic!("expected shell fixer");
    };
    let NodeConfig::Shell {
        env: injected_verify_env,
        ..
    } = wf.node_config(verify_id).unwrap()
    else {
        panic!("expected shell verifier");
    };
    assert!(
        !injected_fixer_env.contains_key(PRE_COMMIT_REAL_REPO_ROOT_ENV),
        "non-annotated fixer must stay in real working tree under --fix --staged-sandbox"
    );
    assert!(
        !node_uses_shadow_worktree(injected_fixer_env, true, true),
        "non-annotated fixer must NOT match shadow predicate under --fix --staged-sandbox"
    );
    assert!(
        injected_verify_env.contains_key(PRE_COMMIT_REAL_REPO_ROOT_ENV),
        "explicit LATTICE_STAGED_WORKTREE=1 node must keep shadow isolation under --fix"
    );
    assert!(
        node_uses_shadow_worktree(injected_verify_env, true, true),
        "explicit LATTICE_STAGED_WORKTREE=1 node must match shadow predicate under --fix"
    );
    assert!(
        node_uses_shadow_worktree(injected_verify_env, false, true),
        "explicit LATTICE_STAGED_WORKTREE=1 node must match shadow predicate under --fix without --staged-sandbox"
    );
}

#[test]
fn nickel_import_literal_detection_matches_word_boundary_without_regex() {
    assert!(source_needs_filesystem_context(r#"let x = import "foo.ncl" in x"#));
    assert!(source_needs_filesystem_context(r#"import"foo.ncl""#));
    assert!(source_needs_filesystem_context("import\t\n \"foo.ncl\""));
    assert!(source_needs_filesystem_context("let a = agent_prompt_file in a"));
    assert!(source_needs_filesystem_context("let o = operation_pack in o"));
    assert!(!source_needs_filesystem_context(r#"let reimport = "foo.ncl" in reimport"#));
    assert!(!source_needs_filesystem_context(r#"let import_path = "foo.ncl" in import_path"#));
    assert!(!source_needs_filesystem_context(r#"let x = import_fn "foo.ncl" in x"#));
    assert!(!source_needs_filesystem_context("let x = 42 in x"));
}
