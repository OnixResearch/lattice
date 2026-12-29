use std::fs;
use std::path::Path;
use std::process::Command;

use lattice::pre_commit::PRE_COMMIT_HYGIENE_SCHEMA;
use lattice::pre_commit::PRE_COMMIT_NICKEL_CHECK_SCHEMA;
use lattice::pre_commit::PRE_COMMIT_RECEIPT_SCHEMA;
use lattice::pre_commit::PreCommitReceipt;
use lattice::pre_commit_fleet::PRE_COMMIT_FLEET_SYNC_SCHEMA;
use lattice::pre_commit_fleet::PRE_COMMIT_PRELUDE_NCL;
use lattice::pre_commit_fleet::PreCommitFleetSyncArgs;
use lattice::pre_commit_fleet::PreCommitPreludeArgs;
use lattice::pre_commit_fleet::inspect_and_sync_fleet;
use lattice::pre_commit_fleet::run_pre_commit_fleet_sync;
use lattice::pre_commit_fleet::run_pre_commit_prelude;
use lattice::pre_commit_remediation::MNEME_LAB_RUN_SCHEMA;
use lattice::pre_commit_remediation::MnemeLabBundle;
use lattice::pre_commit_remediation::VEIN_PRE_COMMIT_SCHEMA;
use lattice::pre_commit_remediation::parse_node_violations;
use lattice::pre_commit_remediation::scrub_secret_markers;
use lattice::pre_commit_remediation::write_mneme_lab_bundle;
use lattice::pre_commit_semantic::PRE_COMMIT_CLAIM_FENCE_SCHEMA;
use lattice::pre_commit_semantic::PRE_COMMIT_IMPACT_TESTS_SCHEMA;
use lattice::pre_commit_semantic::PRE_COMMIT_SCHEMA_DIFF_SCHEMA;
use lattice::pre_commit_semantic::PreCommitClaimFenceArgs;
use lattice::pre_commit_semantic::PreCommitCommitMsgArgs;
use lattice::pre_commit_semantic::PreCommitImpactTestsArgs;
use lattice::pre_commit_semantic::PreCommitSchemaDiffArgs;
use lattice::pre_commit_semantic::analyze_impact_tests;
use lattice::pre_commit_semantic::evaluate_claim_fence;
use lattice::pre_commit_semantic::evaluate_schema_diff;
use lattice::pre_commit_semantic::run_claim_fence;
use lattice::pre_commit_semantic::run_commit_msg_trailer;
use lattice::pre_commit_semantic::run_impact_tests;
use lattice::pre_commit_semantic::run_schema_diff;

fn run_git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git").arg("-C").arg(repo).args(args).output().expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed in {}: stdout={}, stderr={}",
        args,
        repo.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("mkdir repo");
    run_git(dir, &["init", "-q"]);
    run_git(dir, &["config", "user.email", "v4-guards@example.invalid"]);
    run_git(dir, &["config", "user.name", "Lattice V4 Guards Test"]);
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(path, content).expect("write file");
}

#[test]
fn prelude_write_check_drift_and_mutual_exclusion() {
    let dir = tempfile::tempdir().expect("tempdir");
    let prelude_path = dir.path().join("workflows").join("pre-commit-prelude.ncl");

    // Missing file fails --check with exit code 1.
    let code = run_pre_commit_prelude(&PreCommitPreludeArgs {
        write: None,
        check: Some(prelude_path.clone()),
        json: true,
    })
    .expect("check missing prelude");
    assert_eq!(code, 1);

    // --write atomically creates the file and exits 0.
    let code = run_pre_commit_prelude(&PreCommitPreludeArgs {
        write: Some(prelude_path.clone()),
        check: None,
        json: true,
    })
    .expect("write prelude");
    assert_eq!(code, 0);
    assert_eq!(fs::read_to_string(&prelude_path).expect("read prelude"), PRE_COMMIT_PRELUDE_NCL);

    // --check passes with exit code 0 when identical.
    let code = run_pre_commit_prelude(&PreCommitPreludeArgs {
        write: None,
        check: Some(prelude_path.clone()),
        json: false,
    })
    .expect("check matching prelude");
    assert_eq!(code, 0);

    // Tampering causes drift detection (exit code 1).
    fs::write(&prelude_path, format!("{PRE_COMMIT_PRELUDE_NCL}\n# local drift\n")).expect("tamper");
    let code = run_pre_commit_prelude(&PreCommitPreludeArgs {
        write: None,
        check: Some(prelude_path.clone()),
        json: true,
    })
    .expect("check drifted prelude");
    assert_eq!(code, 1);

    // --write and --check together return a config error.
    let err = run_pre_commit_prelude(&PreCommitPreludeArgs {
        write: Some(prelude_path.clone()),
        check: Some(prelude_path),
        json: false,
    })
    .expect_err("mutually exclusive flags must fail");
    assert!(err.to_string().contains("mutually exclusive"));
}

