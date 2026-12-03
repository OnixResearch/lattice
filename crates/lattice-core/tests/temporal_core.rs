use lattice_core::temporal::{
    MAX_HEARTBEAT_PAYLOAD_BYTES, MAX_RETRY_ATTEMPTS, MAX_SCATTER_ITEMS, MAX_SCATTER_PARALLEL,
    MAX_SEARCH_ATTRIBUTES, MAX_SEARCH_ATTR_STRING_VALUE_BYTES,
};
use lattice_core::{
    HeartbeatError, HeartbeatPolicy, HeartbeatRecord, HeartbeatStatus, RetryDecision, RetryError,
    RetryPolicy, ScatterError, ScatterItem, ScatterPlan, ScatterPolicy, SearchAttrError,
    SearchAttributeValue, SearchAttributes, SearchFilter, evaluate_heartbeat, evaluate_retry,
    matches_filters, plan_scatter,
};
use serde_json::json;

// ============================================================================
// #57 Typed Retry Policies
// ============================================================================

#[test]
fn retry_policy_validation_enforces_hard_bounds() {
    let valid_min = RetryPolicy {
        max_attempts: 1,
        initial_interval_ms: 1,
        backoff_coefficient: 1.0,
        max_interval_ms: 1,
        jitter: false,
        non_retryable_error_codes: vec!["E_FROZEN_TENSOR".to_owned()],
    };
    assert_eq!(valid_min.validate(), Ok(()));

    let valid_max = RetryPolicy {
        max_attempts: MAX_RETRY_ATTEMPTS,
        initial_interval_ms: 500,
        backoff_coefficient: 2.5,
        max_interval_ms: 30_000,
        jitter: true,
        non_retryable_error_codes: vec![],
    };
    assert_eq!(valid_max.validate(), Ok(()));

    assert!(matches!(
        RetryPolicy {
            max_attempts: 0,
            ..RetryPolicy::default()
        }
        .validate(),
        Err(RetryError::InvalidMaxAttempts { got: 0, min: 1, max: 10 })
    ));

    assert!(matches!(
        RetryPolicy {
            max_attempts: 11,
            ..RetryPolicy::default()
        }
        .validate(),
        Err(RetryError::InvalidMaxAttempts { got: 11, min: 1, max: 10 })
    ));

    assert!(matches!(
        RetryPolicy {
            initial_interval_ms: 0,
            ..RetryPolicy::default()
        }
        .validate(),
        Err(RetryError::NonPositiveInterval { .. })
    ));

    assert!(matches!(
        RetryPolicy {
            initial_interval_ms: 5_000,
            max_interval_ms: 1_000,
            ..RetryPolicy::default()
        }
        .validate(),
        Err(RetryError::MaxIntervalBelowInitial {
            initial_interval_ms: 5_000,
            max_interval_ms: 1_000,
        })
    ));

    for bad_coeff in [0.99, 0.0, -2.0, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            RetryPolicy {
                backoff_coefficient: bad_coeff,
                ..RetryPolicy::default()
            }
            .validate(),
            Err(RetryError::InvalidBackoffCoefficient { .. })
        ));
    }

    assert_eq!(
        RetryPolicy {
            non_retryable_error_codes: vec!["   ".to_owned()],
            ..RetryPolicy::default()
        }
        .validate(),
        Err(RetryError::EmptyErrorCode)
    );
}

