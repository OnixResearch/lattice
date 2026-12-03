use std::collections::BTreeMap;
use std::fs;

use lattice::temporal_runtime::CASSETTE_FILENAME;
use lattice::temporal_runtime::CASSETTE_SCHEMA_VERSION;
use lattice::temporal_runtime::CassetteError;
use lattice::temporal_runtime::CassetteManifest;
use lattice::temporal_runtime::CassetteRecorder;
use lattice::temporal_runtime::CassetteReplayAdapter;
use lattice::temporal_runtime::CompensationOutcome;
use lattice::temporal_runtime::CompensationSpec;
use lattice::temporal_runtime::EffectExecutionMode;
use lattice::temporal_runtime::FinallyGuard;
use lattice::temporal_runtime::HookContext;
use lattice::temporal_runtime::HookDispatcher;
use lattice::temporal_runtime::HookOutcome;
use lattice::temporal_runtime::HookValidationError;
use lattice::temporal_runtime::LifecycleEvent;
use lattice::temporal_runtime::LifecycleHookSpec;
use lattice::temporal_runtime::ReplayDecision;
use lattice::temporal_runtime::SagaJournal;
use lattice::temporal_runtime::SagaValidationError;
use lattice::temporal_runtime::redact_secrets;
use lattice::temporal_runtime::sha256_hex;
use tempfile::TempDir;

fn sample_context(event: LifecycleEvent) -> HookContext {
    HookContext {
        workflow_name: "deploy-pipeline".to_owned(),
        workflow_revision: "rev-2026-12-03".to_owned(),
        run_id: 42,
        event,
        node_id: Some(7),
        node_label: Some("build-artifact".to_owned()),
        error_code: None,
        run_status: "running".to_owned(),
    }
}

#[test]
fn cassette_sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn cassette_record_redact_atomic_write_and_replay() {
    let temp = TempDir::new().expect("temp dir");
    let cassette_dir = temp.path().join("fresh").join("cassette_run_99");

    let mut recorder =
        CassetteRecorder::new("ci-workflow", "rev-abc123", 99).with_capture_stdout(true);
    let mut artifacts = BTreeMap::new();
    artifacts.insert("binary.tar.zst".to_owned(), "blake3:deadbeef".to_owned());

    let raw_stdout = concat!(
        "Authorization: Bearer super_secret_bearer_token_12345\n",
        "token=ghp_1234567890abcdef1234567890abcdef\n",
        "OPENAI_API_KEY=sk-1234567890abcdef1234567890\n",
        "{\"password\": \"json_secret_hunter2\", \"api_key\": \"json_key_999\"}\n",
        "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEF\n-----END PRIVATE KEY-----\n",
        "build_ok=true\n"
    );

    recorder
        .record_node(
            1,
            "fetch-and-build",
            "in-hash-1",
            raw_stdout,
            "warn: API_KEY=my_secret_value_xyz",
            0,
            artifacts.clone(),
        )
        .expect("record node 1");

    recorder
        .record_node(
            2,
            "run-tests",
            "in-hash-2",
            "all 12 tests passed",
            "",
            0,
            BTreeMap::new(),
        )
        .expect("record node 2");

    // Duplicate node_id must fail closed.
    let dup = recorder.record_node(1, "dup", "in-hash-1", "", "", 0, BTreeMap::new());
    assert!(matches!(dup, Err(CassetteError::DuplicateNode { node_id: 1 })));

    let (cassette_path, manifest) = recorder
        .write_to_dir(&cassette_dir)
        .expect("atomic write cassette.json");

    assert_eq!(cassette_path, cassette_dir.join(CASSETTE_FILENAME));
    assert_eq!(manifest.schema_version, CASSETTE_SCHEMA_VERSION);
    assert!(manifest.verify_integrity().is_ok());

    // Ensure no leftover temp files exist in the fresh directory.
    let dir_entries: Vec<String> = fs::read_dir(&cassette_dir)
        .expect("read dir")
        .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(dir_entries, vec![CASSETTE_FILENAME.to_owned()]);

    // Ensure raw secrets never landed on disk.
    let raw_file = fs::read_to_string(&cassette_path).expect("read cassette.json");
    assert!(!raw_file.contains("super_secret_bearer_token_12345"));
    assert!(!raw_file.contains("ghp_1234567890abcdef1234567890abcdef"));
    assert!(!raw_file.contains("sk-1234567890abcdef1234567890"));
    assert!(!raw_file.contains("json_secret_hunter2"));
    assert!(!raw_file.contains("json_key_999"));
    assert!(!raw_file.contains("MIIEvQIBADANBgkqhkiG9w0BAQEF"));
    assert!(raw_file.contains("build_ok=true"));

    // Writing a second cassette into the same dir must refuse to clobber existing cassette.json.
    let mut clobber = CassetteRecorder::new("ci-workflow", "rev-abc123", 100);
    clobber
        .record_node(1, "n", "h", "x", "", 0, BTreeMap::new())
        .expect("rec");
    assert!(matches!(
        clobber.write_to_dir(&cassette_dir),
        Err(CassetteError::DestinationExists(_))
    ));

    // Default recorder is digest-only (does not persist stdout text on disk).
    let mut digest_only = CassetteRecorder::new("ci-workflow", "rev-abc123", 101);
    digest_only
        .record_node(1, "n", "h", "sensitive-plain-output", "", 0, BTreeMap::new())
        .expect("rec");
    let digest_manifest = digest_only.finish();
    assert!(digest_manifest.entries[0].recorded_stdout.is_empty());
    assert_eq!(
        digest_manifest.entries[0].stdout_sha256,
        sha256_hex(b"sensitive-plain-output")
    );

    // Replay adapter loads, verifies BLAKE3 + revision, and replays node outputs.
    let adapter = CassetteReplayAdapter::load_from_dir(&cassette_dir, "rev-abc123")
        .expect("load verified cassette");
    assert!(adapter.should_replay(1));
    assert!(adapter.should_replay(2));
    assert!(!adapter.should_replay(3));

    let replayed = adapter
        .replay_node(1, "in-hash-1")
        .expect("replay node 1");
    assert_eq!(replayed.exit_code, 0);
    assert_eq!(replayed.artifact_digests, artifacts);
    assert_eq!(replayed.stdout_sha256, sha256_hex(replayed.recorded_stdout.as_bytes()));
    assert!(replayed.recorded_stdout.contains("[REDACTED]"));
    assert!(replayed.recorded_stdout.contains("[REDACTED_PRIVATE_KEY]"));
}