#[test]
fn fleet_sync_discovers_depth2_repos_respects_hooks_path_and_applies_idempotently() {
    let root = tempfile::tempdir().expect("tempdir");
    let repo_a = root.path().join("repo-a");
    let repo_b = root.path().join("org").join("repo-b");
    let repo_too_deep = root.path().join("a").join("b").join("repo-c");

    init_git_repo(&repo_a);
    init_git_repo(&repo_b);
    init_git_repo(&repo_too_deep);

    // repo_a has a custom core.hooksPath and an existing vein pre-commit hook + custom
    // prepare-commit-msg.
    run_git(&repo_a, &["config", "core.hooksPath", ".githooks"]);
    write_file(&repo_a.join(".githooks").join("pre-commit"), "#!/bin/sh\nset -eu\nvein pre-commit || exit $?\n");
    write_file(
        &repo_a.join(".githooks").join("prepare-commit-msg"),
        "#!/bin/sh\n# existing custom prepare-commit-msg\necho custom >/dev/null\n",
    );
    write_file(&repo_a.join("workflows").join("pre-commit.ncl"), "# placeholder workflow\n");

    // Check mode before apply: both discovered repos drift (missing lattice hooks); depth-3 repo
    // ignored.
    let before = inspect_and_sync_fleet(&[root.path().to_path_buf()], false).expect("check fleet");
    assert_eq!(before.schema, PRE_COMMIT_FLEET_SYNC_SCHEMA);
    assert_eq!(before.mode, "check");
    assert_eq!(before.repo_count, 2);
    assert_eq!(before.drifted_count, 2);

    let check_exit = run_pre_commit_fleet_sync(&PreCommitFleetSyncArgs {
        roots: vec![root.path().to_path_buf()],
        apply: false,
        json: true,
    })
    .expect("run fleet check");
    assert_eq!(check_exit, 1);

    // Apply mode installs lattice hooks without clobbering existing vein/custom hook lines.
    let applied = inspect_and_sync_fleet(&[root.path().to_path_buf()], true).expect("apply fleet");
    assert_eq!(applied.mode, "apply");
    assert_eq!(applied.repo_count, 2);
    assert_eq!(applied.ready_count, 2);
    assert_eq!(applied.drifted_count, 0);

    let rep_a = applied.repos.iter().find(|r| r.repo_path.ends_with("repo-a")).expect("repo-a report");
    assert_eq!(rep_a.core_hooks_path.as_deref(), Some(".githooks"));
    assert!(rep_a.has_vein_hook);
    assert!(rep_a.has_lattice_pre_commit_hook);
    assert!(rep_a.has_prepare_commit_msg_hook);
    assert!(rep_a.has_pre_commit_workflow);
    assert!(rep_a.applied_pre_commit);
    assert!(rep_a.applied_prepare_commit_msg);

    let pre_commit_a = fs::read_to_string(repo_a.join(".githooks").join("pre-commit")).expect("read hook");
    assert!(pre_commit_a.contains("vein pre-commit"));
    assert!(pre_commit_a.contains("lattice pre-commit"));

    let commit_msg_a = fs::read_to_string(repo_a.join(".githooks").join("prepare-commit-msg")).expect("read hook");
    assert!(commit_msg_a.contains("existing custom prepare-commit-msg"));
    assert!(commit_msg_a.contains("lattice pre-commit commit-msg"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(repo_a.join(".githooks").join("prepare-commit-msg"))
            .expect("stat hook")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "prepare-commit-msg hook must be executable");
    }

    // Second apply is a no-op and check mode now returns exit code 0.
    let second_apply = inspect_and_sync_fleet(&[root.path().to_path_buf()], true).expect("second apply");
    assert!(second_apply.repos.iter().all(|r| !r.applied_pre_commit && !r.applied_prepare_commit_msg));

    let post_check = run_pre_commit_fleet_sync(&PreCommitFleetSyncArgs {
        roots: vec![root.path().to_path_buf()],
        apply: false,
        json: false,
    })
    .expect("post-apply check");
    assert_eq!(post_check, 0);
}