#[test]
fn retry_evaluation_stops_on_uncertain_effect_non_retryable_and_budget() {
    let policy = RetryPolicy {
        max_attempts: 4,
        initial_interval_ms: 100,
        backoff_coefficient: 2.0,
        max_interval_ms: 1_000,
        jitter: false,
        non_retryable_error_codes: vec![
            "E_FROZEN_TENSOR".to_owned(),
            "E_OOF_RETENTION_LOSS".to_owned(),
            "E_LOCKBOX_REPLAY".to_owned(),
        ],
    };

    // Uncertain effect takes highest precedence: never auto-retry PendingUnobserved.
    assert_eq!(
        evaluate_retry(&policy, 1, "E_TRANSIENT_TIMEOUT", true, 42),
        Ok(RetryDecision::StopUncertainEffect)
    );
    assert_eq!(
        evaluate_retry(&policy, 1, "E_FROZEN_TENSOR", true, 42),
        Ok(RetryDecision::StopUncertainEffect)
    );

    // Non-retryable error codes halt immediately.
    for code in ["E_FROZEN_TENSOR", "E_OOF_RETENTION_LOSS", "E_LOCKBOX_REPLAY"] {
        assert_eq!(
            evaluate_retry(&policy, 1, code, false, 42),
            Ok(RetryDecision::StopNonRetryable)
        );
    }

    // Attempt budget exhaustion stops at max_attempts.
    assert_eq!(
        evaluate_retry(&policy, 4, "E_TRANSIENT_TIMEOUT", false, 42),
        Ok(RetryDecision::StopBudgetExhausted)
    );
    assert_eq!(
        evaluate_retry(&policy, 9, "E_TRANSIENT_TIMEOUT", false, 42),
        Ok(RetryDecision::StopBudgetExhausted)
    );

    // Unchecked policies and 0-based attempts fail closed.
    assert_eq!(
        evaluate_retry(&policy, 0, "E_TRANSIENT_TIMEOUT", false, 42),
        Err(RetryError::InvalidAttemptNumber { got: 0 })
    );
    let invalid_policy = RetryPolicy {
        max_attempts: 25,
        backoff_coefficient: f64::NAN,
        ..RetryPolicy::default()
    };
    assert!(evaluate_retry(&invalid_policy, 1, "E_TEMP", false, 42).is_err());
}

#[test]
fn retry_backoff_and_deterministic_bounded_jitter() {
    let no_jitter = RetryPolicy {
        max_attempts: 6,
        initial_interval_ms: 100,
        backoff_coefficient: 2.0,
        max_interval_ms: 500,
        jitter: false,
        non_retryable_error_codes: vec![],
    };

    assert_eq!(
        evaluate_retry(&no_jitter, 1, "E_TEMP", false, 7),
        Ok(RetryDecision::RetryAfterMs(100))
    );
    assert_eq!(
        evaluate_retry(&no_jitter, 2, "E_TEMP", false, 7),
        Ok(RetryDecision::RetryAfterMs(200))
    );
    assert_eq!(
        evaluate_retry(&no_jitter, 3, "E_TEMP", false, 7),
        Ok(RetryDecision::RetryAfterMs(400))
    );
    assert_eq!(
        evaluate_retry(&no_jitter, 4, "E_TEMP", false, 7),
        Ok(RetryDecision::RetryAfterMs(500))
    );

    let with_jitter = RetryPolicy {
        jitter: true,
        ..no_jitter
    };

    // Deterministic for identical (seed, attempt).
    let d1 = evaluate_retry(&with_jitter, 2, "E_TEMP", false, 999);
    let d2 = evaluate_retry(&with_jitter, 2, "E_TEMP", false, 999);
    assert_eq!(d1, d2);

    // Bounded within [-20%, +20%] of 200ms -> [160, 240] across many seeds.
    let mut distinct = std::collections::BTreeSet::new();
    for seed in 0..64u64 {
        match evaluate_retry(&with_jitter, 2, "E_TEMP", false, seed) {
            Ok(RetryDecision::RetryAfterMs(ms)) => {
                assert!((160..=240).contains(&ms), "jittered delay {ms} out of [160, 240]");
                distinct.insert(ms);
            }
            other => panic!("expected Ok(RetryAfterMs), got {other:?}"),
        }
    }
    assert!(distinct.len() > 5, "jitter should vary across seeds");

    // Never exceeds max_interval_ms even when +20% jitter is applied at ceiling.
    for seed in 0..64u64 {
        match evaluate_retry(&with_jitter, 4, "E_TEMP", false, seed) {
            Ok(RetryDecision::RetryAfterMs(ms)) => {
                assert!((400..=500).contains(&ms), "clamped jitter {ms} out of [400, 500]");
            }
            other => panic!("expected Ok(RetryAfterMs), got {other:?}"),
        }
    }
}

