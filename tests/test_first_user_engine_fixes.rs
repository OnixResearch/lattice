//! Regression tests for first-user engine fixes (#42, #44, #45, #50a).

use std::collections::HashMap;

use lattice::control_flow::ConditionBranch;
use lattice::control_flow::ConditionNodeConfig;
use lattice::control_flow::ConditionPredicate;
use lattice::control_flow::MergeNodeConfig;
use lattice::control_flow::MergePolicy;
use lattice::engine::executor::Executor;
use lattice::engine::executor::NodeStatus;
use lattice::engine::value::Value;
use lattice::engine::workflow::NodeConfig;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::expressions::ExpressionContext;
use lattice::expressions::ExpressionPortId;
use lattice::expressions::contains_expression;
use lattice::expressions::evaluate_expression_template;
use lattice::expressions::parse_expression_template;
use lattice::expressions::resolve_expression_string;
use lattice::workflow_format::PortableWorkflow;
use lattice::workflow_format::choregraph::lower_portable;
use lattice::workflow_format::portable_to_workflow;
use lattice::workflow_format::workflow_to_portable;

fn step_status(
    results: &[lattice::engine::executor::StepResult],
    node_id: lattice::engine::workflow::NodeId,
) -> &NodeStatus {
    &results.iter().find(|step| step.node_id == node_id).expect("step result for node").status
}

#[tokio::test]
async fn condition_non_matching_branch_skips_downstream_effectful_nodes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let a_file = temp.path().join("a.txt");
    let b_file = temp.path().join("b.txt");
    let b2_file = temp.path().join("b2.txt");

    let mut workflow = Workflow::new("condition-skip-test", WorkflowTimestamp::epoch());
    let src = workflow.add_shell_node("src", "printf PROMOTE");
    let cond = workflow.add_condition_node("gate", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "promote".to_string(),
                predicate: ConditionPredicate::StringEquals("PROMOTE".to_string()),
            },
            ConditionBranch {
                label: "hold".to_string(),
                predicate: ConditionPredicate::StringEquals("HOLD".to_string()),
            },
        ],
    });
    let branch_a =
        workflow.add_shell_node("branch_a", format!("cat > /dev/null; touch '{}' && printf A", a_file.display()));
    let branch_b =
        workflow.add_shell_node("branch_b", format!("cat > /dev/null; touch '{}' && printf B", b_file.display()));
    let branch_b2 =
        workflow.add_shell_node("branch_b2", format!("cat > /dev/null; touch '{}' && printf B2", b2_file.display()));

    let src_stdout = workflow.graph.node(src).expect("src").output_ports[0].id;
    let cond_in = workflow.graph.node(cond).expect("cond").input_ports[0].id;
    let cond_promote = workflow.graph.node(cond).expect("cond").output_ports[0].id;
    let cond_hold = workflow.graph.node(cond).expect("cond").output_ports[1].id;
    let a_in = workflow.graph.node(branch_a).expect("a").input_ports[0].id;
    let b_in = workflow.graph.node(branch_b).expect("b").input_ports[0].id;
    let b_out = workflow.graph.node(branch_b).expect("b").output_ports[0].id;
    let b2_in = workflow.graph.node(branch_b2).expect("b2").input_ports[0].id;

    workflow.graph.add_edge(src_stdout, cond_in).expect("src -> cond");
    workflow.graph.add_edge(cond_promote, a_in).expect("promote -> a");
    workflow.graph.add_edge(cond_hold, b_in).expect("hold -> b");
    workflow.graph.add_edge(b_out, b2_in).expect("b -> b2");

    let mut executor = Executor::new();
    let (_run_id, results) = executor.run(&workflow, &HashMap::new()).await;

    assert!(matches!(step_status(&results, src), NodeStatus::Completed { .. }));
    assert!(matches!(step_status(&results, cond), NodeStatus::Completed { .. }));
    assert!(matches!(step_status(&results, branch_a), NodeStatus::Completed { .. }));
    assert!(matches!(step_status(&results, branch_b), NodeStatus::Skipped));
    assert!(matches!(step_status(&results, branch_b2), NodeStatus::Skipped));

    assert!(a_file.exists(), "matched branch_a must execute");
    assert!(!b_file.exists(), "unmatched branch_b must NOT execute side effects");
    assert!(!b2_file.exists(), "downstream of unmatched branch_b must NOT execute side effects");
}

#[tokio::test]
async fn condition_no_match_skips_all_downstream_branches() {
    let temp = tempfile::tempdir().expect("temp dir");
    let a_file = temp.path().join("a.txt");
    let b_file = temp.path().join("b.txt");

    let mut workflow = Workflow::new("condition-no-match", WorkflowTimestamp::epoch());
    let src = workflow.add_shell_node("src", "printf NEITHER");
    let cond = workflow.add_condition_node("gate", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "promote".to_string(),
                predicate: ConditionPredicate::StringEquals("PROMOTE".to_string()),
            },
            ConditionBranch {
                label: "hold".to_string(),
                predicate: ConditionPredicate::StringEquals("HOLD".to_string()),
            },
        ],
    });
    let branch_a = workflow.add_shell_node("branch_a", format!("cat > /dev/null; touch '{}'", a_file.display()));
    let branch_b = workflow.add_shell_node("branch_b", format!("cat > /dev/null; touch '{}'", b_file.display()));

    let src_stdout = workflow.graph.node(src).expect("src").output_ports[0].id;
    let cond_in = workflow.graph.node(cond).expect("cond").input_ports[0].id;
    let cond_promote = workflow.graph.node(cond).expect("cond").output_ports[0].id;
    let cond_hold = workflow.graph.node(cond).expect("cond").output_ports[1].id;
    let a_in = workflow.graph.node(branch_a).expect("a").input_ports[0].id;
    let b_in = workflow.graph.node(branch_b).expect("b").input_ports[0].id;

    workflow.graph.add_edge(src_stdout, cond_in).expect("src -> cond");
    workflow.graph.add_edge(cond_promote, a_in).expect("promote -> a");
    workflow.graph.add_edge(cond_hold, b_in).expect("hold -> b");

    let mut executor = Executor::new();
    let (_run_id, results) = executor.run(&workflow, &HashMap::new()).await;

    assert!(matches!(step_status(&results, branch_a), NodeStatus::Skipped));
    assert!(matches!(step_status(&results, branch_b), NodeStatus::Skipped));
    assert!(!a_file.exists());
    assert!(!b_file.exists());
}