#[test]
fn remediation_parses_all_formats_scrubs_secrets_and_writes_0600_mneme_bundle() {
    let fake_aws = concat!("AK", "IAIOSFODNN7EXAMPLE");
    let fake_gh = concat!("ghp_", "0123456789abcdefghij");

    // 1. Nickel-check JSON
    let nickel_out = serde_json::json!({
        "schema": PRE_COMMIT_NICKEL_CHECK_SCHEMA,
        "status": "fail",
        "results": [
            { "mode": "typecheck", "path": "workflows/ok.ncl", "passed": true, "error": null },
            {
                "mode": "eval",
                "path": "workflows/bad.ncl",
                "passed": false,
                "error": format!("contract violation at line 19 near {fake_gh}")
            }
        ]
    })
    .to_string();
    let nickel_v = parse_node_violations("nickel-check", &nickel_out, "", "", scrub_secret_markers);
    assert_eq!(nickel_v.len(), 1);
    assert_eq!(nickel_v[0].file.as_deref(), Some("workflows/bad.ncl"));
    assert_eq!(nickel_v[0].line, Some(19));
    assert_eq!(nickel_v[0].rule, "nickel-check:eval");
    assert!(nickel_v[0].message.contains("[REDACTED_GH_TOKEN]"));
    assert!(!nickel_v[0].message.contains(fake_gh));

    // 2. Vein JSON
    let vein_out = serde_json::json!({
        "schema": VEIN_PRE_COMMIT_SCHEMA,
        "files": [
            {
                "path": "src/foo.rs",
                "findings": [
                    {
                        "rule": "duplicate-primitive",
                        "line": 12,
                        "message": "use shared helper",
                        "suggested_repair": "use shared::helper;"
                    }
                ]
            }
        ]
    })
    .to_string();
    let vein_v = parse_node_violations("vein", &vein_out, "", "", scrub_secret_markers);
    assert_eq!(vein_v.len(), 1);
    assert!(vein_v[0].auto_fixable);
    assert_eq!(vein_v[0].fix_command.as_deref(), Some("vein pre-commit --fix"));

    // 3. cargo-octet JSON + text
    let octet_out = serde_json::json!({
        "schema": "octet.guard.v1",
        "findings": [
            {
                "rule": "no_unwrap",
                "file": "crates/core/src/lib.rs",
                "line": 77,
                "message": "avoid unwrap in pure core",
                "fixable": true
            }
        ]
    })
    .to_string();
    let octet_v = parse_node_violations("octet-guard", &octet_out, "", "", scrub_secret_markers);
    assert_eq!(octet_v.len(), 1);
    assert!(octet_v[0].auto_fixable);
    assert_eq!(octet_v[0].fix_command.as_deref(), Some("cargo-octet fix crates/core/src/lib.rs"));

    // 4. cargo --message-format=json compiler errors (skips warnings & summary)
    let cargo_ndjson = [
        serde_json::json!({
            "reason": "compiler-message",
            "message": {
                "level": "warning",
                "message": "unused variable",
                "code": { "code": "unused_variables" },
                "spans": [{ "file_name": "src/a.rs", "line_start": 3, "is_primary": true }]
            }
        })
        .to_string(),
        serde_json::json!({
            "reason": "compiler-message",
            "message": {
                "level": "error",
                "message": format!("mismatched types near {fake_aws}"),
                "code": { "code": "E0308" },
                "spans": [{
                    "file_name": "src/main.rs",
                    "line_start": 88,
                    "is_primary": true,
                    "suggested_replacement": "0u32",
                    "suggestion_applicability": "MachineApplicable"
                }]
            }
        })
        .to_string(),
        serde_json::json!({
            "reason": "compiler-message",
            "message": {
                "level": "error",
                "message": "aborting due to 1 previous error",
                "code": null,
                "spans": []
            }
        })
        .to_string(),
    ]
    .join("\n");
    let cargo_v = parse_node_violations("cargo-check", &cargo_ndjson, "", "", scrub_secret_markers);
    assert_eq!(cargo_v.len(), 1);
    assert_eq!(cargo_v[0].file.as_deref(), Some("src/main.rs"));
    assert_eq!(cargo_v[0].line, Some(88));
    assert_eq!(cargo_v[0].rule, "E0308");
    assert!(cargo_v[0].auto_fixable);
    assert_eq!(cargo_v[0].fix_command.as_deref(), Some("cargo fix --allow-staged"));
    assert!(!cargo_v[0].message.contains(fake_aws));

    // 5. Fallback violation with custom scrubber
    let fallback_v =
        parse_node_violations("custom-gate", "", "", "secret=TOKEN_123", |s| s.replace("TOKEN_123", "[SCRUBBED]"));
    assert_eq!(fallback_v.len(), 1);
    assert_eq!(fallback_v[0].rule, "node-failure");
    assert_eq!(fallback_v[0].message, "secret=[SCRUBBED]");

    // 6. Async Mneme lab bundle export
    let store_dir = tempfile::tempdir().expect("store tempdir");
    let hygiene_json = serde_json::json!({
        "schema": PRE_COMMIT_HYGIENE_SCHEMA,
        "status": "fail",
        "staged_count": 1,
        "violations": [{
            "rule": "ban-secrets",
            "path": "src/creds.rs",
            "line": 5,
            "message": format!("leaked {fake_aws}")
        }]
    })
    .to_string();
    let incident = serde_json::json!({
        "schema": "lattice.pre-commit-incident.v1",
        "tree_oid": "0123456789abcdef0123456789abcdef01234567",
        "staged_key": "deadbeef",
        "workflow_path": "workflows/pre-commit.ncl",
        "workflow_name": "lattice-pre-commit",
        "workflow_revision": "abcdef0123456789",
        "run_id": 7,
        "timestamp_epoch_secs": 1_760_000_000u64,
        "failed_nodes": [{
            "node_id": 2,
            "label": "hygiene-shield",
            "stdout": hygiene_json,
            "stderr": "",
            "error": format!("exit 1 {fake_gh}")
        }],
        "replay_hint": format!("lattice pre-commit --replay {fake_aws}")
    });

    let bundle_path = write_mneme_lab_bundle(store_dir.path(), &incident).expect("write mneme bundle");
    assert!(bundle_path.is_file());
    assert!(
        bundle_path
            .to_string_lossy()
            .ends_with("mneme-observations/1760000000-0123456789abcdef0123456789abcdef01234567.json")
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&bundle_path).expect("stat bundle").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mneme bundle must be written with mode 0600");
    }

    let raw = fs::read_to_string(&bundle_path).expect("read bundle");
    assert!(!raw.contains(fake_aws));
    assert!(!raw.contains(fake_gh));

    let bundle: MnemeLabBundle = serde_json::from_str(&raw).expect("parse bundle");
    assert_eq!(bundle.schema, MNEME_LAB_RUN_SCHEMA);
    assert_eq!(bundle.failed_node_labels, vec!["hygiene-shield"]);
    assert_eq!(bundle.failed_rules, vec!["ban-secrets"]);
    assert_eq!(bundle.violations.len(), 1);
}