#[test]
fn scatter_canonicalizes_relative_scopes_and_bounds_payloads() {
    let policy = ScatterPolicy::default();
    let overlapping_dot = vec![
        ScatterItem {
            item_key: "a".to_owned(),
            scopes: vec!["pkg/./src".to_owned()],
            payload: json!({"ok": true}),
        },
        ScatterItem {
            item_key: "b".to_owned(),
            scopes: vec!["pkg/src".to_owned()],
            payload: json!({"ok": true}),
        },
    ];
    assert!(matches!(
        plan_scatter(&overlapping_dot, &policy),
        Err(ScatterError::OverlappingScope { .. })
    ));

    let traversal = vec![ScatterItem {
        item_key: "escape".to_owned(),
        scopes: vec!["pkg/../etc".to_owned()],
        payload: json!({}),
    }];
    assert!(matches!(
        plan_scatter(&traversal, &policy),
        Err(ScatterError::InvalidScope { .. })
    ));

    let huge = vec![ScatterItem {
        item_key: "huge".to_owned(),
        scopes: vec!["src/a".to_owned()],
        payload: json!({"blob": "x".repeat(1_100_000)}),
    }];
    assert!(matches!(
        plan_scatter(&huge, &policy),
        Err(ScatterError::PayloadBytesExceeded { .. })
    ));
}

#[test]
fn retry_types_serde_roundtrip() {
    let policy = RetryPolicy::default();
    let json_str = serde_json::to_string(&policy).expect("serialize RetryPolicy");
    let decoded: RetryPolicy = serde_json::from_str(&json_str).expect("deserialize RetryPolicy");
    assert_eq!(policy, decoded);

    for decision in [
        RetryDecision::StopUncertainEffect,
        RetryDecision::StopNonRetryable,
        RetryDecision::StopBudgetExhausted,
        RetryDecision::RetryAfterMs(1250),
    ] {
        let s = serde_json::to_string(&decision).expect("serialize RetryDecision");
        let back: RetryDecision = serde_json::from_str(&s).expect("deserialize RetryDecision");
        assert_eq!(decision, back);
    }
}

// ============================================================================
// #52 Bounded Dynamic Map/Scatter Fan-Out
// ============================================================================

#[test]
fn scatter_policy_validation_enforces_ceilings() {
    assert_eq!(
        ScatterPolicy {
            max_parallel: 1,
            max_items: 1,
            require_disjoint_scopes: true,
        }
        .validate(),
        Ok(())
    );
    assert_eq!(
        ScatterPolicy {
            max_parallel: MAX_SCATTER_PARALLEL,
            max_items: MAX_SCATTER_ITEMS,
            require_disjoint_scopes: false,
        }
        .validate(),
        Ok(())
    );

    assert_eq!(
        ScatterPolicy {
            max_parallel: 0,
            max_items: 10,
            require_disjoint_scopes: true,
        }
        .validate(),
        Err(ScatterError::InvalidMaxParallel { got: 0, min: 1, max: 64 })
    );
    assert_eq!(
        ScatterPolicy {
            max_parallel: 65,
            max_items: 10,
            require_disjoint_scopes: true,
        }
        .validate(),
        Err(ScatterError::InvalidMaxParallel { got: 65, min: 1, max: 64 })
    );
    assert_eq!(
        ScatterPolicy {
            max_parallel: 4,
            max_items: 0,
            require_disjoint_scopes: true,
        }
        .validate(),
        Err(ScatterError::InvalidMaxItems { got: 0, min: 1, max: 256 })
    );
    assert_eq!(
        ScatterPolicy {
            max_parallel: 4,
            max_items: 257,
            require_disjoint_scopes: true,
        }
        .validate(),
        Err(ScatterError::InvalidMaxItems { got: 257, min: 1, max: 256 })
    );
}