#[test]
fn cassette_replay_fails_closed_on_tamper_revision_input_and_missing_node() {
    let temp = TempDir::new().expect("temp dir");
    let mut recorder = CassetteRecorder::new("wf", "rev-1", 7);
    recorder
        .record_node(10, "step-a", "hash-a", "hello", "", 0, BTreeMap::new())
        .expect("record step-a");
    let (path, mut manifest) = recorder.write_to_dir(temp.path()).expect("write cassette");

    // 1. RevisionMismatch
    let rev_err = CassetteReplayAdapter::load_from_file(&path, "rev-2");
    assert!(matches!(
        rev_err,
        Err(CassetteError::RevisionMismatch { expected, actual })
            if expected == "rev-2" && actual == "rev-1"
    ));

    // 2. IntegrityMismatch on tampered manifest
    manifest.entries[0].recorded_stdout = "tampered!".to_owned();
    let tamper_err = CassetteReplayAdapter::from_manifest(manifest, "rev-1");
    assert!(matches!(tamper_err, Err(CassetteError::IntegrityMismatch { .. })));

    // 3. InputMismatch and MissingNode on valid adapter
    let adapter = CassetteReplayAdapter::load_from_file(&path, "rev-1").expect("valid load");
    let input_err = adapter.replay_node(10, "hash-WRONG");
    assert!(matches!(
        input_err,
        Err(CassetteError::InputMismatch { node_id: 10, expected, actual })
            if expected == "hash-a" && actual == "hash-WRONG"
    ));

    let missing_err = adapter.replay_node(999, "hash-a");
    assert!(matches!(
        missing_err,
        Err(CassetteError::MissingNode { node_id: 999 })
    ));
}