#[tokio::test]
async fn condition_exclusive_branches_join_cleanly_at_merge_first_and_skip_at_merge_all() {
    let temp = tempfile::tempdir().expect("temp dir");
    let b_file = temp.path().join("b_first.txt");

    // 1. MergePolicy::First should succeed with the active branch without deadlocking.
    let mut workflow = Workflow::new("condition-merge-first", WorkflowTimestamp::epoch());
    let src = workflow.add_shell_node("src", "printf PROMOTE");
    let cond = workflow.add_condition_node("gate", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "promote".to_string(),
                predicate: ConditionPredicate::StringEquals("PROMOTE".to_string()),
            },
            ConditionBranch {
                label: "hold".to_string(),
                predicate: ConditionPredicate::StringEquals("HOLD".to_string()),
            },
        ],
    });
    let branch_a = workflow.add_shell_node("branch_a", "cat > /dev/null; printf ACTIVE_A");
    let branch_b = workflow
        .add_shell_node("branch_b", format!("cat > /dev/null; touch '{}' && printf ACTIVE_B", b_file.display()));
    let merge = workflow.add_merge_node("join", MergeNodeConfig {
        policy: MergePolicy::First,
        required_inputs: vec!["left".to_string(), "right".to_string()],
    });
    let after = workflow.add_shell_node("after", "cat");

    let src_out = workflow.graph.node(src).expect("src").output_ports[0].id;
    let cond_in = workflow.graph.node(cond).expect("cond").input_ports[0].id;
    let cond_promote = workflow.graph.node(cond).expect("cond").output_ports[0].id;
    let cond_hold = workflow.graph.node(cond).expect("cond").output_ports[1].id;
    let a_in = workflow.graph.node(branch_a).expect("a").input_ports[0].id;
    let a_out = workflow.graph.node(branch_a).expect("a").output_ports[0].id;
    let b_in = workflow.graph.node(branch_b).expect("b").input_ports[0].id;
    let b_out = workflow.graph.node(branch_b).expect("b").output_ports[0].id;
    let merge_left = workflow.graph.node(merge).expect("merge").input_ports[0].id;
    let merge_right = workflow.graph.node(merge).expect("merge").input_ports[1].id;
    let merge_out = workflow.graph.node(merge).expect("merge").output_ports[0].id;
    let after_in = workflow.graph.node(after).expect("after").input_ports[0].id;
    let after_out = workflow.graph.node(after).expect("after").output_ports[0].id;

    workflow.graph.add_edge(src_out, cond_in).expect("src -> cond");
    workflow.graph.add_edge(cond_promote, a_in).expect("promote -> a");
    workflow.graph.add_edge(cond_hold, b_in).expect("hold -> b");
    workflow.graph.add_edge(a_out, merge_left).expect("a -> merge.left");
    workflow.graph.add_edge(b_out, merge_right).expect("b -> merge.right");
    workflow.graph.add_edge(merge_out, after_in).expect("merge -> after");

    let mut executor = Executor::new();
    let (_run_id, results) = executor.run(&workflow, &HashMap::new()).await;

    assert!(matches!(step_status(&results, branch_b), NodeStatus::Skipped));
    assert!(!b_file.exists(), "skipped branch_b must not execute");
    assert!(matches!(step_status(&results, merge), NodeStatus::Completed { .. }));
    let NodeStatus::Completed { outputs, .. } = step_status(&results, after) else {
        panic!("after_merge should complete under MergePolicy::First, got {:?}", step_status(&results, after));
    };
    assert_eq!(outputs.get(&after_out).expect("after stdout").as_display_string(), "ACTIVE_A");

    // 2. MergePolicy::All should skip merge and downstream when one required branch was skipped.
    workflow.set_node_config(
        merge,
        NodeConfig::Merge(MergeNodeConfig {
            policy: MergePolicy::All,
            required_inputs: vec!["left".to_string(), "right".to_string()],
        }),
    );
    let (_run_id, all_results) = executor.run(&workflow, &HashMap::new()).await;
    assert!(matches!(step_status(&all_results, branch_b), NodeStatus::Skipped));
    assert!(matches!(step_status(&all_results, merge), NodeStatus::Skipped));
    assert!(matches!(step_status(&all_results, after), NodeStatus::Skipped));
}

#[test]
fn expression_parser_accepts_whitespace_around_pipe_and_escaped_braces() {
    let mut ctx = ExpressionContext::default();
    ctx.insert(0, ExpressionPortId(1), Value::from_string("  hello  ".to_string()));

    let template = parse_expression_template("got {{ node:0:port:1 | trim | upper }}").expect("whitespace around |");
    let evaluated = evaluate_expression_template(&template, &ctx).expect("evaluate");
    assert_eq!(evaluated.text, "got HELLO");

    let spaced_ids = parse_expression_template("{{ node: 0 :port: 1 | trim }}").expect("whitespace around ids");
    assert_eq!(evaluate_expression_template(&spaced_ids, &ctx).expect("evaluate").text, "hello");

    let escaped_only = r"docker inspect --format '\{{.State.Running\}}'";
    assert!(!contains_expression(escaped_only), "escaped braces must not be treated as expressions");
    let resolved_literal = resolve_expression_string(escaped_only, &ctx).expect("unescape literal");
    assert_eq!(resolved_literal.text, "docker inspect --format '{{.State.Running}}'");

    let mixed = r"docker inspect --format '\{{.State.Running\}}' {{ node:0:port:1 | trim }}";
    assert!(contains_expression(mixed));
    let resolved_mixed = resolve_expression_string(mixed, &ctx).expect("mixed escaped + expression");
    assert_eq!(resolved_mixed.text, "docker inspect --format '{{.State.Running}}' hello");
}