#[test]
fn scatter_plan_waves_and_deterministic_slice_ids() {
    let policy = ScatterPolicy {
        max_parallel: 2,
        max_items: 10,
        require_disjoint_scopes: true,
    };
    let items = vec![
        ScatterItem {
            item_key: "shard-a".to_owned(),
            scopes: vec!["crates/foo".to_owned()],
            payload: json!({"seed": 1}),
        },
        ScatterItem {
            item_key: "shard-b".to_owned(),
            scopes: vec!["crates/foobar".to_owned()],
            payload: json!({"seed": 2}),
        },
        ScatterItem {
            item_key: "shard-c".to_owned(),
            scopes: vec!["crates/baz/src/lib.rs".to_owned()],
            payload: json!({"seed": 3}),
        },
        ScatterItem {
            item_key: "shard-d".to_owned(),
            scopes: vec!["docs/notes.md".to_owned()],
            payload: json!({"seed": 4}),
        },
        ScatterItem {
            item_key: "shard-e".to_owned(),
            scopes: vec!["tests/e2e".to_owned()],
            payload: json!({"seed": 5}),
        },
    ];

    let plan1 = plan_scatter(&items, &policy).expect("plan_scatter should succeed");
    let plan2 = plan_scatter(&items, &policy).expect("plan_scatter should be deterministic");
    assert_eq!(plan1, plan2);
    assert_eq!(plan1.total_items, 5);
    assert_eq!(plan1.waves.len(), 3);
    assert_eq!(plan1.waves[0].len(), 2);
    assert_eq!(plan1.waves[1].len(), 2);
    assert_eq!(plan1.waves[2].len(), 1);
    assert_eq!(plan1.waves[2][0].wave_index, 2);
    assert_eq!(plan1.waves[2][0].index, 4);

    let mut ids = std::collections::BTreeSet::new();
    for wave in &plan1.waves {
        assert!(wave.len() <= policy.max_parallel as usize);
        for slice in wave {
            assert!(slice.slice_id.starts_with("slice-"));
            assert!(ids.insert(slice.slice_id.clone()));
        }
    }

    // Serde round-trip.
    let encoded = serde_json::to_string(&plan1).expect("serialize ScatterPlan");
    let decoded: ScatterPlan = serde_json::from_str(&encoded).expect("deserialize ScatterPlan");
    assert_eq!(plan1, decoded);
}

#[test]
fn scatter_plan_fails_closed_on_overlapping_or_invalid_scopes() {
    let policy = ScatterPolicy {
        max_parallel: 4,
        max_items: 8,
        require_disjoint_scopes: true,
    };

    // Exact match after normalization (./ and trailing /).
    let exact_overlap = vec![
        ScatterItem {
            item_key: "a".to_owned(),
            scopes: vec!["./crates/lattice-core/".to_owned()],
            payload: json!({}),
        },
        ScatterItem {
            item_key: "b".to_owned(),
            scopes: vec!["crates/lattice-core".to_owned()],
            payload: json!({}),
        },
    ];
    assert!(matches!(
        plan_scatter(&exact_overlap, &policy),
        Err(ScatterError::OverlappingScope {
            first_item_key,
            second_item_key,
            ..
        }) if first_item_key == "a" && second_item_key == "b"
    ));

    // Parent/child directory containment overlap.
    let nested_overlap = vec![
        ScatterItem {
            item_key: "parent".to_owned(),
            scopes: vec!["crates/lattice-core".to_owned()],
            payload: json!({}),
        },
        ScatterItem {
            item_key: "child".to_owned(),
            scopes: vec!["crates/lattice-core/src/temporal.rs".to_owned()],
            payload: json!({}),
        },
    ];
    assert!(matches!(
        plan_scatter(&nested_overlap, &policy),
        Err(ScatterError::OverlappingScope { .. })
    ));

    // Missing scope fails closed when require_disjoint_scopes is true.
    let missing_scope = vec![ScatterItem {
        item_key: "no-scope".to_owned(),
        scopes: vec![],
        payload: json!({}),
    }];
    assert_eq!(
        plan_scatter(&missing_scope, &policy),
        Err(ScatterError::MissingScope {
            item_key: "no-scope".to_owned()
        })
    );

    // Allowed when require_disjoint_scopes is false.
    let relaxed = ScatterPolicy {
        require_disjoint_scopes: false,
        ..policy
    };
    assert!(plan_scatter(&exact_overlap, &relaxed).is_ok());

    // Empty list and item count exceeded.
    assert_eq!(plan_scatter(&[], &policy), Err(ScatterError::EmptyItems));
    let tiny = ScatterPolicy {
        max_items: 1,
        ..relaxed
    };
    assert_eq!(
        plan_scatter(&exact_overlap, &tiny),
        Err(ScatterError::ItemCountExceeded { got: 2, max: 1 })
    );
}

// ============================================================================
// #56 Activity Heartbeats & Checkpoint Payload
// ============================================================================