#[test]
fn schema_diff_fails_closed_on_breaking_changes_and_honors_allow_breaking() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_git_repo(dir.path());

    let schema_rel = "schemas/order.schema.json";
    write_file(
        &dir.path().join(schema_rel),
        r#"{
  "type": "object",
  "required": ["id"],
  "properties": {
    "id": { "type": "string" },
    "amount": { "type": "integer" },
    "state": { "type": "string", "enum": ["pending", "paid", "void"] },
    "obsolete": { "type": "boolean" }
  }
}"#,
    );
    run_git(dir.path(), &["add", schema_rel]);
    run_git(dir.path(), &["commit", "-q", "-m", "initial schema"]);

    // Non-breaking evolution: add optional field + add enum variant.
    write_file(
        &dir.path().join(schema_rel),
        r#"{
  "type": "object",
  "required": ["id"],
  "properties": {
    "id": { "type": "string" },
    "amount": { "type": "integer" },
    "state": { "type": "string", "enum": ["pending", "paid", "void", "refunded"] },
    "obsolete": { "type": "boolean" },
    "memo": { "type": "string" }
  }
}"#,
    );
    run_git(dir.path(), &["add", schema_rel]);

    let non_breaking = evaluate_schema_diff(&PreCommitSchemaDiffArgs {
        repo: Some(dir.path().to_path_buf()),
        paths: Vec::new(),
        allow_breaking: false,
        json: true,
    })
    .expect("eval non-breaking");
    assert_eq!(non_breaking.schema, PRE_COMMIT_SCHEMA_DIFF_SCHEMA);
    assert_eq!(non_breaking.breaking_count, 0);
    assert!(non_breaking.non_breaking_count >= 2);
    assert_eq!(
        run_schema_diff(&PreCommitSchemaDiffArgs {
            repo: Some(dir.path().to_path_buf()),
            paths: Vec::new(),
            allow_breaking: false,
            json: false,
        })
        .expect("run non-breaking"),
        0
    );

    // Breaking evolution: remove property, change type, add required, remove enum value.
    write_file(
        &dir.path().join(schema_rel),
        r#"{
  "type": "object",
  "required": ["id", "amount"],
  "properties": {
    "id": { "type": "string" },
    "amount": { "type": "string" },
    "state": { "type": "string", "enum": ["pending", "paid"] }
  }
}"#,
    );
    run_git(dir.path(), &["add", schema_rel]);

    let breaking_exit = run_schema_diff(&PreCommitSchemaDiffArgs {
        repo: Some(dir.path().to_path_buf()),
        paths: Vec::new(),
        allow_breaking: false,
        json: true,
    })
    .expect("run breaking");
    assert_eq!(breaking_exit, 1);

    let allowed_exit = run_schema_diff(&PreCommitSchemaDiffArgs {
        repo: Some(dir.path().to_path_buf()),
        paths: vec![schema_rel.to_owned()],
        allow_breaking: true,
        json: true,
    })
    .expect("run allow-breaking");
    assert_eq!(allowed_exit, 0);
}

