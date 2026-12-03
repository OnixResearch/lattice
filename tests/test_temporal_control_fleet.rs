use std::collections::BTreeMap;

use lattice::temporal_control::{
    ContinueAsNewError, ContinueAsNewHandoff, ContinueAsNewLedger, ContinueAsNewPolicy,
    FleetTaskQueue, QueuedWorkItem, RunSearchRecord, SignalError, SignalQueryStore, SignalSpec,
    TaskQueueConfig, TaskQueueError, WorkItemState, open_shared_database,
};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn continue_as_new_policy_bounds_and_multi_generation_lineage_persist() {
    let dir = tempdir().expect("tempdir");

    assert_eq!(
        ContinueAsNewPolicy::new(0, false),
        Err(ContinueAsNewError::InvalidPolicy { max_generations: 0 })
    );
    assert_eq!(
        ContinueAsNewPolicy::new(101, true),
        Err(ContinueAsNewError::InvalidPolicy {
            max_generations: 101
        })
    );

    let policy = ContinueAsNewPolicy::new(3, true).expect("valid policy");
    let root_run_id = 100;

    let (edge1, edge2) = {
        let ledger = ContinueAsNewLedger::open(dir.path()).expect("open ledger");
        assert!(dir.path().join("temporal_control.redb").exists());

        let e1 = ledger
            .admit_next_generation(
                ContinueAsNewHandoff {
                    parent_run_id: root_run_id,
                    workflow_name: "nightly-train".to_string(),
                    workflow_revision: "rev-001".to_string(),
                    generation_index: 1,
                    remaining_budget_units: 500,
                    next_inputs: json!({ "epoch": 1, "checkpoint": "g1" }),
                    operator_approved: true,
                },
                &policy,
            )
            .expect("admit G0->G1");

        let e2 = ledger
            .admit_next_generation(
                ContinueAsNewHandoff {
                    parent_run_id: e1.child_run_id,
                    workflow_name: "nightly-train".to_string(),
                    workflow_revision: "rev-002".to_string(),
                    generation_index: 2,
                    remaining_budget_units: 250,
                    next_inputs: json!({ "epoch": 2, "checkpoint": "g2" }),
                    operator_approved: true,
                },
                &policy,
            )
            .expect("admit G1->G2");

        assert_eq!(e1.parent_run_id, root_run_id);
        assert_eq!(e1.child_run_id, 101);
        assert_eq!(e2.parent_run_id, 101);
        assert_eq!(e2.child_run_id, 102);
        assert_eq!(e1.handoff_blake3.len(), 64);
        assert_ne!(e1.handoff_blake3, e2.handoff_blake3);
        (e1, e2)
    };

    // Reopen from disk to prove redb durability.
    let reopened = ContinueAsNewLedger::open(dir.path()).expect("reopen ledger");
    let chain = reopened.lineage(root_run_id).expect("lineage");
    assert_eq!(chain, vec![edge1.clone(), edge2.clone()]);
    assert_eq!(
        reopened
            .child_inputs(edge2.child_run_id)
            .expect("child inputs"),
        Some(json!({ "epoch": 2, "checkpoint": "g2" }))
    );
}