#[test]
fn heartbeat_policy_and_record_validation() {
    let policy = HeartbeatPolicy {
        heartbeat_timeout_ms: 15_000,
        max_payload_bytes: MAX_HEARTBEAT_PAYLOAD_BYTES,
    };
    assert_eq!(policy.validate(), Ok(()));

    assert_eq!(
        HeartbeatPolicy {
            heartbeat_timeout_ms: 0,
            max_payload_bytes: 1024,
        }
        .validate(),
        Err(HeartbeatError::NonPositiveTimeout)
    );
    assert_eq!(
        HeartbeatPolicy {
            heartbeat_timeout_ms: 1000,
            max_payload_bytes: MAX_HEARTBEAT_PAYLOAD_BYTES + 1,
        }
        .validate(),
        Err(HeartbeatError::InvalidMaxPayloadBytes {
            got: MAX_HEARTBEAT_PAYLOAD_BYTES + 1,
            max: MAX_HEARTBEAT_PAYLOAD_BYTES,
        })
    );

    let good = HeartbeatRecord {
        run_id: 101,
        node_id: 7,
        recorded_at_ms: 1_700_000_000_000,
        step: 5,
        total_steps: Some(10),
        checkpoint_ref: Some("ckpt://wave-1/step-5".to_owned()),
        progress_summary: Some("compiled 5 of 10 shards".to_owned()),
    };
    assert_eq!(good.validate(&policy), Ok(()));

    // step > total_steps rejected.
    let bad_step = HeartbeatRecord {
        step: 11,
        ..good.clone()
    };
    assert_eq!(
        bad_step.validate(&policy),
        Err(HeartbeatError::StepExceedsTotal {
            step: 11,
            total_steps: 10,
        })
    );

    // Secret-key guard rejects token/secret/password/key case-insensitively.
    for secret_text in [
        "bearer_TOKEN_123",
        "client_secret_ref",
        "db_Password=abc",
        "api_key_ref",
    ] {
        let bad_ckpt = HeartbeatRecord {
            checkpoint_ref: Some(secret_text.to_owned()),
            ..good.clone()
        };
        assert!(matches!(
            bad_ckpt.validate(&policy),
            Err(HeartbeatError::ForbiddenSecretPattern { field, .. }) if field == "checkpoint_ref"
        ));

        let bad_summary = HeartbeatRecord {
            progress_summary: Some(secret_text.to_owned()),
            ..good.clone()
        };
        assert!(matches!(
            bad_summary.validate(&policy),
            Err(HeartbeatError::ForbiddenSecretPattern { field, .. }) if field == "progress_summary"
        ));
    }

    // Payload size ceiling enforced.
    let oversized = HeartbeatRecord {
        progress_summary: Some("a".repeat(MAX_HEARTBEAT_PAYLOAD_BYTES)),
        ..good
    };
    assert!(matches!(
        oversized.validate(&policy),
        Err(HeartbeatError::PayloadTooLarge { max, .. }) if max == MAX_HEARTBEAT_PAYLOAD_BYTES
    ));
}

#[test]
fn evaluate_heartbeat_pure_monotonic_math() {
    assert_eq!(
        evaluate_heartbeat(1_000, 4_500, 10_000),
        HeartbeatStatus::Alive {
            remaining_ms: 6_500
        }
    );
    assert_eq!(
        evaluate_heartbeat(1_000, 11_000, 10_000),
        HeartbeatStatus::TimedOut { overdue_ms: 0 }
    );
    assert_eq!(
        evaluate_heartbeat(1_000, 12_250, 10_000),
        HeartbeatStatus::TimedOut { overdue_ms: 1_250 }
    );
    // Non-monotonic timestamp does not underflow.
    assert_eq!(
        evaluate_heartbeat(5_000, 4_000, 10_000),
        HeartbeatStatus::Alive {
            remaining_ms: 10_000
        }
    );

    let encoded = serde_json::to_string(&HeartbeatStatus::Alive { remaining_ms: 42 })
        .expect("serialize HeartbeatStatus");
    let decoded: HeartbeatStatus =
        serde_json::from_str(&encoded).expect("deserialize HeartbeatStatus");
    assert_eq!(decoded, HeartbeatStatus::Alive { remaining_ms: 42 });
}