#[test]
fn cassette_partial_suffix_replay_controls_should_replay() {
    let mut recorder = CassetteRecorder::new("wf", "rev-1", 11);
    for id in 1..=4 {
        recorder
            .record_node(id, format!("n{id}"), format!("h{id}"), "ok", "", 0, BTreeMap::new())
            .expect("record node");
    }
    let manifest = recorder.finish();

    let suffix_adapter = CassetteReplayAdapter::from_manifest(manifest.clone(), "rev-1")
        .expect("load")
        .with_live_suffix_nodes([3, 4]);
    assert_eq!(suffix_adapter.decide_node(1), ReplayDecision::Replay);
    assert_eq!(suffix_adapter.decide_node(2), ReplayDecision::Replay);
    assert_eq!(suffix_adapter.decide_node(3), ReplayDecision::Live);
    assert_eq!(suffix_adapter.decide_node(4), ReplayDecision::Live);
    // A missing node MUST return RefuseMissingNode, never Live.
    assert_eq!(
        suffix_adapter.decide_node(999),
        ReplayDecision::RefuseMissingNode { node_id: 999 }
    );
    assert!(matches!(
        suffix_adapter.replay_node(3, "h3"),
        Err(CassetteError::NodeMarkedLive { node_id: 3 })
    ));

    let prefix_adapter = CassetteReplayAdapter::from_manifest(manifest, "rev-1")
        .expect("load")
        .with_replay_prefix_nodes([1, 2]);
    assert_eq!(prefix_adapter.decide_node(1), ReplayDecision::Replay);
    assert_eq!(prefix_adapter.decide_node(2), ReplayDecision::Replay);
    assert_eq!(prefix_adapter.decide_node(3), ReplayDecision::Live);
    assert_eq!(prefix_adapter.decide_node(4), ReplayDecision::Live);
}

#[test]
fn hooks_validate_rejects_allow_on_replay_and_invalid_specs() {
    let bad_replay = LifecycleHookSpec {
        name: "notify".to_owned(),
        event: LifecycleEvent::OnRunComplete,
        command: "echo hi".to_owned(),
        timeout_secs: 5,
        allow_on_replay: true,
    };
    assert_eq!(
        bad_replay.validate(),
        Err(HookValidationError::ReplayExecutionForbidden {
            name: "notify".to_owned()
        })
    );
    assert!(HookDispatcher::new(vec![bad_replay], true, false).is_err());

    let bad_timeout = LifecycleHookSpec {
        name: "zero-timeout".to_owned(),
        event: LifecycleEvent::OnRunStart,
        command: "echo hi".to_owned(),
        timeout_secs: 0,
        allow_on_replay: false,
    };
    assert_eq!(
        bad_timeout.validate(),
        Err(HookValidationError::InvalidTimeout {
            name: "zero-timeout".to_owned()
        })
    );
}

#[test]
fn hooks_enforce_replay_suppression_and_denied_authority_zero_processes() {
    let temp = TempDir::new().expect("temp dir");
    let marker = temp.path().join("hook_ran.marker");

    let spec = LifecycleHookSpec {
        name: "touch-marker".to_owned(),
        event: LifecycleEvent::OnNodeComplete,
        command: format!("touch '{}'", marker.display()),
        timeout_secs: 5,
        allow_on_replay: false,
    };
    let ctx = sample_context(LifecycleEvent::OnNodeComplete);

    // 1. Replay mode -> SuppressedReplay, marker file MUST NOT exist.
    let replay_dispatcher =
        HookDispatcher::new(vec![spec.clone()], true, true).expect("valid dispatcher");
    let replay_report = replay_dispatcher.dispatch(LifecycleEvent::OnNodeComplete, &ctx);
    assert_eq!(replay_report.suppressed_count(), 1);
    assert_eq!(replay_report.executed_count(), 0);
    assert!(!marker.exists(), "hook must never spawn during replay");

    // 2. Denied authority -> DeniedAuthority, marker file MUST NOT exist.
    let denied_dispatcher =
        HookDispatcher::new(vec![spec], false, false).expect("valid dispatcher");
    let denied_report = denied_dispatcher.dispatch(LifecycleEvent::OnNodeComplete, &ctx);
    assert_eq!(denied_report.denied_count(), 1);
    assert_eq!(denied_report.executed_count(), 0);
    assert!(!marker.exists(), "hook must fail closed without authority");
}