#[test]
fn continue_as_new_enforces_limits_budget_approval_and_single_fork() {
    let dir = tempdir().expect("tempdir");
    let ledger = ContinueAsNewLedger::open(dir.path()).expect("open ledger");
    let policy = ContinueAsNewPolicy::new(2, true).expect("valid policy");

    // Approval required
    let err = ledger
        .admit_next_generation(
            ContinueAsNewHandoff {
                parent_run_id: 10,
                workflow_name: "wf".to_string(),
                workflow_revision: "r1".to_string(),
                generation_index: 1,
                remaining_budget_units: 100,
                next_inputs: json!({}),
                operator_approved: false,
            },
            &policy,
        )
        .expect_err("must require approval");
    assert_eq!(err, ContinueAsNewError::ApprovalRequired { parent_run_id: 10 });

    // Budget exhausted
    let err = ledger
        .admit_next_generation(
            ContinueAsNewHandoff {
                parent_run_id: 10,
                workflow_name: "wf".to_string(),
                workflow_revision: "r1".to_string(),
                generation_index: 1,
                remaining_budget_units: 0,
                next_inputs: json!({}),
                operator_approved: true,
            },
            &policy,
        )
        .expect_err("must reject zero budget");
    assert_eq!(err, ContinueAsNewError::BudgetExhausted { parent_run_id: 10 });

    // Max generations reached
    let err = ledger
        .admit_next_generation(
            ContinueAsNewHandoff {
                parent_run_id: 10,
                workflow_name: "wf".to_string(),
                workflow_revision: "r1".to_string(),
                generation_index: 2,
                remaining_budget_units: 100,
                next_inputs: json!({}),
                operator_approved: true,
            },
            &policy,
        )
        .expect_err("must reject generation_index >= max_generations");
    assert_eq!(
        err,
        ContinueAsNewError::MaxGenerationsReached {
            generation_index: 2,
            max_generations: 2
        }
    );

    // First valid handoff succeeds
    let edge = ledger
        .admit_next_generation(
            ContinueAsNewHandoff {
                parent_run_id: 10,
                workflow_name: "wf".to_string(),
                workflow_revision: "r1".to_string(),
                generation_index: 1,
                remaining_budget_units: 100,
                next_inputs: json!({ "step": "next" }),
                operator_approved: true,
            },
            &policy,
        )
        .expect("first handoff succeeds");
    assert_eq!(edge.child_run_id, 11);

    // Duplicate handoff from same parent_run_id is forbidden (at-most-one fork)
    let err = ledger
        .admit_next_generation(
            ContinueAsNewHandoff {
                parent_run_id: 10,
                workflow_name: "wf".to_string(),
                workflow_revision: "r1".to_string(),
                generation_index: 1,
                remaining_budget_units: 100,
                next_inputs: json!({ "step": "fork" }),
                operator_approved: true,
            },
            &policy,
        )
        .expect_err("duplicate fork must fail");
    assert_eq!(err, ContinueAsNewError::AlreadyContinued { parent_run_id: 10 });
}

#[test]
fn signals_auth_validation_deterministic_order_and_readonly_queries() {
    let dir = tempdir().expect("tempdir");
    let spec = SignalSpec {
        name: "approve_deploy".to_string(),
        required_keys: vec!["approver".to_string(), "ticket".to_string()],
        max_payload_bytes: 128,
    };

    {
        let store = SignalQueryStore::open(dir.path()).expect("open signal store");

        // Fail closed when unauthorized
        assert_eq!(
            store.send_signal(
                42,
                &spec,
                json!({ "approver": "alice", "ticket": "OPS-1" }),
                1_000,
                false,
            ),
            Err(SignalError::Unauthorized {
                run_id: 42,
                signal_name: "approve_deploy".to_string(),
            })
        );

        // Missing required key
        assert_eq!(
            store.send_signal(42, &spec, json!({ "approver": "alice" }), 1_001, true),
            Err(SignalError::MissingRequiredKey {
                key: "ticket".to_string(),
            })
        );

        // Non-object payload when required_keys non-empty
        assert_eq!(
            store.send_signal(42, &spec, json!(["not", "an", "object"]), 1_002, true),
            Err(SignalError::PayloadNotObject)
        );

        // Oversized payload
        let huge = "x".repeat(200);
        let err = store
            .send_signal(
                42,
                &spec,
                json!({ "approver": "alice", "ticket": huge }),
                1_003,
                true,
            )
            .expect_err("oversized payload must fail");
        assert!(matches!(err, SignalError::PayloadTooLarge { .. }));

        // Valid ordered signals
        let s1 = store
            .send_signal(
                42,
                &spec,
                json!({ "approver": "alice", "ticket": "OPS-1" }),
                2_000,
                true,
            )
            .expect("signal 1");
        let s2 = store
            .send_signal(
                42,
                &spec,
                json!({ "approver": "bob", "ticket": "OPS-2" }),
                2_500,
                true,
            )
            .expect("signal 2");
        assert_eq!(s1.seq, 1);
        assert_eq!(s2.seq, 2);
        assert_eq!(s1.event_blake3.len(), 64);
        assert_ne!(s1.event_blake3, s2.event_blake3);

        store
            .upsert_run_record(RunSearchRecord {
                run_id: 42,
                workflow_name: "deploy-fleet".to_string(),
                status: "running".to_string(),
                search_attributes: BTreeMap::from([
                    ("env".to_string(), json!("prod")),
                    ("tier".to_string(), json!(1)),
                ]),
                latest_heartbeat: Some(json!({ "step": "canary", "pct": 50 })),
            })
            .expect("upsert run record");
    }

    // Reopen and verify deterministic order + read-only queries
    let reopened = SignalQueryStore::open(dir.path()).expect("reopen signal store");
    let listed = reopened.list_signals(42).expect("list signals");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].seq, 1);
    assert_eq!(listed[1].seq, 2);

    let status = reopened.query_run(42, "status").expect("status query");
    assert_eq!(status["status"], json!("running"));
    assert_eq!(status["workflow_name"], json!("deploy-fleet"));

    let pending = reopened
        .query_run(42, "pending_signals")
        .expect("pending_signals query");
    assert_eq!(pending["count"], json!(2));

    let hb = reopened
        .query_run(42, "latest_heartbeat")
        .expect("latest_heartbeat query");
    assert_eq!(hb["latest_heartbeat"]["pct"], json!(50));

    let full = reopened.query_run(42, "full").expect("full query");
    assert_eq!(full["search_attributes"]["env"], json!("prod"));
    assert_eq!(full["pending_signals"].as_array().map(Vec::len), Some(2));

    assert_eq!(
        reopened.query_run(42, "nonexistent"),
        Err(SignalError::UnknownQuery {
            query_name: "nonexistent".to_string(),
        })
    );
    assert_eq!(
        reopened.query_run(999, "status"),
        Err(SignalError::RunNotFound { run_id: 999 })
    );
}