#[test]
fn claim_fence_enforces_exact_prefix_boundaries_and_wildcard() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_git_repo(dir.path());

    write_file(&dir.path().join("src/allowed/mod.rs"), "pub fn ok() {}\n");
    write_file(&dir.path().join("src/allowed_extra/leak.rs"), "pub fn oops() {}\n");
    run_git(dir.path(), &["add", "src/allowed/mod.rs"]);

    // Inside fence -> pass (0).
    let ok_report = evaluate_claim_fence(&PreCommitClaimFenceArgs {
        repo: Some(dir.path().to_path_buf()),
        session: Some("sess-1".to_owned()),
        scopes: vec!["src/allowed".to_owned()],
        json: true,
    })
    .expect("inside fence");
    assert_eq!(ok_report.schema, PRE_COMMIT_CLAIM_FENCE_SCHEMA);
    assert!(ok_report.active);
    assert!(ok_report.passed);
    assert!(ok_report.outside_fence.is_empty());

    // Stage boundary-trap file `src/allowed_extra/leak.rs` -> must fail closed (1).
    run_git(dir.path(), &["add", "src/allowed_extra/leak.rs"]);
    let fail_report = evaluate_claim_fence(&PreCommitClaimFenceArgs {
        repo: Some(dir.path().to_path_buf()),
        session: Some("sess-1".to_owned()),
        scopes: vec!["src/allowed".to_owned()],
        json: true,
    })
    .expect("outside fence");
    assert!(!fail_report.passed);
    assert_eq!(fail_report.outside_fence, vec!["src/allowed_extra/leak.rs"]);

    let fail_exit = run_claim_fence(&PreCommitClaimFenceArgs {
        repo: Some(dir.path().to_path_buf()),
        session: Some("sess-1".to_owned()),
        scopes: vec!["src/allowed".to_owned()],
        json: false,
    })
    .expect("run claim fence fail");
    assert_eq!(fail_exit, 1);

    // Wildcard `.` allows all staged files.
    let dot_exit = run_claim_fence(&PreCommitClaimFenceArgs {
        repo: Some(dir.path().to_path_buf()),
        session: Some("sess-1".to_owned()),
        scopes: vec![".".to_owned()],
        json: true,
    })
    .expect("run claim fence wildcard");
    assert_eq!(dot_exit, 0);
}