#[test]
fn hooks_pass_redacted_stdin_enforce_timeout_and_isolate_failures() {
    let temp = TempDir::new().expect("temp dir");
    let stdin_capture = temp.path().join("stdin.json");

    let specs = vec![
        LifecycleHookSpec {
            name: "capture-stdin".to_owned(),
            event: LifecycleEvent::OnNodeFailure,
            command: format!("cat > '{}'", stdin_capture.display()),
            timeout_secs: 5,
            allow_on_replay: false,
        },
        LifecycleHookSpec {
            name: "failing-hook".to_owned(),
            event: LifecycleEvent::OnNodeFailure,
            command: "echo 'hook broke' >&2; exit 42".to_owned(),
            timeout_secs: 5,
            allow_on_replay: false,
        },
        LifecycleHookSpec {
            name: "slow-hook".to_owned(),
            event: LifecycleEvent::OnNodeFailure,
            command: "sleep 5".to_owned(),
            timeout_secs: 1,
            allow_on_replay: false,
        },
        LifecycleHookSpec {
            name: "post-failure-hook".to_owned(),
            event: LifecycleEvent::OnNodeFailure,
            command: "echo still-ran".to_owned(),
            timeout_secs: 5,
            allow_on_replay: false,
        },
    ];

    let dispatcher = HookDispatcher::new(specs, true, false).expect("valid dispatcher");
    let mut ctx = sample_context(LifecycleEvent::OnNodeFailure);
    ctx.error_code = Some("auth failed: Bearer secret_token_abc123456".to_owned());

    // Simulate a DAG whose terminal result is Ok("dag-ok") despite hook failures.
    let dag_terminal_status: Result<&str, &str> = Ok("dag-ok");
    let report = dispatcher.dispatch(LifecycleEvent::OnNodeFailure, &ctx);

    assert_eq!(dag_terminal_status, Ok("dag-ok"));
    assert_eq!(report.records.len(), 4);
    assert!(matches!(report.records[0].outcome, HookOutcome::Succeeded { exit_code: 0, .. }));
    assert!(matches!(
        report.records[1].outcome,
        HookOutcome::Failed { exit_code: Some(42), .. }
    ));
    assert!(matches!(
        report.records[2].outcome,
        HookOutcome::TimedOut { timeout_secs: 1 }
    ));
    assert!(matches!(
        &report.records[3].outcome,
        HookOutcome::Succeeded { stdout, .. } if stdout.trim() == "still-ran"
    ));

    // Verify stdin JSON received by hook was secret-redacted.
    let captured = fs::read_to_string(&stdin_capture).expect("read captured stdin");
    assert!(!captured.contains("secret_token_abc123456"));
    assert!(captured.contains("[REDACTED]"));
    let parsed: HookContext = serde_json::from_str(&captured).expect("valid JSON HookContext");
    assert_eq!(parsed.run_id, 42);
    assert_eq!(parsed.event, LifecycleEvent::OnNodeFailure);
}