#[test]
fn indexed_run_search_attributes_filter_and_reindex_on_update() {
    let dir = tempdir().expect("tempdir");
    let store = SignalQueryStore::open(dir.path()).expect("open signal store");

    store
        .upsert_run_record(RunSearchRecord {
            run_id: 1,
            workflow_name: "eval".to_string(),
            status: "running".to_string(),
            search_attributes: BTreeMap::from([
                ("cluster".to_string(), json!("spark")),
                ("env".to_string(), json!("prod")),
                ("gpu".to_string(), json!(true)),
            ]),
            latest_heartbeat: None,
        })
        .expect("upsert 1");

    store
        .upsert_run_record(RunSearchRecord {
            run_id: 2,
            workflow_name: "eval".to_string(),
            status: "completed".to_string(),
            search_attributes: BTreeMap::from([
                ("cluster".to_string(), json!("spark")),
                ("env".to_string(), json!("staging")),
                ("gpu".to_string(), json!(true)),
            ]),
            latest_heartbeat: None,
        })
        .expect("upsert 2");

    store
        .upsert_run_record(RunSearchRecord {
            run_id: 3,
            workflow_name: "lint".to_string(),
            status: "running".to_string(),
            search_attributes: BTreeMap::from([
                ("cluster".to_string(), json!("aspen")),
                ("env".to_string(), json!("prod")),
            ]),
            latest_heartbeat: None,
        })
        .expect("upsert 3");

    // Multi-attribute intersection: cluster=spark AND env=prod -> only run 1
    let filters = BTreeMap::from([
        ("cluster".to_string(), json!("spark")),
        ("env".to_string(), json!("prod")),
    ]);
    let matched = store.query_runs_where(&filters).expect("query_runs_where");
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].run_id, 1);

    // Re-upsert run 2 to env=prod; old staging index entry must be purged
    store
        .upsert_run_record(RunSearchRecord {
            run_id: 2,
            workflow_name: "eval".to_string(),
            status: "running".to_string(),
            search_attributes: BTreeMap::from([
                ("cluster".to_string(), json!("spark")),
                ("env".to_string(), json!("prod")),
            ]),
            latest_heartbeat: None,
        })
        .expect("re-upsert 2");

    let matched = store.query_runs_where(&filters).expect("query after update");
    let ids: Vec<u64> = matched.iter().map(|r| r.run_id).collect();
    assert_eq!(ids, vec![1, 2]);

    let staging_only = BTreeMap::from([("env".to_string(), json!("staging"))]);
    assert!(
        store
            .query_runs_where(&staging_only)
            .expect("query staging")
            .is_empty()
    );
}