#[tokio::test]
async fn portable_import_remaps_expression_node_and_port_ids_and_preserves_escapes() {
    let portable_json = serde_json::json!({
        "meta": {
            "name": "expr-remap-test",
            "description": "1-based IDs with expression references",
            "created": "2026-12-02T00:00:00Z",
            "modified": "2026-12-02T00:00:00Z"
        },
        "nodes": [
            {
                "id": 5,
                "label": "producer",
                "x": 0,
                "y": 0,
                "input_ports": [{ "id": 50, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 51, "label": "stdout", "type_tag": "string" },
                    { "id": 52, "label": "stderr", "type_tag": "string" },
                    { "id": 53, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 7,
                "label": "consumer",
                "x": 100,
                "y": 0,
                "input_ports": [{ "id": 70, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 71, "label": "stdout", "type_tag": "string" },
                    { "id": 72, "label": "stderr", "type_tag": "string" },
                    { "id": 73, "label": "exit", "type_tag": "exitcode" }
                ]
            }
        ],
        "edges": [
            { "source": 51, "target": 70 }
        ],
        "configs": [
            {
                "node_id": 5,
                "kind": "shell",
                "command": "printf '  world  '"
            },
            {
                "node_id": 7,
                "kind": "shell",
                "command": "cat > /dev/null; printf '\\{{.Fmt\\}}:%s:%s' '{{ node:5:port:51 | trim }}' \"$VAL\"",
                "env": [
                    { "key": "VAL", "value": "{{ node:5:port:51 | trim | upper }}" }
                ]
            }
        ]
    });

    let portable: PortableWorkflow = serde_json::from_value(portable_json).expect("deserialize portable");
    let workflow = portable_to_workflow(portable).expect("portable_to_workflow succeeds");
    lower_portable(&workflow_to_portable(&workflow)).expect("choregraph lowering validates remapped expressions");

    let mut executor = Executor::new();
    let (_run_id, results) = executor.run(&workflow, &HashMap::new()).await;
    let consumer = workflow.graph.nodes().find(|n| n.label == "consumer").expect("consumer node");
    let consumer_stdout = consumer.output_ports[0].id;
    let NodeStatus::Completed { outputs, .. } = step_status(&results, consumer.id) else {
        panic!("consumer should complete, got {:?}", step_status(&results, consumer.id));
    };
    assert_eq!(outputs.get(&consumer_stdout).expect("stdout").as_display_string(), "{{.Fmt}}:world:WORLD");
}

#[test]
fn portable_import_rejects_missing_expression_producer_even_when_id_collides_with_renumbered_node() {
    let portable_json = serde_json::json!({
        "meta": {
            "name": "expr-missing-node-test",
            "description": "missing node 0 should not collide with renumbered node 5 -> 0",
            "created": "2026-12-02T00:00:00Z",
            "modified": "2026-12-02T00:00:00Z"
        },
        "nodes": [
            {
                "id": 5,
                "label": "producer",
                "x": 0,
                "y": 0,
                "input_ports": [{ "id": 50, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 51, "label": "stdout", "type_tag": "string" },
                    { "id": 52, "label": "stderr", "type_tag": "string" },
                    { "id": 53, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 7,
                "label": "consumer",
                "x": 100,
                "y": 0,
                "input_ports": [{ "id": 70, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 71, "label": "stdout", "type_tag": "string" },
                    { "id": 72, "label": "stderr", "type_tag": "string" },
                    { "id": 73, "label": "exit", "type_tag": "exitcode" }
                ]
            }
        ],
        "edges": [],
        "configs": [
            {
                "node_id": 5,
                "kind": "shell",
                "command": "printf ok"
            },
            {
                "node_id": 7,
                "kind": "shell",
                "command": "printf '{{ node:0:port:1 }}'"
            }
        ]
    });

    let portable: PortableWorkflow = serde_json::from_value(portable_json).expect("deserialize portable");
    let workflow = portable_to_workflow(portable).expect("portable_to_workflow");
    let err = lower_portable(&workflow_to_portable(&workflow)).expect_err("missing producer must be rejected");
    assert!(err.to_string().contains("invalid expression dependency"), "unexpected error: {err}");
}

#[test]
fn portable_node_config_defaults_shell_fields_on_control_flow_and_shell_nodes() {
    let portable_json = serde_json::json!({
        "meta": {
            "name": "defaults-test",
            "description": "control flow nodes without dummy shell fields",
            "created": "2026-12-02T00:00:00Z",
            "modified": "2026-12-02T00:00:00Z"
        },
        "nodes": [
            {
                "id": 1,
                "label": "src",
                "x": 0,
                "y": 0,
                "input_ports": [{ "id": 10, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 11, "label": "stdout", "type_tag": "string" },
                    { "id": 12, "label": "stderr", "type_tag": "string" },
                    { "id": 13, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 2,
                "label": "gate",
                "x": 100,
                "y": 0,
                "input_ports": [{ "id": 20, "label": "input", "type_tag": "any" }],
                "output_ports": [
                    { "id": 21, "label": "ok", "type_tag": "any" }
                ]
            },
            {
                "id": 3,
                "label": "join",
                "x": 200,
                "y": 0,
                "input_ports": [{ "id": 30, "label": "in", "type_tag": "any" }],
                "output_ports": [
                    { "id": 31, "label": "merged", "type_tag": "any" }
                ]
            }
        ],
        "edges": [
            { "source": 11, "target": 20 },
            { "source": 21, "target": 30 }
        ],
        "configs": [
            {
                "node_id": 1,
                "kind": "shell",
                "command": "printf ok"
            },
            {
                "node_id": 2,
                "kind": "condition",
                "condition_branches": [
                    { "label": "ok", "predicate": "eq:ok" }
                ]
            },
            {
                "node_id": 3,
                "kind": "merge",
                "merge_policy": "first",
                "merge_required_inputs": ["in"]
            }
        ]
    });

    let portable: PortableWorkflow =
        serde_json::from_value(portable_json).expect("control-flow nodes omit shell fields");
    let workflow = portable_to_workflow(portable).expect("portable_to_workflow succeeds");
    let src = workflow.graph.nodes().find(|n| n.label == "src").expect("src");
    let Some(NodeConfig::Shell {
        command,
        cwd,
        env,
        timeout_secs,
        pipe_stdin,
    }) = workflow.node_config(src.id)
    else {
        panic!("expected shell config");
    };
    assert_eq!(command, "printf ok");
    assert_eq!(cwd, &None);
    assert!(env.is_empty());
    assert_eq!(*timeout_secs, 60);
    assert!(*pipe_stdin);
}

fn authorized_context(
    workflow: &Workflow,
    run_id: lattice::engine::executor::RunId,
    store_dir: &std::path::Path,
) -> lattice::engine::effect::execution::RunContext {
    use lattice::engine::effect::execution::RunContextProvider as _;

    let store = lattice::store::Store::new(store_dir.join(format!("run-{}.redb", run_id.0))).expect("effect store");
    let provider =
        lattice::headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow(workflow, run_id)
            .expect("local authority provider");
    provider.load(run_id, Some(store)).expect("local run context")
}

fn build_chained_conditional_merge_workflow(
    ws: &std::path::Path,
    gate1_decision: &str,
    gate2_decision: &str,
) -> Workflow {
    let portable_json = serde_json::json!({
        "meta": {
            "name": "chained-conditional-merge",
            "description": "Mirrors nemotron-phase3-live-rsi.ncl chained Condition -> Merge(First) topology",
            "created": "2026-12-03T00:00:00Z",
            "modified": "2026-12-03T00:00:00Z"
        },
        "nodes": [
            {
                "id": 0, "label": "init", "x": 0, "y": 0,
                "input_ports": [{ "id": 0, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 1, "label": "stdout", "type_tag": "string" },
                    { "id": 2, "label": "stderr", "type_tag": "string" },
                    { "id": 3, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 1, "label": "decide-g1", "x": 1, "y": 0,
                "input_ports": [{ "id": 4, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 5, "label": "stdout", "type_tag": "string" },
                    { "id": 6, "label": "stderr", "type_tag": "string" },
                    { "id": 7, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 2, "label": "gate-g1", "x": 2, "y": 0,
                "input_ports": [{ "id": 8, "label": "value", "type_tag": "any" }],
                "output_ports": [
                    { "id": 9, "label": "promote", "type_tag": "any" },
                    { "id": 10, "label": "hold", "type_tag": "any" }
                ]
            },
            {
                "id": 3, "label": "promote-g2", "x": 3, "y": 0,
                "input_ports": [{ "id": 11, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 12, "label": "stdout", "type_tag": "string" },
                    { "id": 13, "label": "stderr", "type_tag": "string" },
                    { "id": 14, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 4, "label": "hold-g1", "x": 3, "y": 1,
                "input_ports": [{ "id": 15, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 16, "label": "stdout", "type_tag": "string" },
                    { "id": 17, "label": "stderr", "type_tag": "string" },
                    { "id": 18, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 5, "label": "join-g2", "x": 4, "y": 0,
                "input_ports": [
                    { "id": 19, "label": "promote_branch", "type_tag": "any" },
                    { "id": 20, "label": "hold_branch", "type_tag": "any" }
                ],
                "output_ports": [{ "id": 21, "label": "merged", "type_tag": "any" }]
            },
            {
                "id": 6, "label": "controls", "x": 5, "y": 0,
                "input_ports": [{ "id": 22, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 23, "label": "stdout", "type_tag": "string" },
                    { "id": 24, "label": "stderr", "type_tag": "string" },
                    { "id": 25, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 7, "label": "gate-lockbox", "x": 6, "y": 0,
                "input_ports": [{ "id": 26, "label": "value", "type_tag": "any" }],
                "output_ports": [
                    { "id": 27, "label": "promote", "type_tag": "any" },
                    { "id": 28, "label": "hold", "type_tag": "any" }
                ]
            },
            {
                "id": 8, "label": "lockbox", "x": 7, "y": 0,
                "input_ports": [{ "id": 29, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 30, "label": "stdout", "type_tag": "string" },
                    { "id": 31, "label": "stderr", "type_tag": "string" },
                    { "id": 32, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 9, "label": "lockbox-held", "x": 7, "y": 1,
                "input_ports": [{ "id": 33, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 34, "label": "stdout", "type_tag": "string" },
                    { "id": 35, "label": "stderr", "type_tag": "string" },
                    { "id": 36, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 10, "label": "join-lockbox", "x": 8, "y": 0,
                "input_ports": [
                    { "id": 37, "label": "promote_branch", "type_tag": "any" },
                    { "id": 38, "label": "hold_branch", "type_tag": "any" }
                ],
                "output_ports": [{ "id": 39, "label": "merged", "type_tag": "any" }]
            },
            {
                "id": 11, "label": "summary", "x": 9, "y": 0,
                "input_ports": [{ "id": 40, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 41, "label": "stdout", "type_tag": "string" },
                    { "id": 42, "label": "stderr", "type_tag": "string" },
                    { "id": 43, "label": "exit", "type_tag": "exitcode" }
                ]
            }
        ],
        "edges": [
            { "source": 1, "target": 4 },
            { "source": 5, "target": 8 },
            { "source": 9, "target": 11 },
            { "source": 10, "target": 15 },
            { "source": 12, "target": 19 },
            { "source": 16, "target": 20 },
            { "source": 21, "target": 22 },
            { "source": 23, "target": 26 },
            { "source": 27, "target": 29 },
            { "source": 28, "target": 33 },
            { "source": 30, "target": 37 },
            { "source": 34, "target": 38 },
            { "source": 39, "target": 40 }
        ],
        "configs": [
            { "node_id": 0, "kind": "shell", "command": format!("printf '%s' '{}'", ws.display()) },
            { "node_id": 1, "kind": "shell", "command": format!("cat > /dev/null; printf '%s' '{gate1_decision}'") },
            {
                "node_id": 2,
                "kind": "condition",
                "condition_branches": [
                    { "label": "promote", "predicate": "eq:PROMOTE" },
                    { "label": "hold", "predicate": "eq:HOLD" }
                ]
            },
            { "node_id": 3, "kind": "shell", "command": "cat > /dev/null; W='{{ node:0:port:1|trim }}'; touch \"$W/promote1.marker\"; printf 'G2_PROMOTED'" },
            { "node_id": 4, "kind": "shell", "command": "cat > /dev/null; W='{{ node:0:port:1|trim }}'; touch \"$W/hold1.marker\"; printf 'G1_HELD'" },
            { "node_id": 5, "kind": "merge", "merge_policy": "first", "merge_required_inputs": [] },
            { "node_id": 6, "kind": "shell", "command": format!("W='{{{{ node:0:port:1|trim }}}}'; cat > \"$W/controls_in.txt\"; printf '%s' '{gate2_decision}'") },
            {
                "node_id": 7,
                "kind": "condition",
                "condition_branches": [
                    { "label": "promote", "predicate": "eq:PROMOTE" },
                    { "label": "hold", "predicate": "eq:HOLD" }
                ]
            },
            { "node_id": 8, "kind": "shell", "command": "cat > /dev/null; W='{{ node:0:port:1|trim }}'; touch \"$W/promote2.marker\"; printf 'LOCKBOX_GRADED'" },
            { "node_id": 9, "kind": "shell", "command": "cat > /dev/null; W='{{ node:0:port:1|trim }}'; touch \"$W/hold2.marker\"; printf 'LOCKBOX_HELD'" },
            { "node_id": 10, "kind": "merge", "merge_policy": "first", "merge_required_inputs": [] },
            { "node_id": 11, "kind": "shell", "command": "W='{{ node:0:port:1|trim }}'; IN=$(cat); printf '%s' \"$IN\" > \"$W/summary.txt\"; printf '%s' \"$IN\"" }
        ]
    });
    let portable: PortableWorkflow = serde_json::from_value(portable_json).expect("valid portable workflow");
    portable_to_workflow(portable).expect("portable_to_workflow")
}

#[tokio::test]
async fn authorized_condition_merge_first_executes_downstream_on_promote_and_hold_paths() {
    for (gate1, gate2, expected_controls_in, expected_summary) in [
        ("PROMOTE", "PROMOTE", "G2_PROMOTED", "LOCKBOX_GRADED"),
        ("HOLD", "HOLD", "G1_HELD", "LOCKBOX_HELD"),
        ("HOLD", "PROMOTE", "G1_HELD", "LOCKBOX_GRADED"),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let workflow = build_chained_conditional_merge_workflow(temp.path(), gate1, gate2);
        let run_id = lattice::engine::executor::RunId(1);
        let context = authorized_context(&workflow, run_id, temp.path());
        let mut executor = Executor::new();
        let (_id, results) = executor.run_authorized(&workflow, &HashMap::new(), &context).await;

        let by_label = |label: &str| {
            let node = workflow.graph.nodes().find(|n| n.label == label).expect("node");
            step_status(&results, node.id)
        };

        assert!(
            matches!(by_label("join-g2"), NodeStatus::Completed { .. }),
            "join-g2 must complete ({gate1}/{gate2})"
        );
        assert!(
            matches!(by_label("controls"), NodeStatus::Completed { .. }),
            "controls must complete ({gate1}/{gate2})"
        );
        assert!(
            matches!(by_label("join-lockbox"), NodeStatus::Completed { .. }),
            "join-lockbox must complete ({gate1}/{gate2})"
        );
        assert!(
            matches!(by_label("summary"), NodeStatus::Completed { .. }),
            "summary must complete ({gate1}/{gate2})"
        );

        if gate1 == "PROMOTE" {
            assert!(matches!(by_label("promote-g2"), NodeStatus::Completed { .. }));
            assert!(matches!(by_label("hold-g1"), NodeStatus::Skipped));
            assert!(temp.path().join("promote1.marker").exists());
            assert!(!temp.path().join("hold1.marker").exists());
        } else {
            assert!(matches!(by_label("promote-g2"), NodeStatus::Skipped));
            assert!(matches!(by_label("hold-g1"), NodeStatus::Completed { .. }));
            assert!(!temp.path().join("promote1.marker").exists());
            assert!(temp.path().join("hold1.marker").exists());
        }

        if gate2 == "PROMOTE" {
            assert!(matches!(by_label("lockbox"), NodeStatus::Completed { .. }));
            assert!(matches!(by_label("lockbox-held"), NodeStatus::Skipped));
            assert!(temp.path().join("promote2.marker").exists());
            assert!(!temp.path().join("hold2.marker").exists());
        } else {
            assert!(matches!(by_label("lockbox"), NodeStatus::Skipped));
            assert!(matches!(by_label("lockbox-held"), NodeStatus::Completed { .. }));
            assert!(!temp.path().join("promote2.marker").exists());
            assert!(temp.path().join("hold2.marker").exists());
        }

        assert_eq!(
            std::fs::read_to_string(temp.path().join("controls_in.txt")).expect("controls_in"),
            expected_controls_in
        );
        assert_eq!(std::fs::read_to_string(temp.path().join("summary.txt")).expect("summary"), expected_summary);
    }
}

#[tokio::test]
async fn authorized_merge_policies_last_collect_and_all_respect_skipped_branches() {
    for (policy, required_inputs, expect_completed) in [
        (MergePolicy::First, Vec::new(), true),
        (MergePolicy::Last, Vec::new(), true),
        (MergePolicy::Collect, Vec::new(), true),
        (MergePolicy::All, Vec::new(), false),
        (MergePolicy::All, vec!["left".to_string(), "right".to_string()], false),
    ] {
        let mut workflow = Workflow::new("authorized-merge-policy", WorkflowTimestamp::epoch());
        let src = workflow.add_shell_node("src", "printf HOLD");
        let cond = workflow.add_condition_node("gate", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "promote".to_string(),
                    predicate: ConditionPredicate::StringEquals("PROMOTE".to_string()),
                },
                ConditionBranch {
                    label: "hold".to_string(),
                    predicate: ConditionPredicate::StringEquals("HOLD".to_string()),
                },
            ],
        });
        let branch_a = workflow.add_shell_node("branch_a", "cat > /dev/null; printf FROM_A");
        let branch_b = workflow.add_shell_node("branch_b", "cat > /dev/null; printf FROM_B");
        let merge = workflow.add_merge_node("join", MergeNodeConfig {
            policy,
            required_inputs: vec!["left".to_string(), "right".to_string()],
        });
        // Optionally clear required_inputs while retaining the two input ports (as portable Nickel does).
        workflow.set_node_config(
            merge,
            NodeConfig::Merge(MergeNodeConfig {
                policy,
                required_inputs,
            }),
        );
        let after = workflow.add_shell_node("after", "cat");

        let src_out = workflow.graph.node(src).expect("src").output_ports[0].id;
        let cond_in = workflow.graph.node(cond).expect("cond").input_ports[0].id;
        let cond_promote = workflow.graph.node(cond).expect("cond").output_ports[0].id;
        let cond_hold = workflow.graph.node(cond).expect("cond").output_ports[1].id;
        let a_in = workflow.graph.node(branch_a).expect("a").input_ports[0].id;
        let a_out = workflow.graph.node(branch_a).expect("a").output_ports[0].id;
        let b_in = workflow.graph.node(branch_b).expect("b").input_ports[0].id;
        let b_out = workflow.graph.node(branch_b).expect("b").output_ports[0].id;
        let merge_left = workflow.graph.node(merge).expect("merge").input_ports[0].id;
        let merge_right = workflow.graph.node(merge).expect("merge").input_ports[1].id;
        let merge_out = workflow.graph.node(merge).expect("merge").output_ports[0].id;
        let after_in = workflow.graph.node(after).expect("after").input_ports[0].id;
        let after_out = workflow.graph.node(after).expect("after").output_ports[0].id;

        workflow.graph.add_edge(src_out, cond_in).expect("src -> cond");
        workflow.graph.add_edge(cond_promote, a_in).expect("promote -> a");
        workflow.graph.add_edge(cond_hold, b_in).expect("hold -> b");
        workflow.graph.add_edge(a_out, merge_left).expect("a -> merge.left");
        workflow.graph.add_edge(b_out, merge_right).expect("b -> merge.right");
        workflow.graph.add_edge(merge_out, after_in).expect("merge -> after");

        let store_dir = tempfile::tempdir().expect("store tempdir");
        let context = authorized_context(&workflow, lattice::engine::executor::RunId(1), store_dir.path());
        let mut executor = Executor::new();
        let (_run_id, results) = executor.run_authorized(&workflow, &HashMap::new(), &context).await;

        assert!(matches!(step_status(&results, branch_a), NodeStatus::Skipped));
        assert!(
            matches!(step_status(&results, branch_b), NodeStatus::Completed { .. }),
            "branch_b must complete, got {:?}",
            step_status(&results, branch_b)
        );
        if expect_completed {
            assert!(
                matches!(step_status(&results, merge), NodeStatus::Completed { .. }),
                "policy {policy:?} should complete merge"
            );
            let NodeStatus::Completed { outputs, .. } = step_status(&results, after) else {
                panic!("policy {policy:?} should execute downstream node, got {:?}", step_status(&results, after));
            };
            let after_text = outputs.get(&after_out).expect("after stdout").as_display_string();
            if policy == MergePolicy::Collect {
                assert!(after_text.contains("FROM_B"), "collect output should contain active branch: {after_text}");
            } else {
                assert_eq!(after_text, "FROM_B");
            }
        } else {
            assert!(matches!(step_status(&results, merge), NodeStatus::Skipped));
            assert!(matches!(step_status(&results, after), NodeStatus::Skipped));
        }
    }
}

#[tokio::test]
async fn authorized_merge_first_blocks_on_branch_failure_and_on_no_match() {
    for (src_val, fail_branch_a) in [("PROMOTE", true), ("NEITHER", false)] {
        let mut workflow = Workflow::new("merge-safety", WorkflowTimestamp::epoch());
        let src = workflow.add_shell_node("src", format!("printf {src_val}"));
        let cond = workflow.add_condition_node("gate", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "promote".to_string(),
                    predicate: ConditionPredicate::StringEquals("PROMOTE".to_string()),
                },
                ConditionBranch {
                    label: "hold".to_string(),
                    predicate: ConditionPredicate::StringEquals("HOLD".to_string()),
                },
            ],
        });
        let branch_a = workflow.add_shell_node("branch_a", "cat > /dev/null; printf OK");
        if fail_branch_a {
            workflow.set_node_config(branch_a, NodeConfig::Shell {
                command: "printf OK".to_string(),
                cwd: Some("/nonexistent/lattice-merge-failure-test-path".to_string()),
                env: HashMap::new(),
                timeout_secs: 60,
                pipe_stdin: true,
            });
        }
        let branch_b = workflow.add_shell_node("branch_b", "cat > /dev/null; printf B");
        let merge = workflow.add_merge_node("join", MergeNodeConfig {
            policy: MergePolicy::First,
            required_inputs: vec!["left".to_string(), "right".to_string()],
        });
        let after = workflow.add_shell_node("after", "cat");

        let src_out = workflow.graph.node(src).expect("src").output_ports[0].id;
        let cond_in = workflow.graph.node(cond).expect("cond").input_ports[0].id;
        let cond_promote = workflow.graph.node(cond).expect("cond").output_ports[0].id;
        let cond_hold = workflow.graph.node(cond).expect("cond").output_ports[1].id;
        let a_in = workflow.graph.node(branch_a).expect("a").input_ports[0].id;
        let a_out = workflow.graph.node(branch_a).expect("a").output_ports[0].id;
        let b_in = workflow.graph.node(branch_b).expect("b").input_ports[0].id;
        let b_out = workflow.graph.node(branch_b).expect("b").output_ports[0].id;
        let merge_left = workflow.graph.node(merge).expect("merge").input_ports[0].id;
        let merge_right = workflow.graph.node(merge).expect("merge").input_ports[1].id;
        let merge_out = workflow.graph.node(merge).expect("merge").output_ports[0].id;
        let after_in = workflow.graph.node(after).expect("after").input_ports[0].id;

        workflow.graph.add_edge(src_out, cond_in).expect("src -> cond");
        workflow.graph.add_edge(cond_promote, a_in).expect("promote -> a");
        workflow.graph.add_edge(cond_hold, b_in).expect("hold -> b");
        workflow.graph.add_edge(a_out, merge_left).expect("a -> merge.left");
        workflow.graph.add_edge(b_out, merge_right).expect("b -> merge.right");
        workflow.graph.add_edge(merge_out, after_in).expect("merge -> after");

        let store_dir = tempfile::tempdir().expect("store tempdir");
        let context = authorized_context(&workflow, lattice::engine::executor::RunId(1), store_dir.path());
        let mut executor = Executor::new();
        let (_run_id, results) = executor.run_authorized(&workflow, &HashMap::new(), &context).await;

        if fail_branch_a {
            assert!(matches!(step_status(&results, branch_a), NodeStatus::Failed { .. }));
        } else {
            assert!(matches!(step_status(&results, branch_a), NodeStatus::Skipped));
        }
        assert!(matches!(step_status(&results, branch_b), NodeStatus::Skipped));
        assert!(matches!(step_status(&results, merge), NodeStatus::Skipped));
        assert!(matches!(step_status(&results, after), NodeStatus::Skipped));
    }
}

#[tokio::test]
async fn authorized_checkpoint_resume_downstream_of_conditional_merge_first() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workflow = build_chained_conditional_merge_workflow(temp.path(), "PROMOTE", "HOLD");
    let run1_ctx = authorized_context(&workflow, lattice::engine::executor::RunId(1), temp.path());
    let mut executor1 = Executor::new();
    let (_id, full_results) = executor1.run_authorized(&workflow, &HashMap::new(), &run1_ctx).await;

    // Take checkpoint through join-g2 (nodes 0..=5), then resume to execute controls..=summary.
    let join_g2_id = workflow.graph.nodes().find(|n| n.label == "join-g2").expect("join-g2").id;
    let join_pos = full_results.iter().position(|step| step.node_id == join_g2_id).expect("join-g2 step");
    let checkpoint = full_results[..=join_pos].to_vec();

    // Remove downstream artifacts to prove resumed execution actually runs them.
    let _ = std::fs::remove_file(temp.path().join("controls_in.txt"));
    let _ = std::fs::remove_file(temp.path().join("hold2.marker"));
    let _ = std::fs::remove_file(temp.path().join("summary.txt"));

    let run2_ctx = authorized_context(&workflow, lattice::engine::executor::RunId(2), temp.path());
    let mut executor2 = Executor::new();
    let resumed = executor2.run_authorized_from_checkpoint(&workflow, &HashMap::new(), &run2_ctx, &checkpoint).await;

    let summary_id = workflow.graph.nodes().find(|n| n.label == "summary").expect("summary").id;
    assert!(matches!(step_status(&resumed.results, summary_id), NodeStatus::Completed { .. }));
    assert!(temp.path().join("hold2.marker").exists());
    assert_eq!(std::fs::read_to_string(temp.path().join("controls_in.txt")).expect("controls_in"), "G2_PROMOTED");
    assert_eq!(std::fs::read_to_string(temp.path().join("summary.txt")).expect("summary"), "LOCKBOX_HELD");
}

#[tokio::test]
async fn merge_settled_parses_from_nickel_and_json_runs_cleanup_on_failure_and_preserves_run_status() {
    let temp = tempfile::tempdir().expect("tempdir");
    let marker_fail = temp.path().join("restore_on_fail.marker");
    let stdin_fail = temp.path().join("restore_on_fail_stdin.txt");

    // 1. Parse MergePolicy::Settled from JSON -> export to Nickel -> re-import from Nickel. Linear
    //    pipeline without Condition: experiment (exit 1) -> join (settled) -> restore_fleet.
    let portable_json = serde_json::json!({
        "meta": {
            "name": "settled-cleanup-pipeline",
            "description": "Cleanup node always runs after Merge(Settled) even on upstream exit_nonzero",
            "created": "2026-12-27T00:00:00Z",
            "modified": "2026-12-27T00:00:00Z"
        },
        "nodes": [
            {
                "id": 1,
                "label": "experiment",
                "x": 0,
                "y": 0,
                "input_ports": [{ "id": 10, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 11, "label": "stdout", "type_tag": "string" },
                    { "id": 12, "label": "stderr", "type_tag": "string" },
                    { "id": 13, "label": "exit", "type_tag": "exitcode" }
                ]
            },
            {
                "id": 2,
                "label": "join-settled",
                "x": 100,
                "y": 0,
                "input_ports": [{ "id": 20, "label": "exp", "type_tag": "any" }],
                "output_ports": [{ "id": 21, "label": "merged", "type_tag": "any" }]
            },
            {
                "id": 3,
                "label": "restore-fleet",
                "x": 200,
                "y": 0,
                "input_ports": [{ "id": 30, "label": "stdin", "type_tag": "string" }],
                "output_ports": [
                    { "id": 31, "label": "stdout", "type_tag": "string" },
                    { "id": 32, "label": "stderr", "type_tag": "string" },
                    { "id": 33, "label": "exit", "type_tag": "exitcode" }
                ]
            }
        ],
        "edges": [
            { "source": 11, "target": 20 },
            { "source": 21, "target": 30 }
        ],
        "configs": [
            {
                "node_id": 1,
                "kind": "shell",
                "command": "echo failing >&2; exit 1"
            },
            {
                "node_id": 2,
                "kind": "merge",
                "merge_policy": "settled",
                "merge_required_inputs": ["exp"]
            },
            {
                "node_id": 3,
                "kind": "shell",
                "command": format!(
                    "cat > '{}' && printf RESTORED > '{}' && printf RESTORED",
                    stdin_fail.display(),
                    marker_fail.display()
                ),
                "pipe_stdin": true
            }
        ]
    });

    let portable: PortableWorkflow = serde_json::from_value(portable_json).expect("parse settled JSON");
    let from_json = portable_to_workflow(portable).expect("portable_to_workflow settled");
    let nickel_source = lattice::workflow_format::workflow_to_nickel(&from_json);
    assert!(
        nickel_source.contains("merge_policy = \"settled\""),
        "exported Nickel must serialize MergePolicy::Settled as \"settled\": {nickel_source}"
    );
    let ncl_path = temp.path().join("settled-cleanup.ncl");
    std::fs::write(&ncl_path, &nickel_source).expect("write settled Nickel");
    let workflow = lattice::workflow_format::load_workflow_nickel_file(&ncl_path).expect("parse settled Nickel");

    let exp_id = workflow.graph.nodes().find(|n| n.label == "experiment").expect("experiment").id;
    let join_id = workflow.graph.nodes().find(|n| n.label == "join-settled").expect("join-settled").id;
    let restore_id = workflow.graph.nodes().find(|n| n.label == "restore-fleet").expect("restore-fleet").id;
    assert!(matches!(
        workflow.node_config(join_id),
        Some(NodeConfig::Merge(cfg)) if cfg.policy == MergePolicy::Settled
    ));

    let ctx = authorized_context(&workflow, lattice::engine::executor::RunId(1), temp.path());
    let mut executor = Executor::new().with_required_shell_success();
    let (run_id, results) = executor.run_authorized(&workflow, &HashMap::new(), &ctx).await;

    assert!(
        matches!(step_status(&results, exp_id), NodeStatus::Failed { .. }),
        "experiment should fail on exit 1, got {:?}",
        step_status(&results, exp_id)
    );
    assert!(
        matches!(step_status(&results, join_id), NodeStatus::Completed { .. }),
        "Merge(Settled) must complete after upstream failure, got {:?}",
        step_status(&results, join_id)
    );
    assert!(
        matches!(step_status(&results, restore_id), NodeStatus::Completed { .. }),
        "restore-fleet must execute after Merge(Settled), got {:?}",
        step_status(&results, restore_id)
    );
    assert_eq!(std::fs::read_to_string(&marker_fail).expect("marker"), "RESTORED");
    assert_eq!(
        std::fs::read_to_string(&stdin_fail).expect("stdin"),
        "",
        "Merge(Settled) with all failed inputs must emit empty string"
    );

    let summary = lattice::headless::summarize_run(run_id, &workflow, &results);
    assert_eq!(
        summary.status,
        lattice::headless::HeadlessRunStatus::Failed,
        "overall run MUST remain Failed when upstream node failed"
    );
    assert_eq!(summary.failures, 1);
    assert_eq!(
        lattice::headless::process_result_for_summary(&summary),
        lattice::headless::HeadlessProcessResult::Failure
    );

    // 2. Checkpoint resume downstream of Merge(Settled) after upstream failure still executes
    //    restore-fleet and preserves overall Failed status.
    let join_pos = results.iter().position(|step| step.node_id == join_id).expect("join step");
    let checkpoint = results[..=join_pos].to_vec();
    let _ = std::fs::remove_file(&marker_fail);
    let resume_ctx = authorized_context(&workflow, lattice::engine::executor::RunId(2), temp.path());
    let mut resume_executor = Executor::new().with_required_shell_success();
    let resumed = resume_executor
        .run_authorized_from_checkpoint(&workflow, &HashMap::new(), &resume_ctx, &checkpoint)
        .await;
    assert!(matches!(step_status(&resumed.results, restore_id), NodeStatus::Completed { .. }));
    assert_eq!(std::fs::read_to_string(&marker_fail).expect("resumed marker"), "RESTORED");
    let resumed_summary = lattice::headless::summarize_run(resumed.run_id, &workflow, &resumed.results);
    assert_eq!(resumed_summary.status, lattice::headless::HeadlessRunStatus::Failed);
    assert_eq!(resumed_summary.failures, 1);

    // 3. Multi-hop failure + parallel active branch: active payload flows through Merge(Settled),
    //    blocked node stays skipped, cleanup runs, and overall run still reports Failed.
    let mut parallel_wf = Workflow::new("settled-mixed-branches", WorkflowTimestamp::epoch());
    let fail_node = parallel_wf.add_shell_node("fail_arm", "exit 1");
    let blocked_node = parallel_wf.add_shell_node("blocked_after_fail", "printf NEVER");
    let ok_node = parallel_wf.add_shell_node("ok_arm", "printf ACTIVE_PAYLOAD");
    let settled_join = parallel_wf.add_merge_node("join", MergeNodeConfig {
        policy: MergePolicy::Settled,
        required_inputs: vec!["left".to_string(), "right".to_string()],
    });
    let cleanup_node = parallel_wf.add_shell_node("cleanup", "cat");

    let fail_out = parallel_wf.graph.node(fail_node).expect("fail").output_ports[0].id;
    let blocked_in = parallel_wf.graph.node(blocked_node).expect("blocked").input_ports[0].id;
    let blocked_out = parallel_wf.graph.node(blocked_node).expect("blocked").output_ports[0].id;
    let ok_out = parallel_wf.graph.node(ok_node).expect("ok").output_ports[0].id;
    let join_left = parallel_wf.graph.node(settled_join).expect("join").input_ports[0].id;
    let join_right = parallel_wf.graph.node(settled_join).expect("join").input_ports[1].id;
    let join_out = parallel_wf.graph.node(settled_join).expect("join").output_ports[0].id;
    let cleanup_in = parallel_wf.graph.node(cleanup_node).expect("cleanup").input_ports[0].id;
    let cleanup_out = parallel_wf.graph.node(cleanup_node).expect("cleanup").output_ports[0].id;

    parallel_wf.graph.add_edge(fail_out, blocked_in).expect("fail->blocked");
    parallel_wf.graph.add_edge(blocked_out, join_left).expect("blocked->join.left");
    parallel_wf.graph.add_edge(ok_out, join_right).expect("ok->join.right");
    parallel_wf.graph.add_edge(join_out, cleanup_in).expect("join->cleanup");

    let parallel_ctx = authorized_context(&parallel_wf, lattice::engine::executor::RunId(3), temp.path());
    let mut parallel_exec = Executor::new().with_required_shell_success();
    let (parallel_run_id, parallel_results) =
        parallel_exec.run_authorized(&parallel_wf, &HashMap::new(), &parallel_ctx).await;

    assert!(matches!(step_status(&parallel_results, fail_node), NodeStatus::Failed { .. }));
    assert!(matches!(step_status(&parallel_results, blocked_node), NodeStatus::Skipped));
    assert!(matches!(step_status(&parallel_results, ok_node), NodeStatus::Completed { .. }));
    assert!(matches!(step_status(&parallel_results, settled_join), NodeStatus::Completed { .. }));
    let NodeStatus::Completed { outputs, .. } = step_status(&parallel_results, cleanup_node) else {
        panic!("cleanup should complete, got {:?}", step_status(&parallel_results, cleanup_node));
    };
    assert_eq!(outputs.get(&cleanup_out).expect("cleanup stdout").as_display_string(), "ACTIVE_PAYLOAD");
    let parallel_summary = lattice::headless::summarize_run(parallel_run_id, &parallel_wf, &parallel_results);
    assert_eq!(parallel_summary.status, lattice::headless::HeadlessRunStatus::Failed);
    assert_eq!(parallel_summary.failures, 1);

    // 4. Conditional branches with Merge(Settled): (a) one active + one skipped -> cleanup runs with
    //    active payload, run SUCCEEDS (b) all skipped (no condition match) -> cleanup runs with empty
    //    string, run SUCCEEDS (c) active branch fails + other skipped -> cleanup runs with empty
    //    string, run FAILS
    for (src_val, fail_branch_a, expected_payload, expected_status) in [
        ("PROMOTE", false, "FROM_A", lattice::headless::HeadlessRunStatus::Succeeded),
        ("NEITHER", false, "", lattice::headless::HeadlessRunStatus::Succeeded),
        ("PROMOTE", true, "", lattice::headless::HeadlessRunStatus::Failed),
    ] {
        let mut cond_wf = Workflow::new("settled-condition", WorkflowTimestamp::epoch());
        let src = cond_wf.add_shell_node("src", format!("printf {src_val}"));
        let cond = cond_wf.add_condition_node("gate", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "promote".to_string(),
                    predicate: ConditionPredicate::StringEquals("PROMOTE".to_string()),
                },
                ConditionBranch {
                    label: "hold".to_string(),
                    predicate: ConditionPredicate::StringEquals("HOLD".to_string()),
                },
            ],
        });
        let branch_a = cond_wf.add_shell_node(
            "branch_a",
            if fail_branch_a {
                "exit 1"
            } else {
                "cat > /dev/null; printf FROM_A"
            },
        );
        let branch_b = cond_wf.add_shell_node("branch_b", "cat > /dev/null; printf FROM_B");
        let merge = cond_wf.add_merge_node("join", MergeNodeConfig {
            policy: MergePolicy::Settled,
            required_inputs: vec!["left".to_string(), "right".to_string()],
        });
        let after = cond_wf.add_shell_node("after", "cat");

        let src_out = cond_wf.graph.node(src).expect("src").output_ports[0].id;
        let cond_in = cond_wf.graph.node(cond).expect("cond").input_ports[0].id;
        let cond_promote = cond_wf.graph.node(cond).expect("cond").output_ports[0].id;
        let cond_hold = cond_wf.graph.node(cond).expect("cond").output_ports[1].id;
        let a_in = cond_wf.graph.node(branch_a).expect("a").input_ports[0].id;
        let a_out = cond_wf.graph.node(branch_a).expect("a").output_ports[0].id;
        let b_in = cond_wf.graph.node(branch_b).expect("b").input_ports[0].id;
        let b_out = cond_wf.graph.node(branch_b).expect("b").output_ports[0].id;
        let merge_left = cond_wf.graph.node(merge).expect("merge").input_ports[0].id;
        let merge_right = cond_wf.graph.node(merge).expect("merge").input_ports[1].id;
        let merge_out = cond_wf.graph.node(merge).expect("merge").output_ports[0].id;
        let after_in = cond_wf.graph.node(after).expect("after").input_ports[0].id;
        let after_out = cond_wf.graph.node(after).expect("after").output_ports[0].id;

        cond_wf.graph.add_edge(src_out, cond_in).expect("src->cond");
        cond_wf.graph.add_edge(cond_promote, a_in).expect("promote->a");
        cond_wf.graph.add_edge(cond_hold, b_in).expect("hold->b");
        cond_wf.graph.add_edge(a_out, merge_left).expect("a->merge.left");
        cond_wf.graph.add_edge(b_out, merge_right).expect("b->merge.right");
        cond_wf.graph.add_edge(merge_out, after_in).expect("merge->after");

        let store_dir = tempfile::tempdir().expect("store tempdir");
        let cond_ctx = authorized_context(&cond_wf, lattice::engine::executor::RunId(1), store_dir.path());
        let mut cond_exec = Executor::new().with_required_shell_success();
        let (cond_run_id, cond_results) = cond_exec.run_authorized(&cond_wf, &HashMap::new(), &cond_ctx).await;

        assert!(matches!(step_status(&cond_results, merge), NodeStatus::Completed { .. }));
        let NodeStatus::Completed { outputs, .. } = step_status(&cond_results, after) else {
            panic!(
                "after should complete for ({src_val}, {fail_branch_a}), got {:?}",
                step_status(&cond_results, after)
            );
        };
        assert_eq!(outputs.get(&after_out).expect("after stdout").as_display_string(), expected_payload);
        let cond_summary = lattice::headless::summarize_run(cond_run_id, &cond_wf, &cond_results);
        assert_eq!(cond_summary.status, expected_status, "unexpected status for ({src_val}, {fail_branch_a})");
    }
}

#[tokio::test]
async fn branch_aware_settled_workflow_executes_sibling_shells_concurrently() {
    use std::time::Duration;
    use std::time::Instant;

    fn build_branch_settled_fanout(
        delay_a: &str,
        delay_b: &str,
    ) -> (
        Workflow,
        lattice::engine::workflow::NodeId,
        lattice::engine::workflow::NodeId,
        lattice::engine::workflow::NodeId,
        lattice::engine::workflow::PortId,
    ) {
        let mut wf = Workflow::new("branch-settled-parallel-fanout", WorkflowTimestamp::epoch());
        let start = wf.add_shell_node("start", "printf PASS");
        let gate = wf.add_condition_node("gate", ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "pass".to_string(),
                    predicate: ConditionPredicate::StringEquals("PASS".to_string()),
                },
                ConditionBranch {
                    label: "stop".to_string(),
                    predicate: ConditionPredicate::StringNotEquals("PASS".to_string()),
                },
            ],
        });
        let arm_a = wf.add_shell_node("arm_a", format!("sleep {delay_a}; printf ARM_A"));
        let arm_b = wf.add_shell_node("arm_b", format!("sleep {delay_b}; printf ARM_B"));
        let join_all = wf.add_merge_node("join_all", MergeNodeConfig {
            policy: MergePolicy::All,
            required_inputs: vec!["a".to_string(), "b".to_string()],
        });
        let join_settled = wf.add_merge_node("join_settled", MergeNodeConfig {
            policy: MergePolicy::Settled,
            required_inputs: vec!["done".to_string(), "stopped".to_string()],
        });
        let cleanup = wf.add_shell_node("cleanup", "cat");

        let start_out = wf.graph.node(start).expect("start").output_ports[0].id;
        let gate_in = wf.graph.node(gate).expect("gate").input_ports[0].id;
        let gate_pass = wf.graph.node(gate).expect("gate").output_ports[0].id;
        let gate_stop = wf.graph.node(gate).expect("gate").output_ports[1].id;
        let a_in = wf.graph.node(arm_a).expect("arm_a").input_ports[0].id;
        let a_out = wf.graph.node(arm_a).expect("arm_a").output_ports[0].id;
        let b_in = wf.graph.node(arm_b).expect("arm_b").input_ports[0].id;
        let b_out = wf.graph.node(arm_b).expect("arm_b").output_ports[0].id;
        let join_all_a = wf.graph.node(join_all).expect("join_all").input_ports[0].id;
        let join_all_b = wf.graph.node(join_all).expect("join_all").input_ports[1].id;
        let join_all_out = wf.graph.node(join_all).expect("join_all").output_ports[0].id;
        let join_settled_done = wf.graph.node(join_settled).expect("join_settled").input_ports[0].id;
        let join_settled_stopped = wf.graph.node(join_settled).expect("join_settled").input_ports[1].id;
        let join_settled_out = wf.graph.node(join_settled).expect("join_settled").output_ports[0].id;
        let cleanup_in = wf.graph.node(cleanup).expect("cleanup").input_ports[0].id;
        let cleanup_out = wf.graph.node(cleanup).expect("cleanup").output_ports[0].id;

        wf.graph.add_edge(start_out, gate_in).expect("start->gate");
        wf.graph.add_edge(gate_pass, a_in).expect("gate.pass->arm_a");
        wf.graph.add_edge(gate_pass, b_in).expect("gate.pass->arm_b");
        wf.graph.add_edge(a_out, join_all_a).expect("arm_a->join_all.a");
        wf.graph.add_edge(b_out, join_all_b).expect("arm_b->join_all.b");
        wf.graph.add_edge(join_all_out, join_settled_done).expect("join_all->join_settled.done");
        wf.graph.add_edge(gate_stop, join_settled_stopped).expect("gate.stop->join_settled.stopped");
        wf.graph.add_edge(join_settled_out, cleanup_in).expect("join_settled->cleanup");

        (wf, arm_a, arm_b, cleanup, cleanup_out)
    }

    // 1. Two 1.0s sibling shells behind Condition + Merge("all") + Merge("settled") run concurrently (<
    //    1.75s vs >= 2.0s serial).
    let temp = tempfile::tempdir().expect("tempdir");
    let (wf, arm_a, arm_b, cleanup, cleanup_out) = build_branch_settled_fanout("1.0", "1.0");
    let policy = lattice::engine::frontier::capacity_policy(4, &lattice::engine::frontier::uniform_lane_limits(4))
        .expect("4-slot frontier policy");
    let ctx = authorized_context(&wf, lattice::engine::executor::RunId(1), temp.path());
    let mut parallel_exec = Executor::new()
        .with_frontier_policy(policy.clone())
        .expect("parallel frontier policy")
        .with_required_shell_success();
    let started = Instant::now();
    let (_run_id, results) = parallel_exec.run_authorized(&wf, &HashMap::new(), &ctx).await;
    let parallel_elapsed = started.elapsed();

    assert!(
        parallel_elapsed < Duration::from_millis(1750),
        "sibling 1.0s shells must run concurrently in < 1750ms, took {parallel_elapsed:?}"
    );
    assert!(matches!(step_status(&results, arm_a), NodeStatus::Completed { .. }));
    assert!(matches!(step_status(&results, arm_b), NodeStatus::Completed { .. }));
    let NodeStatus::Completed { outputs, .. } = step_status(&results, cleanup) else {
        panic!("cleanup must complete, got {:?}", step_status(&results, cleanup));
    };
    let cleanup_stdout = outputs.get(&cleanup_out).expect("cleanup stdout").as_display_string();
    assert!(
        cleanup_stdout.contains("ARM_A") && cleanup_stdout.contains("ARM_B"),
        "cleanup output must contain both merged branch payloads: {cleanup_stdout}"
    );

    // 2. Asymmetric delays verify reverse completion order is observed while canonical result order
    //    stays stable.
    let (asym_wf, slow_a, fast_b, asym_cleanup, asym_cleanup_out) = build_branch_settled_fanout("0.6", "0.1");
    let asym_ctx = authorized_context(&asym_wf, lattice::engine::executor::RunId(2), temp.path());
    let mut asym_exec = Executor::new()
        .with_frontier_policy(policy)
        .expect("parallel frontier policy")
        .with_required_shell_success();
    let (_asym_run_id, asym_results) = asym_exec.run_authorized(&asym_wf, &HashMap::new(), &asym_ctx).await;

    let observed = asym_exec.observed_completion_order();
    let observed_slow = observed.iter().position(|id| *id == slow_a).expect("slow_a observed");
    let observed_fast = observed.iter().position(|id| *id == fast_b).expect("fast_b observed");
    assert!(
        observed_fast < observed_slow,
        "faster sibling must finish before slower sibling: observed={observed:?}"
    );
    let canonical_slow = asym_results.iter().position(|step| step.node_id == slow_a).expect("slow_a result");
    let canonical_fast = asym_results.iter().position(|step| step.node_id == fast_b).expect("fast_b result");
    assert!(
        canonical_slow < canonical_fast,
        "canonical result order must remain deterministic regardless of completion order"
    );
    let NodeStatus::Completed { outputs, .. } = step_status(&asym_results, asym_cleanup) else {
        panic!("asym cleanup must complete");
    };
    let asym_stdout = outputs.get(&asym_cleanup_out).expect("asym stdout").as_display_string();
    let pos_a = asym_stdout.find("ARM_A").expect("ARM_A in merged payload");
    let pos_b = asym_stdout.find("ARM_B").expect("ARM_B in merged payload");
    assert!(pos_a < pos_b, "Merge(All) output order must follow port order, not completion order: {asym_stdout}");

    // 3. Capacity-1 serial policy still enforces strict serial execution (>= 1.8s for two 1.0s shells).
    let serial_ctx = authorized_context(&wf, lattice::engine::executor::RunId(3), temp.path());
    let mut serial_exec = Executor::new().with_required_shell_success();
    let serial_started = Instant::now();
    let (_serial_run_id, serial_results) = serial_exec.run_authorized(&wf, &HashMap::new(), &serial_ctx).await;
    let serial_elapsed = serial_started.elapsed();
    assert!(matches!(step_status(&serial_results, cleanup), NodeStatus::Completed { .. }));
    assert!(
        serial_elapsed >= Duration::from_millis(1800),
        "capacity-1 serial policy must execute sequentially (>= 1800ms), took {serial_elapsed:?}"
    );
}

#[test]
fn headless_cli_allow_local_effects_executes_branch_settled_siblings_concurrently() {
    use std::process::Command;
    use std::time::Duration;
    use std::time::Instant;

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    let config_path = temp.path().join("config.ncl");
    std::fs::write(&config_path, lattice::config::render_default_ncl(Some(&data_dir))).expect("write default config");
    let cassette_dir = temp.path().join("cassette");

    let mut wf = Workflow::new("cli-parallel-branch-settled", WorkflowTimestamp::epoch());
    let start = wf.add_shell_node("start", "printf GO");
    let gate = wf.add_condition_node("gate", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "go".to_string(),
                predicate: ConditionPredicate::StringEquals("GO".to_string()),
            },
            ConditionBranch {
                label: "halt".to_string(),
                predicate: ConditionPredicate::StringNotEquals("GO".to_string()),
            },
        ],
    });
    let s1 = wf.add_shell_node("spark1", "sleep 1.5; printf S1");
    let s2 = wf.add_shell_node("spark2", "sleep 1.5; printf S2");
    let join_all = wf.add_merge_node("join_all", MergeNodeConfig {
        policy: MergePolicy::All,
        required_inputs: vec!["s1".to_string(), "s2".to_string()],
    });
    let join_settled = wf.add_merge_node("join_settled", MergeNodeConfig {
        policy: MergePolicy::Settled,
        required_inputs: vec!["done".to_string(), "halted".to_string()],
    });
    let restore = wf.add_shell_node("restore", "cat");

    let start_out = wf.graph.node(start).expect("start").output_ports[0].id;
    let gate_in = wf.graph.node(gate).expect("gate").input_ports[0].id;
    let gate_go = wf.graph.node(gate).expect("gate").output_ports[0].id;
    let gate_halt = wf.graph.node(gate).expect("gate").output_ports[1].id;
    let s1_in = wf.graph.node(s1).expect("s1").input_ports[0].id;
    let s1_out = wf.graph.node(s1).expect("s1").output_ports[0].id;
    let s2_in = wf.graph.node(s2).expect("s2").input_ports[0].id;
    let s2_out = wf.graph.node(s2).expect("s2").output_ports[0].id;
    let join_all_s1 = wf.graph.node(join_all).expect("join_all").input_ports[0].id;
    let join_all_s2 = wf.graph.node(join_all).expect("join_all").input_ports[1].id;
    let join_all_out = wf.graph.node(join_all).expect("join_all").output_ports[0].id;
    let join_settled_done = wf.graph.node(join_settled).expect("join_settled").input_ports[0].id;
    let join_settled_halted = wf.graph.node(join_settled).expect("join_settled").input_ports[1].id;
    let join_settled_out = wf.graph.node(join_settled).expect("join_settled").output_ports[0].id;
    let restore_in = wf.graph.node(restore).expect("restore").input_ports[0].id;

    wf.graph.add_edge(start_out, gate_in).expect("start->gate");
    wf.graph.add_edge(gate_go, s1_in).expect("gate.go->s1");
    wf.graph.add_edge(gate_go, s2_in).expect("gate.go->s2");
    wf.graph.add_edge(s1_out, join_all_s1).expect("s1->join_all.s1");
    wf.graph.add_edge(s2_out, join_all_s2).expect("s2->join_all.s2");
    wf.graph.add_edge(join_all_out, join_settled_done).expect("join_all->join_settled.done");
    wf.graph.add_edge(gate_halt, join_settled_halted).expect("gate.halt->join_settled.halted");
    wf.graph.add_edge(join_settled_out, restore_in).expect("join_settled->restore");

    let store = lattice::store::Store::new(data_dir.join("lattice.redb")).expect("open store");
    store.save_workflow(&wf).expect("save workflow");
    drop(store);

    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_lattice"))
        .arg("--config")
        .arg(&config_path)
        .arg("run")
        .arg("cli-parallel-branch-settled")
        .arg("--allow-local-effects")
        .arg("--record-cassette")
        .arg(&cassette_dir)
        .arg("--output")
        .arg("json")
        .output()
        .expect("run lattice CLI");
    let elapsed = started.elapsed();

    assert!(
        output.status.success(),
        "lattice run --allow-local-effects failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let summary: lattice::headless::HeadlessRunSummary =
        serde_json::from_slice(&output.stdout).expect("parse headless summary");
    assert_eq!(summary.status, lattice::headless::HeadlessRunStatus::Succeeded);
    assert_eq!(summary.failures, 0);
    assert!(
        elapsed < Duration::from_millis(2800),
        "CLI run of two 1.5s parallel sibling shells must finish well under 3.0s serial sum, took {elapsed:?}"
    );
    assert!(cassette_dir.join("cassette.json").exists(), "cassette recording must still succeed");
}