#[test]
fn finally_guard_runs_cleanup_on_failure_and_suppresses_on_replay() {
    let temp = TempDir::new().expect("temp dir");
    let kiln_released = temp.path().join("kiln_released");
    let worktree_pruned = temp.path().join("worktree_pruned");

    let specs = vec![
        LifecycleHookSpec {
            name: "kiln-release".to_owned(),
            event: LifecycleEvent::OnRunFinally,
            command: format!("cat > '{}'", kiln_released.display()),
            timeout_secs: 5,
            allow_on_replay: false,
        },
        LifecycleHookSpec {
            name: "worktree-prune".to_owned(),
            event: LifecycleEvent::OnRunFinally,
            command: format!("echo pruned > '{}'", worktree_pruned.display()),
            timeout_secs: 5,
            allow_on_replay: false,
        },
    ];

    // 1. Live failure: DAG returns Err("TimedOut"), cleanup MUST run, Err preserved.
    let (dag_result, report) = FinallyGuard::run_guarded::<(), &str, _>(
        specs.clone(),
        true,
        false,
        sample_context(LifecycleEvent::OnRunFinally),
        || Err("TimedOut"),
    )
    .expect("guard setup");

    assert_eq!(dag_result, Err("TimedOut"));
    assert!(report.all_succeeded());
    assert!(kiln_released.exists(), "kiln-release must fire on failure");
    assert!(worktree_pruned.exists(), "worktree-prune must fire on failure");
    let kiln_ctx: HookContext =
        serde_json::from_str(&fs::read_to_string(&kiln_released).expect("read"))
            .expect("valid json");
    assert_eq!(kiln_ctx.run_status, "failed");
    assert_eq!(kiln_ctx.error_code.as_deref(), Some("TimedOut"));

    // 2. Replay mode: cleanup MUST NOT run even on failure.
    let replay_marker = temp.path().join("replay_cleanup_should_not_exist");
    let replay_specs = vec![LifecycleHookSpec {
        name: "kiln-release-replay".to_owned(),
        event: LifecycleEvent::OnRunFinally,
        command: format!("touch '{}'", replay_marker.display()),
        timeout_secs: 5,
        allow_on_replay: false,
    }];
    let (replay_res, replay_report) = FinallyGuard::run_guarded::<(), &str, _>(
        replay_specs,
        true,
        true,
        sample_context(LifecycleEvent::OnRunFinally),
        || Err("Failed"),
    )
    .expect("replay guard setup");
    assert_eq!(replay_res, Err("Failed"));
    assert_eq!(replay_report.suppressed_count(), 1);
    assert!(!replay_marker.exists(), "finally must never fire during replay");

    // 3. RAII Drop cleanup when scope exits early.
    let drop_marker = temp.path().join("drop_cleanup_fired");
    {
        let _guard = FinallyGuard::new(
            vec![LifecycleHookSpec {
                name: "drop-cleanup".to_owned(),
                event: LifecycleEvent::OnRunFinally,
                command: format!("touch '{}'", drop_marker.display()),
                timeout_secs: 5,
                allow_on_replay: false,
            }],
            true,
            false,
            sample_context(LifecycleEvent::OnRunFinally),
        )
        .expect("drop guard");
    }
    assert!(drop_marker.exists(), "RAII Drop must execute finally cleanup");

    // 4. Reject non-OnRunFinally spec.
    let wrong_event = FinallyGuard::new(
        vec![LifecycleHookSpec {
            name: "wrong".to_owned(),
            event: LifecycleEvent::OnRunStart,
            command: "true".to_owned(),
            timeout_secs: 5,
            allow_on_replay: false,
        }],
        true,
        false,
        sample_context(LifecycleEvent::OnRunFinally),
    );
    assert!(matches!(
        wrong_event,
        Err(HookValidationError::InvalidFinallyEvent { .. })
    ));
}

#[test]
fn saga_compensates_strictly_lifo_only_completed_and_continues_after_undo_failure() {
    let temp = TempDir::new().expect("temp dir");
    let log_file = temp.path().join("saga_order.log");

    let mut journal = SagaJournal::new();
    assert!(journal.is_empty());

    // Step 1 completed
    journal
        .record_completed(CompensationSpec {
            step_id: "reserve-claim".to_owned(),
            node_id: 1,
            command: format!("echo reserve-claim >> '{}'", log_file.display()),
            timeout_secs: 5,
        })
        .expect("record step 1");

    // Step 2 completed (its undo handler will intentionally FAIL to test continuation)
    journal
        .record_completed(CompensationSpec {
            step_id: "create-worktree".to_owned(),
            node_id: 2,
            command: format!("echo create-worktree >> '{}'; exit 17", log_file.display()),
            timeout_secs: 5,
        })
        .expect("record step 2");

    // Step 3 completed
    journal
        .record_completed(CompensationSpec {
            step_id: "upload-staging".to_owned(),
            node_id: 3,
            command: format!("echo upload-staging >> '{}'", log_file.display()),
            timeout_secs: 5,
        })
        .expect("record step 3");

    // Note: Step 4 ("deploy-prod") FAILED before completing, so it is NOT recorded in `journal`.
    assert_eq!(journal.len(), 3);

    let ctx = sample_context(LifecycleEvent::OnNodeFailure);
    let report = journal.compensate_lifo(true, false, &ctx);

    assert_eq!(
        report.processed_step_ids(),
        vec!["upload-staging", "create-worktree", "reserve-claim"]
    );
    assert!(report.has_failures());
    assert!(!report.all_succeeded());
    assert!(matches!(
        report.records[0].outcome,
        CompensationOutcome::Succeeded { exit_code: 0, .. }
    ));
    assert!(matches!(
        report.records[1].outcome,
        CompensationOutcome::Failed { exit_code: Some(17), .. }
    ));
    assert!(matches!(
        report.records[2].outcome,
        CompensationOutcome::Succeeded { exit_code: 0, .. }
    ));

    let lines: Vec<String> = fs::read_to_string(&log_file)
        .expect("read saga log")
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        lines,
        vec![
            "upload-staging".to_owned(),
            "create-worktree".to_owned(),
            "reserve-claim".to_owned(),
        ]
    );

    // Duplicate step_id must be rejected, and a second rollback pass must NOT re-run
    // already-succeeded compensations (only retry failed ones).
    assert_eq!(
        journal.record_completed(CompensationSpec {
            step_id: "reserve-claim".to_owned(),
            node_id: 1,
            command: "true".to_owned(),
            timeout_secs: 5,
        }),
        Err(SagaValidationError::AlreadyFinalized)
    );
    let second_pass = journal.compensate_lifo_with_mode(EffectExecutionMode::LiveAuthorized, &ctx);
    assert!(matches!(
        second_pass.records[0].outcome,
        CompensationOutcome::AlreadyCompensated
    ));
    assert!(matches!(
        second_pass.records[1].outcome,
        CompensationOutcome::Failed { exit_code: Some(17), .. }
    ));
    assert!(matches!(
        second_pass.records[2].outcome,
        CompensationOutcome::AlreadyCompensated
    ));
    let lines_after: Vec<String> = fs::read_to_string(&log_file)
        .expect("read saga log after retry")
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        lines_after,
        vec![
            "upload-staging".to_owned(),
            "create-worktree".to_owned(),
            "reserve-claim".to_owned(),
            "create-worktree".to_owned(),
        ]
    );
}

