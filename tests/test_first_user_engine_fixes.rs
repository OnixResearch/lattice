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
    &results
        .iter()
        .find(|step| step.node_id == node_id)
        .expect("step result for node")
        .status
}

#[tokio::test]
async fn condition_non_matching_branch_skips_downstream_effectful_nodes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let a_file = temp.path().join("a.txt");
    let b_file = temp.path().join("b.txt");
    let b2_file = temp.path().join("b2.txt");

    let mut workflow = Workflow::new("condition-skip-test", WorkflowTimestamp::epoch());
    let src = workflow.add_shell_node("src", "printf PROMOTE");
    let cond = workflow.add_condition_node(
        "gate",
        ConditionNodeConfig {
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
        },
    );
    let branch_a = workflow.add_shell_node("branch_a", format!("touch '{}' && printf A", a_file.display()));
    let branch_b = workflow.add_shell_node("branch_b", format!("touch '{}' && printf B", b_file.display()));
    let branch_b2 = workflow.add_shell_node("branch_b2", format!("touch '{}' && printf B2", b2_file.display()));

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
    let cond = workflow.add_condition_node(
        "gate",
        ConditionNodeConfig {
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
        },
    );
    let branch_a = workflow.add_shell_node("branch_a", format!("touch '{}'", a_file.display()));
    let branch_b = workflow.add_shell_node("branch_b", format!("touch '{}'", b_file.display()));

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
    let cond = workflow.add_condition_node(
        "gate",
        ConditionNodeConfig {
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
        },
    );
    let branch_a = workflow.add_shell_node("branch_a", "printf ACTIVE_A");
    let branch_b = workflow.add_shell_node("branch_b", format!("touch '{}' && printf ACTIVE_B", b_file.display()));
    let merge = workflow.add_merge_node(
        "join",
        MergeNodeConfig {
            policy: MergePolicy::First,
            required_inputs: vec!["left".to_string(), "right".to_string()],
        },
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
                "command": "printf '\\{{.Fmt\\}}:%s:%s' '{{ node:5:port:51 | trim }}' \"$VAL\"",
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

    let portable: PortableWorkflow = serde_json::from_value(portable_json).expect("control-flow nodes omit shell fields");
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