#[test]
fn commit_msg_trailer_attests_valid_receipts_supports_shared_cas_and_skips_invalid() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_git_repo(dir.path());

    write_file(&dir.path().join("README.md"), "# hello\n");
    run_git(dir.path(), &["add", "README.md"]);
    let tree_oid = run_git(dir.path(), &["write-tree"]);

    let msg_file = dir.path().join("COMMIT_EDITMSG");
    let base_msg = "feat: add v4 guards\n\n# Please enter the commit message.\n";
    write_file(&msg_file, base_msg);

    let cache_dir = dir.path().join("local-cache");
    let shared_cas = dir.path().join("shared-cas");

    // 1. No receipt -> succeeds without modifying commit message.
    assert_eq!(
        run_commit_msg_trailer(&PreCommitCommitMsgArgs {
            msg_file: msg_file.clone(),
            repo: Some(dir.path().to_path_buf()),
            cache_dir: Some(cache_dir.clone()),
            shared_cas: Some(shared_cas.clone()),
        })
        .expect("no receipt"),
        0
    );
    assert_eq!(fs::read_to_string(&msg_file).expect("read msg"), base_msg);

    // 2. Non-clean receipt in local cache is ignored.
    let invalid_receipt = PreCommitReceipt {
        schema: PRE_COMMIT_RECEIPT_SCHEMA.to_owned(),
        tree_oid: tree_oid.clone(),
        workflow_path: "workflows/pre-commit.ncl".to_owned(),
        workflow_revision: "11112222333344445555".to_owned(),
        succeeded: true,
        strict: true,
        run_sim: true,
        worktree_clean: false,
        passed_nodes: vec!["hygiene-shield".to_owned()],
        skipped_nodes: Vec::new(),
        timestamp_epoch_secs: 1_760_000_000,
        signature_alg: None,
        signer_pubkey_hex: None,
        ed25519_signature_hex: None,
        bao_root_blake3: None,
        signed_at_epoch_secs: None,
        aspen_signed_path: None,
    };
    write_file(
        &cache_dir.join("receipts").join(format!("{tree_oid}.json")),
        &serde_json::to_string_pretty(&invalid_receipt).expect("serialize"),
    );
    assert_eq!(
        run_commit_msg_trailer(&PreCommitCommitMsgArgs {
            msg_file: msg_file.clone(),
            repo: Some(dir.path().to_path_buf()),
            cache_dir: Some(cache_dir.clone()),
            shared_cas: Some(shared_cas.clone()),
        })
        .expect("invalid receipt ignored"),
        0
    );
    assert_eq!(fs::read_to_string(&msg_file).expect("read msg"), base_msg);

    // 3. Valid receipt in shared_cas fallback attaches trailer idempotently before `#` comments.
    let valid_receipt = PreCommitReceipt {
        worktree_clean: true,
        workflow_revision: "abcdef01234599998888".to_owned(),
        ..invalid_receipt
    };
    write_file(
        &shared_cas.join("receipts").join(format!("{tree_oid}.json")),
        &serde_json::to_string_pretty(&valid_receipt).expect("serialize"),
    );
    assert_eq!(
        run_commit_msg_trailer(&PreCommitCommitMsgArgs {
            msg_file: msg_file.clone(),
            repo: Some(dir.path().to_path_buf()),
            cache_dir: Some(cache_dir.clone()),
            shared_cas: Some(shared_cas.clone()),
        })
        .expect("attach trailer from shared_cas"),
        0
    );
    let after_first = fs::read_to_string(&msg_file).expect("read updated msg");
    let expected_trailer = format!("Lattice-Receipt: {tree_oid}:abcdef012345");
    assert!(after_first.contains(&format!("{expected_trailer}\n\n# Please enter")));

    // Re-running is byte-identical.
    assert_eq!(
        run_commit_msg_trailer(&PreCommitCommitMsgArgs {
            msg_file: msg_file.clone(),
            repo: Some(dir.path().to_path_buf()),
            cache_dir: Some(cache_dir),
            shared_cas: Some(shared_cas),
        })
        .expect("idempotent rerun"),
        0
    );
    assert_eq!(fs::read_to_string(&msg_file).expect("read rerun msg"), after_first);
}