// ============================================================================
// #62 Indexed Search Attributes
// ============================================================================

#[test]
fn search_attributes_validation_and_filtering() {
    let mut attrs = SearchAttributes::new();
    assert!(attrs.is_empty());

    attrs
        .insert("campaign.name", SearchAttributeValue::String("wave-19".to_owned()))
        .expect("valid string attr");
    attrs
        .insert("round_index", SearchAttributeValue::Int(12))
        .expect("valid int attr");
    attrs
        .insert("lockbox-ready", SearchAttributeValue::Bool(true))
        .expect("valid bool attr");
    assert_eq!(attrs.len(), 3);
    assert_eq!(attrs.validate(), Ok(()));

    // Invalid keys rejected.
    for bad_key in ["", "Upper", "1leading_digit", "has space", "bad/slash", &"a".repeat(65)] {
        assert!(matches!(
            attrs.insert(bad_key, SearchAttributeValue::Bool(false)),
            Err(SearchAttrError::InvalidKey { .. })
        ));
    }

    // Secret-key patterns rejected.
    for secret_key in ["auth_token", "client.secret", "db-password", "api_key"] {
        assert!(matches!(
            attrs.insert(secret_key, SearchAttributeValue::String("x".to_owned())),
            Err(SearchAttrError::ForbiddenSecretKey { .. })
        ));
    }

    // String value size bound (256 bytes accepted, 257 rejected).
    attrs
        .insert(
            "exact_max",
            SearchAttributeValue::String("x".repeat(MAX_SEARCH_ATTR_STRING_VALUE_BYTES)),
        )
        .expect("256-byte string allowed");
    assert!(matches!(
        attrs.insert(
            "too_long",
            SearchAttributeValue::String("x".repeat(MAX_SEARCH_ATTR_STRING_VALUE_BYTES + 1)),
        ),
        Err(SearchAttrError::ValueTooLarge { got: 257, max: 256, .. })
    ));

    // Filtering (logical AND).
    assert!(matches_filters(&attrs, &[]));
    assert!(matches_filters(
        &attrs,
        &[
            SearchFilter {
                key: "campaign.name".to_owned(),
                expected: SearchAttributeValue::String("wave-19".to_owned()),
            },
            SearchFilter {
                key: "round_index".to_owned(),
                expected: SearchAttributeValue::Int(12),
            },
            SearchFilter {
                key: "lockbox-ready".to_owned(),
                expected: SearchAttributeValue::Bool(true),
            },
        ]
    ));
    assert!(!matches_filters(
        &attrs,
        &[SearchFilter {
            key: "round_index".to_owned(),
            expected: SearchAttributeValue::Int(13),
        }]
    ));
    assert!(!matches_filters(
        &attrs,
        &[SearchFilter {
            key: "missing".to_owned(),
            expected: SearchAttributeValue::Bool(true),
        }]
    ));

    // Serde round-trip.
    let encoded = serde_json::to_string(&attrs).expect("serialize SearchAttributes");
    let decoded: SearchAttributes =
        serde_json::from_str(&encoded).expect("deserialize SearchAttributes");
    assert_eq!(attrs, decoded);
    assert_eq!(decoded.validate(), Ok(()));
}

#[test]
fn search_attributes_enforces_max_32_count() {
    let mut attrs = SearchAttributes::new();
    for i in 0..MAX_SEARCH_ATTRIBUTES {
        attrs
            .insert(format!("attr_{i}"), SearchAttributeValue::Int(i as i64))
            .expect("within 32-attribute ceiling");
    }
    assert_eq!(attrs.len(), MAX_SEARCH_ATTRIBUTES);

    // Updating an existing attribute at capacity succeeds.
    attrs
        .insert("attr_0", SearchAttributeValue::Int(999))
        .expect("updating existing key at capacity should succeed");

    // Inserting a 33rd distinct attribute fails closed.
    assert_eq!(
        attrs.insert("attr_overflow", SearchAttributeValue::Bool(true)),
        Err(SearchAttrError::TooManyAttributes {
            got: MAX_SEARCH_ATTRIBUTES + 1,
            max: MAX_SEARCH_ATTRIBUTES,
        })
    );
}