#[test]
fn fleet_task_queue_capabilities_concurrency_heartbeats_completion_and_failover() {
    let dir = tempdir().expect("tempdir");
    let gpu_queue_cfg = TaskQueueConfig {
        queue_name: "gpu:spark-gb10".to_string(),
        max_concurrent: 1,
        lease_timeout_ms: 5_000,
    };

    let item1 = QueuedWorkItem {
        item_id: "job-001".to_string(),
        queue_name: "gpu:spark-gb10".to_string(),
        workflow_name: "train-step".to_string(),
        workflow_revision: "rev-sha256-aaa".to_string(),
        run_id: 10,
        node_id: 1,
        required_capabilities: vec!["gpu:gb10".to_string(), "cuda:12".to_string()],
        payload_blake3: "deadbeef".to_string(),
    };
    let item2 = QueuedWorkItem {
        item_id: "job-002".to_string(),
        queue_name: "gpu:spark-gb10".to_string(),
        workflow_name: "train-step".to_string(),
        workflow_revision: "rev-sha256-bbb".to_string(),
        run_id: 10,
        node_id: 2,
        required_capabilities: vec!["gpu:gb10".to_string()],
        payload_blake3: "cafebabe".to_string(),
    };

    let lease1 = {
        let queue = FleetTaskQueue::open(dir.path()).expect("open queue");
        queue.enqueue(item1.clone(), 1_000).expect("enqueue 1");
        queue.enqueue(item2.clone(), 1_010).expect("enqueue 2");

        // Duplicate enqueue rejected
        assert_eq!(
            queue.enqueue(item1.clone(), 1_020),
            Err(TaskQueueError::DuplicateItem {
                item_id: "job-001".to_string()
            })
        );

        // CPU worker lacks gpu:gb10 capability -> gets None
        let cpu_caps = vec!["cpu:x86_64".to_string()];
        assert_eq!(
            queue
                .lease_next("aspen3-cpu", &cpu_caps, &gpu_queue_cfg, 1_100)
                .expect("lease_next cpu"),
            None
        );

        // Spark worker with full capabilities gets job-001 pinned to rev-sha256-aaa
        let spark_caps = vec!["gpu:gb10".to_string(), "cuda:12".to_string()];
        let lease1 = queue
            .lease_next("spark-a0a0", &spark_caps, &gpu_queue_cfg, 1_200)
            .expect("lease_next spark-a0a0")
            .expect("expected lease for job-001");
        assert_eq!(lease1.item_id, "job-001");
        assert_eq!(lease1.worker_id, "spark-a0a0");
        assert_eq!(lease1.workflow_revision, "rev-sha256-aaa");
        assert_eq!(lease1.expires_at_ms, 6_200);

        // max_concurrent = 1 blocks second spark worker while lease1 is active
        assert_eq!(
            queue
                .lease_next("spark-6d1b", &spark_caps, &gpu_queue_cfg, 2_000)
                .expect("lease_next blocked"),
            None
        );

        // #56 Heartbeat extends lease and stores progress
        let extended = queue
            .heartbeat_lease(
                &lease1.item_id,
                &lease1.lease_token,
                4_000,
                5_000,
                Some(json!({ "batch": 40, "loss": 0.42 })),
            )
            .expect("heartbeat_lease");
        assert_eq!(extended.expires_at_ms, 9_000);

        // Wrong token rejected
        assert_eq!(
            queue.heartbeat_lease(&lease1.item_id, "wrong-token", 4_500, 5_000, None),
            Err(TaskQueueError::InvalidLeaseToken {
                item_id: "job-001".to_string()
            })
        );

        extended
    };

    // Simulate spark-a0a0 crash after t=9_000 and reopen queue from disk
    let reopened = FleetTaskQueue::open(dir.path()).expect("reopen queue");

    // Heartbeat after expiry fails closed with LeaseExpired
    assert_eq!(
        reopened.heartbeat_lease(&lease1.item_id, &lease1.lease_token, 9_000, 5_000, None),
        Err(TaskQueueError::LeaseExpired {
            item_id: "job-001".to_string(),
            expires_at_ms: 9_000,
            now_ms: 9_000,
        })
    );

    // Regression: completion at exact lease deadline BEFORE reclamation MUST fail closed!
    assert_eq!(
        reopened.complete_lease(&lease1.item_id, &lease1.lease_token, "out-at-expiry", 9_000),
        Err(TaskQueueError::LeaseExpired {
            item_id: "job-001".to_string(),
            expires_at_ms: 9_000,
            now_ms: 9_000,
        })
    );

    // Second claimant cannot raise registered max_concurrent above coordinator policy (1).
    let inflated_cfg = TaskQueueConfig {
        queue_name: "gpu:spark-gb10".to_string(),
        max_concurrent: 4,
        lease_timeout_ms: 5_000,
    };
    assert!(matches!(
        reopened.lease_next("rogue-worker", &["gpu:gb10".to_string()], &inflated_cfg, 8_000),
        Err(TaskQueueError::PolicyViolation { .. })
    ));

    // Reclaim expired leases scoped to queue -> job-001 returns to Queued with preserved progress
    let reclaimed = reopened
        .reclaim_expired_leases_for_queue("gpu:spark-gb10", 9_000)
        .expect("reclaim_expired_leases_for_queue");
    assert_eq!(reclaimed, vec!["job-001".to_string()]);

    let rec = reopened
        .get_item("job-001")
        .expect("get_item")
        .expect("record exists");
    assert_eq!(rec.state, WorkItemState::Queued);
    assert_eq!(rec.progress, Some(json!({ "batch": 40, "loss": 0.42 })));

    // Healthy failover worker spark-6d1b leases job-001 with a fresh lease token
    let spark_caps = vec!["gpu:gb10".to_string(), "cuda:12".to_string()];
    let failover_lease = reopened
        .lease_next("spark-6d1b", &spark_caps, &gpu_queue_cfg, 9_100)
        .expect("failover lease")
        .expect("expected failover lease");
    assert_eq!(failover_lease.item_id, "job-001");
    assert_eq!(failover_lease.worker_id, "spark-6d1b");
    assert_ne!(failover_lease.lease_token, lease1.lease_token);

    // Stale token from crashed worker cannot complete the lease
    assert_eq!(
        reopened.complete_lease(&lease1.item_id, &lease1.lease_token, "out-stale", 9_200),
        Err(TaskQueueError::InvalidLeaseToken {
            item_id: "job-001".to_string()
        })
    );

    // Healthy worker completes job-001, freeing concurrency slot for job-002
    let completed = reopened
        .complete_lease(
            &failover_lease.item_id,
            &failover_lease.lease_token,
            "blake3-out-001",
            9_200,
        )
        .expect("complete_lease");
    assert_eq!(completed.state, WorkItemState::Completed);
    assert_eq!(completed.output_digest.as_deref(), Some("blake3-out-001"));

    let lease2 = reopened
        .lease_next("spark-e442", &spark_caps, &gpu_queue_cfg, 9_500)
        .expect("lease job-002")
        .expect("expected lease for job-002");
    assert_eq!(lease2.item_id, "job-002");
    assert_eq!(lease2.workflow_revision, "rev-sha256-bbb");
}