#[test]
fn impact_tests_extracts_crates_modules_functions_and_integration_targets() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_git_repo(dir.path());

    write_file(
        &dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo-root\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write_file(
        &dir.path().join("crates/demo-core/Cargo.toml"),
        "[package]\nname = \"demo-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write_file(&dir.path().join("src/alpha/beta.rs"), "pub fn compute_sum(a: u64, b: u64) -> u64 {\n    a + b\n}\n");
    write_file(
        &dir.path().join("crates/demo-core/src/gamma/mod.rs"),
        "pub async fn verify_contract() -> bool {\n    true\n}\n",
    );
    write_file(&dir.path().join("tests/test_smoke.rs"), "#[test]\nfn smoke_works() {}\n");
    run_git(dir.path(), &["add", "."]);

    let report = analyze_impact_tests(dir.path()).expect("analyze impact");
    assert_eq!(report.schema, PRE_COMMIT_IMPACT_TESTS_SCHEMA);
    assert_eq!(report.touched_crates, vec!["demo-core", "demo-root"]);
    assert_eq!(report.module_filters, vec!["alpha::beta", "gamma"]);
    assert_eq!(report.integration_tests.len(), 1);
    assert_eq!(report.integration_tests[0].test_target, "test_smoke");

    let fn_names: Vec<&str> = report.touched_functions.iter().map(|f| f.function.as_str()).collect();
    assert!(fn_names.contains(&"compute_sum"), "fn_names={fn_names:?}");
    assert!(fn_names.contains(&"verify_contract"), "fn_names={fn_names:?}");
    assert!(fn_names.contains(&"smoke_works"), "fn_names={fn_names:?}");

    assert!(
        report
            .recommended_commands
            .contains(&"cargo test --locked -p demo-root --lib alpha::beta".to_owned())
    );
    assert!(report.recommended_commands.contains(&"cargo test --locked -p demo-core --lib gamma".to_owned()));
    assert!(
        report
            .recommended_commands
            .contains(&"cargo test --locked -p demo-root --test test_smoke".to_owned())
    );

    let exit = run_impact_tests(&PreCommitImpactTestsArgs {
        repo: Some(dir.path().to_path_buf()),
        json: true,
    })
    .expect("run impact tests");
    assert_eq!(exit, 0);
}

#[test]
fn secret_scrubber_redacts_escaped_quoted_values_without_leaking_tails() {
    let json = r#"{"X-Api-Key": "abc\"def","Authorization":"Bearer secret-token-value"}"#;
    let scrubbed = scrub_secret_markers(json);
    assert!(scrubbed.contains(r#""X-Api-Key": "[REDACTED_SECRET]""#), "scrubbed={scrubbed}");
    assert!(!scrubbed.contains("def"), "escaped-quote tail leaked: {scrubbed}");
    let single = scrub_secret_markers("password = 'abc\\def'");
    assert_eq!(single, "password = '[REDACTED_SECRET]'");
    let bare = scrub_secret_markers("api_key=plainsecret");
    assert_eq!(bare, "api_key=[REDACTED_SECRET]");
}