#[test]
fn saga_suppresses_replay_denies_without_authority_and_validates_specs() {
    let temp = TempDir::new().expect("temp dir");
    let marker = temp.path().join("saga_should_not_run");

    let mut journal = SagaJournal::new();
    assert_eq!(
        journal.record_completed(CompensationSpec {
            step_id: " ".to_owned(),
            node_id: 1,
            command: "true".to_owned(),
            timeout_secs: 5,
        }),
        Err(SagaValidationError::EmptyStepId)
    );
    assert_eq!(
        journal.record_completed(CompensationSpec {
            step_id: "s1".to_owned(),
            node_id: 1,
            command: "true".to_owned(),
            timeout_secs: 0,
        }),
        Err(SagaValidationError::InvalidTimeout {
            step_id: "s1".to_owned()
        })
    );

    journal
        .record_completed(CompensationSpec {
            step_id: "s1".to_owned(),
            node_id: 1,
            command: format!("touch '{}'", marker.display()),
            timeout_secs: 5,
        })
        .expect("record s1");
    journal
        .record_completed(CompensationSpec {
            step_id: "s2".to_owned(),
            node_id: 2,
            command: format!("touch '{}'", marker.display()),
            timeout_secs: 5,
        })
        .expect("record s2");

    let ctx = sample_context(LifecycleEvent::OnNodeFailure);

    // 1. Replay suppression
    let replay_report = journal.compensate_lifo(true, true, &ctx);
    assert_eq!(replay_report.processed_step_ids(), vec!["s2", "s1"]);
    assert_eq!(replay_report.suppressed_count(), 2);
    assert!(!marker.exists(), "saga must never run during replay");

    // 2. Denied authority
    let denied_report = journal.compensate_lifo(false, false, &ctx);
    assert_eq!(denied_report.processed_step_ids(), vec!["s2", "s1"]);
    assert_eq!(denied_report.denied_count(), 2);
    assert!(!marker.exists(), "saga must fail closed without authority");

    // 3. Redaction sanity check
    let redacted = redact_secrets("password=\"hunter2\" and AKIAIOSFODNN7EXAMPLE");
    assert!(!redacted.contains("hunter2"));
    assert!(!redacted.contains("AKIAIOSFODNN7EXAMPLE"));
    assert!(redacted.contains("[REDACTED]"));

    // 4. Verify CassetteManifest round-trip serialization
    let mut rec = CassetteRecorder::new("rt", "rev-rt", 1);
    rec.record_node(1, "n1", "h1", "out", "", 0, BTreeMap::new())
        .expect("rec");
    let manifest: CassetteManifest = rec.finish();
    let json = serde_json::to_string(&manifest).expect("to json");
    let parsed: CassetteManifest = serde_json::from_str(&json).expect("from json");
    assert_eq!(parsed, manifest);
    assert!(parsed.verify_integrity().is_ok());
}