#[test]
fn shared_temporal_control_database_hosts_all_three_subsystems() {
    let dir = tempdir().expect("tempdir");
    let db = open_shared_database(dir.path()).expect("open shared db");

    let ledger = ContinueAsNewLedger::from_database(db.clone()).expect("ledger");
    let signals = SignalQueryStore::from_database(db.clone()).expect("signals");
    let queue = FleetTaskQueue::from_database(db).expect("queue");

    let policy = ContinueAsNewPolicy::new(5, false).expect("policy");
    let edge = ledger
        .admit_next_generation(
            ContinueAsNewHandoff {
                parent_run_id: 1,
                workflow_name: "shared-wf".to_string(),
                workflow_revision: "rev-1".to_string(),
                generation_index: 1,
                remaining_budget_units: 10,
                next_inputs: json!({ "k": "v" }),
                operator_approved: false,
            },
            &policy,
        )
        .expect("admit");

    signals
        .upsert_run_record(RunSearchRecord {
            run_id: edge.child_run_id,
            workflow_name: "shared-wf".to_string(),
            status: "queued".to_string(),
            search_attributes: BTreeMap::from([("gen".to_string(), json!(1))]),
            latest_heartbeat: None,
        })
        .expect("upsert");

    queue
        .enqueue(
            QueuedWorkItem {
                item_id: format!("run-{}-n1", edge.child_run_id),
                queue_name: "cpu:x86_64".to_string(),
                workflow_name: "shared-wf".to_string(),
                workflow_revision: "rev-1".to_string(),
                run_id: edge.child_run_id,
                node_id: 1,
                required_capabilities: vec!["cpu:x86_64".to_string()],
                payload_blake3: edge.handoff_blake3.clone(),
            },
            100,
        )
        .expect("enqueue");

    assert_eq!(ledger.lineage(1).expect("lineage").len(), 1);
    assert_eq!(
        signals
            .query_run(edge.child_run_id, "status")
            .expect("query")["status"],
        json!("queued")
    );
    assert_eq!(queue.list_queue_items("cpu:x86_64").expect("list").len(), 1);
}
