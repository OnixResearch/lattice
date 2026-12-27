//! Wave 48 Pillar #3 integration tests for the read-only JSON-RPC 2.0 `lattice mcp` server.

use std::io::BufReader;
use std::path::Path;

use lattice::control_flow::ConditionBranch;
use lattice::control_flow::ConditionNodeConfig;
use lattice::control_flow::ConditionPredicate;
use lattice::control_flow::MergeNodeConfig;
use lattice::control_flow::MergePolicy;
use lattice::credentials::NodeCredentialRefs;
use lattice::credentials::SecretRef;
use lattice::engine::workflow::NodeConfig;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::file_node::FileOperationKind;
use lattice::mcp_server::MAX_MCP_LINE_BYTES;
use lattice::mcp_server::McpAnalysisHooks;
use lattice::mcp_server::McpServerContext;
use lattice::mcp_server::PROTOCOL_VERSION;
use lattice::mcp_server::RPC_INVALID_REQUEST;
use lattice::mcp_server::RPC_METHOD_NOT_FOUND;
use lattice::mcp_server::RPC_PARSE_ERROR;
use lattice::mcp_server::TOOL_AUTHORITY_AUDIT;
use lattice::mcp_server::TOOL_CHECK_WORKFLOW;
use lattice::mcp_server::TOOL_EXPLAIN_PLAN;
use lattice::mcp_server::TOOL_LINT_WORKFLOW;
use lattice::mcp_server::TOOL_SIMULATE_BRANCHES;
use lattice::mcp_server::handle_json_rpc_line;
use lattice::mcp_server::run_mcp_io;
use lattice::workflow_format;
use serde_json::Value;
use serde_json::json;

const SAMPLE_INLINE_NICKEL: &str = r#"
{
  meta = {
    name = "inline-t0-pipeline",
    description = "Two-stage shell pipeline evaluated purely in memory",
    created = "2026-12-21T00:00:00Z",
    modified = "2026-12-21T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "produce",
      x = 0,
      y = 0,
      input_ports = [{ id = 10, label = "stdin", type_tag = "string" }],
      output_ports = [
        { id = 11, label = "stdout", type_tag = "string" },
        { id = 12, label = "stderr", type_tag = "string" },
        { id = 13, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 2,
      label = "consume",
      x = 240,
      y = 0,
      input_ports = [{ id = 20, label = "stdin", type_tag = "string" }],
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
      command = "printf 'ok\n'",
      timeout_secs = 30,
      pipe_stdin = true,
    },
    {
      node_id = 2,
      kind = "shell",
      command = "wc -l",
      timeout_secs = 45,
      pipe_stdin = true,
    },
  ],
}
"#;

fn call_tool(ctx: &McpServerContext, id: i64, name: &str, arguments: Value) -> (Value, Value, bool) {
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
        },
    });
    let envelope = handle_json_rpc_line(&req.to_string(), ctx).expect("tools/call must return response");
    assert!(envelope.get("error").is_none(), "unexpected rpc error: {envelope}");
    let result = envelope["result"].clone();
    let is_error = result["isError"].as_bool().expect("isError boolean");
    let text = result["content"][0]["text"].as_str().expect("text content");
    let payload: Value = serde_json::from_str(text).expect("tool output must be structured JSON");
    (envelope, payload, is_error)
}

fn build_branching_diamond_nickel(merge_policy: MergePolicy) -> String {
    let mut workflow = Workflow::new("diamond-test", WorkflowTimestamp::epoch());
    let src_id = workflow.add_shell_node("source", "printf 'PASS'");
    let cond_id = workflow.add_condition_node(
        "gate",
        ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "pass".to_owned(),
                    predicate: ConditionPredicate::StringEquals("PASS".to_owned()),
                },
                ConditionBranch {
                    label: "fail".to_owned(),
                    predicate: ConditionPredicate::Always,
                },
            ],
        },
    );
    let left_id = workflow.add_shell_node("on-pass", "printf 'good'");
    let right_id = workflow.add_shell_node("on-fail", "printf 'bad'");
    let merge_id = workflow.add_merge_node(
        "join",
        MergeNodeConfig {
            policy: merge_policy,
            required_inputs: vec!["in_a".to_owned(), "in_b".to_owned()],
        },
    );

    let src_out = workflow.graph.node(src_id).expect("src").output_ports[0].id;
    let cond_in = workflow.graph.node(cond_id).expect("cond").input_ports[0].id;
    let cond_pass = workflow.graph.node(cond_id).expect("cond").output_ports[0].id;
    let cond_fail = workflow.graph.node(cond_id).expect("cond").output_ports[1].id;
    let left_in = workflow.graph.node(left_id).expect("left").input_ports[0].id;
    let left_out = workflow.graph.node(left_id).expect("left").output_ports[0].id;
    let right_in = workflow.graph.node(right_id).expect("right").input_ports[0].id;
    let right_out = workflow.graph.node(right_id).expect("right").output_ports[0].id;
    let merge_in_a = workflow.graph.node(merge_id).expect("merge").input_ports[0].id;
    let merge_in_b = workflow.graph.node(merge_id).expect("merge").input_ports[1].id;

    workflow.graph.add_edge(src_out, cond_in).expect("src->cond");
    workflow.graph.add_edge(cond_pass, left_in).expect("cond->left");
    workflow.graph.add_edge(cond_fail, right_in).expect("cond->right");
    workflow.graph.add_edge(left_out, merge_in_a).expect("left->merge");
    workflow.graph.add_edge(right_out, merge_in_b).expect("right->merge");

    workflow_format::workflow_to_nickel(&workflow)
}

fn build_multi_authority_nickel() -> String {
    let mut workflow = Workflow::new("multi-authority", WorkflowTimestamp::epoch());
    let shell_id = workflow.add_shell_node("run-script", "printf 'hello'");
    let http_id = workflow.add_http_node("fetch-api", "GET", "https://example.com/status");
    let file_id = workflow
        .try_add_configured_node(
            "read-report",
            NodeConfig::File {
                operation: FileOperationKind::Read,
                path: "/workspace/report.json".to_owned(),
                content: None,
                overwrite: false,
                allowed_roots: vec!["/workspace".to_owned()],
            },
        )
        .expect("add file");

    let mut creds = NodeCredentialRefs::default();
    creds
        .env
        .insert("API_TOKEN".to_owned(), SecretRef::new("env", "API_TOKEN", None));
    workflow.credentials.insert(shell_id.0, creds);

    let shell_out = workflow.graph.node(shell_id).expect("shell").output_ports[0].id;
    let http_in = workflow.graph.node(http_id).expect("http").input_ports[0].id;
    let http_out = workflow.graph.node(http_id).expect("http").output_ports[2].id;
    let file_in = workflow.graph.node(file_id).expect("file").input_ports[0].id;
    workflow.graph.add_edge(shell_out, http_in).expect("shell->http");
    workflow.graph.add_edge(http_out, file_in).expect("http->file");

    workflow_format::workflow_to_nickel(&workflow)
}

#[test]
fn handshake_notifications_and_tools_list_schemas() {
    let root = tempfile::tempdir().expect("temp root");
    let ctx = McpServerContext::new(root.path());

    // 1. initialize
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "0.1.0" },
        },
    });
    let init_resp = handle_json_rpc_line(&init_req.to_string(), &ctx).expect("initialize response");
    assert_eq!(init_resp["jsonrpc"], json!("2.0"));
    assert_eq!(init_resp["id"], json!(1));
    assert_eq!(init_resp["result"]["protocolVersion"], json!("2024-11-05"));
    assert_eq!(init_resp["result"]["serverInfo"]["name"], json!("lattice"));
    assert_eq!(init_resp["result"]["serverInfo"]["version"], json!(env!("CARGO_PKG_VERSION")));
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());

    // 2. notifications/initialized -> None (JSON-RPC notification)
    let notif = handle_json_rpc_line(
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        &ctx,
    );
    assert!(notif.is_none(), "notification must produce no response");

    // 3. tools/list -> all 5 tools with JSON schemas
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
    });
    let list_resp = handle_json_rpc_line(&list_req.to_string(), &ctx).expect("tools/list response");
    let tools = list_resp["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 5, "expected exactly 5 MCP tools");

    let expected_names = [
        TOOL_CHECK_WORKFLOW,
        TOOL_LINT_WORKFLOW,
        TOOL_SIMULATE_BRANCHES,
        TOOL_EXPLAIN_PLAN,
        TOOL_AUTHORITY_AUDIT,
    ];
    for expected in expected_names {
        let tool = tools
            .iter()
            .find(|entry| entry["name"].as_str() == Some(expected))
            .unwrap_or_else(|| panic!("missing tool definition for {expected}"));
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], json!("object"));
        assert!(tool["inputSchema"]["properties"]["path"].is_object());
        assert!(tool["inputSchema"]["properties"]["source"].is_object());
    }
}

#[test]
fn all_five_tools_succeed_on_inline_source_and_on_disk_fixture() {
    let root = tempfile::tempdir().expect("temp root");
    let fixture_rel = "workflows/sample.ncl";
    let fixture_abs = root.path().join(fixture_rel);
    std::fs::create_dir_all(fixture_abs.parent().expect("parent")).expect("mkdir");
    std::fs::write(&fixture_abs, SAMPLE_INLINE_NICKEL).expect("write fixture");

    let ctx = McpServerContext::new(root.path());

    for (label, arg_key, arg_val) in [
        ("inline_source", "source", SAMPLE_INLINE_NICKEL),
        ("disk_relative", "path", fixture_rel),
    ] {
        // 1. lattice_check_workflow
        let (_, check, check_err) = call_tool(&ctx, 10, TOOL_CHECK_WORKFLOW, json!({ arg_key: arg_val }));
        assert!(!check_err, "{label} check failed: {check}");
        assert_eq!(check["valid"], json!(true));
        assert_eq!(check["node_count"], json!(2));
        assert_eq!(check["edge_count"], json!(1));
        assert!(
            check["workflow_revision"]
                .as_str()
                .is_some_and(|rev| rev.starts_with("blake3:") && rev.len() == 71),
            "{label} missing blake3 workflow_revision: {check}"
        );
        assert_eq!(check["diagnostics"].as_array().expect("diagnostics").len(), 0);

        // 2. lattice_lint_workflow
        let (_, lint, lint_err) = call_tool(&ctx, 11, TOOL_LINT_WORKFLOW, json!({ arg_key: arg_val, "strict": true }));
        assert!(!lint_err, "{label} lint failed: {lint}");
        assert_eq!(lint["ok"], json!(true));
        assert_eq!(lint["strict"], json!(true));
        assert_eq!(lint["fatal_count"], json!(0));

        // 3. lattice_simulate_branches (all_branches + fail_at)
        let (_, sim_all, sim_err) = call_tool(
            &ctx,
            12,
            TOOL_SIMULATE_BRANCHES,
            json!({ arg_key: arg_val, "mode": "all_branches" }),
        );
        assert!(!sim_err, "{label} sim failed: {sim_all}");
        assert_eq!(sim_all["scenarios_run"], json!(1));
        assert_eq!(sim_all["completed_scenarios"], json!(1));
        assert_eq!(sim_all["deadlocked_scenarios"], json!(0));

        let (_, sim_fail, sim_fail_err) = call_tool(
            &ctx,
            13,
            TOOL_SIMULATE_BRANCHES,
            json!({ arg_key: arg_val, "mode": "fail_at", "fail_node_id": "produce" }),
        );
        assert!(!sim_fail_err, "{label} fail_at failed: {sim_fail}");
        assert_eq!(sim_fail["failed_scenarios"], json!(1));
        assert_eq!(sim_fail["traces"][0]["status"], json!("failed"));
        assert_eq!(sim_fail["traces"][0]["failed_nodes"].as_array().expect("failed").len(), 1);
        assert_eq!(sim_fail["traces"][0]["skipped_nodes"].as_array().expect("skipped").len(), 1);

        // 4. lattice_explain_plan
        let (_, plan, plan_err) = call_tool(&ctx, 14, TOOL_EXPLAIN_PLAN, json!({ arg_key: arg_val }));
        assert!(!plan_err, "{label} plan failed: {plan}");
        assert_eq!(plan["waves"].as_array().expect("waves").len(), 2);
        assert_eq!(plan["critical_path_nodes"].as_array().expect("critical path").len(), 2);
        assert_eq!(plan["estimated_max_timeout_ms"], json!(75_000));
        assert!(plan["required_authorities"].as_object().expect("authorities").len() == 2);

        // 5. lattice_authority_audit
        let (_, audit_ok, audit_ok_err) = call_tool(
            &ctx,
            15,
            TOOL_AUTHORITY_AUDIT,
            json!({ arg_key: arg_val, "granted_authorities": ["shell"] }),
        );
        assert!(!audit_ok_err, "{label} audit failed: {audit_ok}");
        assert_eq!(audit_ok["authorized"], json!(true));
        assert_eq!(audit_ok["missing_authorities"], json!([]));
        assert_eq!(audit_ok["excess_authorities"], json!([]));
        assert_eq!(audit_ok["required_authorities"], json!(["shell"]));
    }

    // Verify strictly read-only: only our original fixture exists in root.
    let entries: Vec<_> = std::fs::read_dir(root.path().join("workflows"))
        .expect("read_dir")
        .collect();
    assert_eq!(entries.len(), 1, "MCP server must never write files to workspace");
}

#[test]
fn branching_deadlock_vs_valid_diamond_and_strict_lint() {
    let root = tempfile::tempdir().expect("temp root");
    let ctx = McpServerContext::new(root.path());

    // Deadlocked diamond: Condition -> Merge(All)
    let deadlocked_ncl = build_branching_diamond_nickel(MergePolicy::All);
    let (_, lint_dead, lint_dead_err) =
        call_tool(&ctx, 20, TOOL_LINT_WORKFLOW, json!({ "source": deadlocked_ncl }));
    assert!(!lint_dead_err);
    assert_eq!(lint_dead["ok"], json!(false));
    let diags = lint_dead["diagnostics"].as_array().expect("diagnostics");
    assert!(
        diags.iter().any(|d| d["code"] == json!("condition_merge_all_deadlock")),
        "expected deadlock diagnostic, got: {lint_dead}"
    );

    let (_, sim_dead, sim_dead_err) = call_tool(
        &ctx,
        21,
        TOOL_SIMULATE_BRANCHES,
        json!({ "source": deadlocked_ncl, "mode": "all_branches" }),
    );
    assert!(!sim_dead_err);
    assert_eq!(sim_dead["scenarios_run"], json!(2));
    assert_eq!(sim_dead["deadlocked_scenarios"], json!(2));
    assert_eq!(sim_dead["completed_scenarios"], json!(0));

    // Valid diamond: Condition -> Merge(First)
    let valid_ncl = build_branching_diamond_nickel(MergePolicy::First);
    let (_, sim_ok, sim_ok_err) = call_tool(
        &ctx,
        22,
        TOOL_SIMULATE_BRANCHES,
        json!({ "source": valid_ncl, "mode": "all_branches" }),
    );
    assert!(!sim_ok_err);
    assert_eq!(sim_ok["scenarios_run"], json!(2));
    assert_eq!(sim_ok["completed_scenarios"], json!(2));
    assert_eq!(sim_ok["deadlocked_scenarios"], json!(0));
    assert_eq!(sim_ok["branches_covered"], json!(2));
    assert_eq!(sim_ok["total_branches"], json!(2));
    assert_eq!(sim_ok["branch_coverage_pct"], json!(100.0));

    // Settled diamond: Condition -> Merge(Settled) -> cleanup executes even on fail_at_node
    // while preserving overall failed scenario status.
    let mut settled_wf = Workflow::new("settled-diamond-test", WorkflowTimestamp::epoch());
    let src_id = settled_wf.add_shell_node("source", "printf 'PASS'");
    let cond_id = settled_wf.add_condition_node(
        "gate",
        ConditionNodeConfig {
            branches: vec![
                ConditionBranch {
                    label: "pass".to_owned(),
                    predicate: ConditionPredicate::StringEquals("PASS".to_owned()),
                },
                ConditionBranch {
                    label: "fail".to_owned(),
                    predicate: ConditionPredicate::Always,
                },
            ],
        },
    );
    let left_id = settled_wf.add_shell_node("on-pass", "printf 'good'");
    let right_id = settled_wf.add_shell_node("on-fail", "printf 'bad'");
    let merge_id = settled_wf.add_merge_node(
        "join",
        MergeNodeConfig {
            policy: MergePolicy::Settled,
            required_inputs: vec!["in_a".to_owned(), "in_b".to_owned()],
        },
    );
    let cleanup_id = settled_wf.add_shell_node("restore-fleet", "printf 'restored'");
    let src_out = settled_wf.graph.node(src_id).expect("src").output_ports[0].id;
    let cond_in = settled_wf.graph.node(cond_id).expect("cond").input_ports[0].id;
    let cond_pass = settled_wf.graph.node(cond_id).expect("cond").output_ports[0].id;
    let cond_fail = settled_wf.graph.node(cond_id).expect("cond").output_ports[1].id;
    let left_in = settled_wf.graph.node(left_id).expect("left").input_ports[0].id;
    let left_out = settled_wf.graph.node(left_id).expect("left").output_ports[0].id;
    let right_in = settled_wf.graph.node(right_id).expect("right").input_ports[0].id;
    let right_out = settled_wf.graph.node(right_id).expect("right").output_ports[0].id;
    let merge_in_a = settled_wf.graph.node(merge_id).expect("merge").input_ports[0].id;
    let merge_in_b = settled_wf.graph.node(merge_id).expect("merge").input_ports[1].id;
    let merge_out = settled_wf.graph.node(merge_id).expect("merge").output_ports[0].id;
    let cleanup_in = settled_wf.graph.node(cleanup_id).expect("cleanup").input_ports[0].id;
    settled_wf.graph.add_edge(src_out, cond_in).expect("src->cond");
    settled_wf.graph.add_edge(cond_pass, left_in).expect("cond->left");
    settled_wf.graph.add_edge(cond_fail, right_in).expect("cond->right");
    settled_wf.graph.add_edge(left_out, merge_in_a).expect("left->merge");
    settled_wf.graph.add_edge(right_out, merge_in_b).expect("right->merge");
    settled_wf.graph.add_edge(merge_out, cleanup_in).expect("merge->cleanup");
    let settled_ncl = workflow_format::workflow_to_nickel(&settled_wf);

    let (_, lint_settled, lint_settled_err) =
        call_tool(&ctx, 23, TOOL_LINT_WORKFLOW, json!({ "source": settled_ncl }));
    assert!(!lint_settled_err);
    assert_eq!(lint_settled["ok"], json!(true));

    let (_, sim_settled, sim_settled_err) = call_tool(
        &ctx,
        24,
        TOOL_SIMULATE_BRANCHES,
        json!({ "source": settled_ncl, "mode": "fail_at", "fail_node_id": "on-pass" }),
    );
    assert!(!sim_settled_err);
    assert_eq!(sim_settled["scenarios_run"], json!(2));
    assert_eq!(sim_settled["failed_scenarios"], json!(1));
    assert_eq!(sim_settled["completed_scenarios"], json!(1));
    assert_eq!(sim_settled["deadlocked_scenarios"], json!(0));
    let scenarios = sim_settled["traces"].as_array().expect("traces");
    let failed_scenario =
        scenarios.iter().find(|scenario| scenario["status"] == json!("failed")).expect("failed scenario");
    let executed = failed_scenario["executed_nodes"].as_array().expect("executed_nodes");
    assert!(
        executed.iter().any(|node| node.as_str().is_some_and(|name| name.contains("join"))),
        "Merge(Settled) join must run on failed scenario: {failed_scenario}"
    );
    assert!(
        executed.iter().any(|node| node.as_str().is_some_and(|name| name.contains("restore-fleet"))),
        "downstream restore-fleet must run after Merge(Settled) on failed scenario: {failed_scenario}"
    );

    // Strict lint promotes shell_injection_hazard and unbounded_execution warnings to fatal.
    let hazard_ncl = r#"
{
  meta = {
    name = "hazard-pipeline",
    description = "Shell interpolation and unbounded timeout",
    created = "2026-12-21T00:00:00Z",
    modified = "2026-12-21T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "seed",
      x = 0,
      y = 0,
      input_ports = [{ id = 10, label = "stdin", type_tag = "string" }],
      output_ports = [
        { id = 11, label = "stdout", type_tag = "string" },
        { id = 12, label = "stderr", type_tag = "string" },
        { id = 13, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 2,
      label = "interpolated",
      x = 120,
      y = 0,
      input_ports = [{ id = 20, label = "stdin", type_tag = "string" }],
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
    { node_id = 1, kind = "shell", command = "printf 'hi'", timeout_secs = 0, pipe_stdin = true },
    { node_id = 2, kind = "shell", command = "echo {{node:1:port:11}}", timeout_secs = 30, pipe_stdin = true },
  ],
}
"#;
    let (_, lint_warn, _) = call_tool(
        &ctx,
        23,
        TOOL_LINT_WORKFLOW,
        json!({ "source": hazard_ncl, "strict": false }),
    );
    assert_eq!(lint_warn["ok"], json!(true));
    assert!(lint_warn["warning_count"].as_u64().is_some_and(|w| w >= 2));

    let (_, lint_strict, _) = call_tool(
        &ctx,
        24,
        TOOL_LINT_WORKFLOW,
        json!({ "source": hazard_ncl, "strict": true }),
    );
    assert_eq!(lint_strict["ok"], json!(false));
    let strict_diags = lint_strict["diagnostics"].as_array().expect("diagnostics");
    assert!(strict_diags.iter().any(|d| d["code"] == json!("shell_injection_hazard") && d["severity"] == json!("fatal")));
    assert!(strict_diags.iter().any(|d| d["code"] == json!("unbounded_execution") && d["severity"] == json!("fatal")));
}

#[test]
fn authority_audit_reports_missing_and_excess_authorities() {
    let root = tempfile::tempdir().expect("temp root");
    let ctx = McpServerContext::new(root.path());
    let multi_ncl = build_multi_authority_nickel();

    // Missing http, file, and credential:env:API_TOKEN; excess agent.
    let (_, audit, is_err) = call_tool(
        &ctx,
        30,
        TOOL_AUTHORITY_AUDIT,
        json!({
            "source": multi_ncl,
            "granted_authorities": ["shell", "agent"],
        }),
    );
    assert!(!is_err, "audit failed: {audit}");
    assert_eq!(audit["authorized"], json!(false));
    assert_eq!(
        audit["missing_authorities"],
        json!(["credential:env:API_TOKEN", "file", "http"])
    );
    assert_eq!(audit["excess_authorities"], json!(["agent"]));
    assert!(
        audit["standalone_grants"].as_array().is_some_and(|grants| grants.len() == 3),
        "expected 3 standalone grants (shell, http, file): {audit}"
    );

    // Granting all required authorities (using category + credentials) authorizes cleanly with zero excess.
    let (_, audit_full, is_err_full) = call_tool(
        &ctx,
        31,
        TOOL_AUTHORITY_AUDIT,
        json!({
            "source": multi_ncl,
            "granted_authorities": ["shell", "http", "file", "credentials"],
        }),
    );
    assert!(!is_err_full);
    assert_eq!(audit_full["authorized"], json!(true));
    assert_eq!(audit_full["missing_authorities"], json!([]));
    assert_eq!(audit_full["excess_authorities"], json!([]));

    // Least-privilege exact credential grant also authorizes cleanly with zero missing/excess.
    let (_, audit_exact, is_err_exact) = call_tool(
        &ctx,
        32,
        TOOL_AUTHORITY_AUDIT,
        json!({
            "source": multi_ncl,
            "granted_authorities": ["process/execute", "http", "file", "credential:env:API_TOKEN"],
        }),
    );
    assert!(!is_err_exact);
    assert_eq!(audit_exact["authorized"], json!(true));
    assert_eq!(audit_exact["missing_authorities"], json!([]));
    assert_eq!(audit_exact["excess_authorities"], json!([]));
}

#[test]
fn security_error_handling_and_unknown_tool_32601() {
    let root = tempfile::tempdir().expect("temp root");
    let ctx = McpServerContext::new(root.path());

    // 1. Path-escape rejection (../../etc/passwd)
    let (_, escape_payload, escape_err) = call_tool(
        &ctx,
        40,
        TOOL_CHECK_WORKFLOW,
        json!({ "path": "../../etc/passwd" }),
    );
    assert!(escape_err, "path escape must return tool error");
    assert_eq!(escape_payload["error"]["code"], json!("path_escape"));

    // 2. Absolute path outside workspace root
    let (_, abs_payload, abs_err) = call_tool(
        &ctx,
        41,
        TOOL_LINT_WORKFLOW,
        json!({ "path": "/etc/passwd" }),
    );
    assert!(abs_err, "outside absolute path must return tool error");
    assert_eq!(abs_payload["error"]["code"], json!("path_escape"));

    // 3. Symlink escape on Unix
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().expect("outside dir");
        let outside_file = outside.path().join("secret.ncl");
        std::fs::write(&outside_file, SAMPLE_INLINE_NICKEL).expect("write outside");
        std::os::unix::fs::symlink(&outside_file, root.path().join("sneaky.ncl")).expect("symlink");

        let (_, sym_payload, sym_err) = call_tool(
            &ctx,
            42,
            TOOL_EXPLAIN_PLAN,
            json!({ "path": "sneaky.ncl" }),
        );
        assert!(sym_err, "escaping symlink must return tool error");
        assert_eq!(sym_payload["error"]["code"], json!("path_escape"));
    }

    // 4. Unknown tool -> clean JSON-RPC -32601 error
    let unknown_tool_req = json!({
        "jsonrpc": "2.0",
        "id": 43,
        "method": "tools/call",
        "params": {
            "name": "lattice_execute_shell_dangerously",
            "arguments": {},
        },
    });
    let unknown_tool_resp = handle_json_rpc_line(&unknown_tool_req.to_string(), &ctx).expect("response");
    assert_eq!(unknown_tool_resp["id"], json!(43));
    assert_eq!(unknown_tool_resp["error"]["code"], json!(RPC_METHOD_NOT_FOUND));

    // 5. Invalid Nickel source returns structured error without crashing server
    let (_, invalid_payload, invalid_err) = call_tool(
        &ctx,
        44,
        TOOL_CHECK_WORKFLOW,
        json!({ "source": "let broken = in" }),
    );
    assert!(invalid_err);
    assert_eq!(invalid_payload["valid"], json!(false));
    assert!(invalid_payload["error"]["code"].as_str().is_some());
    assert!(invalid_payload["diagnostics"].as_array().is_some_and(|d| !d.is_empty()));

    // 6. Oversized line rejected cleanly by handle_json_rpc_line
    let huge = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":45,\"method\":\"ping\",\"pad\":\"{}\"}}",
        "x".repeat(MAX_MCP_LINE_BYTES + 16)
    );
    let huge_resp = handle_json_rpc_line(&huge, &ctx).expect("oversized response");
    assert_eq!(huge_resp["error"]["code"], json!(RPC_INVALID_REQUEST));

    // 7. Malformed JSON -> -32700 parse error; batch array -> -32600 invalid request
    let bad_json = handle_json_rpc_line("{not valid json", &ctx).expect("parse error");
    assert_eq!(bad_json["error"]["code"], json!(RPC_PARSE_ERROR));
    let batch = handle_json_rpc_line(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#, &ctx).expect("batch error");
    assert_eq!(batch["error"]["code"], json!(RPC_INVALID_REQUEST));

    // 8. Server still serves normal requests cleanly afterwards
    let ping = handle_json_rpc_line(r#"{"jsonrpc":"2.0","id":46,"method":"ping"}"#, &ctx).expect("ping");
    assert_eq!(ping["id"], json!(46));
    assert_eq!(ping["result"], json!({}));
}

#[test]
fn full_stdio_multi_message_session_in_memory() {
    let root = tempfile::tempdir().expect("temp root");
    let wf_path = root.path().join("triage.ncl");
    let example = std::fs::read_to_string(Path::new("examples/workflows/log-triage.ncl")).expect("read example");
    std::fs::write(&wf_path, example).expect("write fixture");

    let ctx = McpServerContext::with_hooks(root.path(), McpAnalysisHooks::default());

    let messages = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string(),
        json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{"name":TOOL_CHECK_WORKFLOW,"arguments":{"path":"triage.ncl"}}
        })
        .to_string(),
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"ping\",\"overflow\":\"{}\"}}",
            "z".repeat(MAX_MCP_LINE_BYTES + 128)
        ),
        json!({
            "jsonrpc":"2.0",
            "id":5,
            "method":"tools/call",
            "params":{"name":TOOL_AUTHORITY_AUDIT,"arguments":{"path":"triage.ncl","granted_authorities":["shell"]}}
        })
        .to_string(),
    ];

    let input = format!("{}\n", messages.join("\n"));
    let mut reader = BufReader::new(input.as_bytes());
    let mut output = Vec::new();
    run_mcp_io(&mut reader, &mut output, &ctx).expect("stdio session succeeds");

    let text = String::from_utf8(output).expect("utf8 stdout");
    let responses: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect();

    // 6 input messages minus 1 notification = 5 responses
    assert_eq!(responses.len(), 5, "expected 5 responses for 5 requests + 1 notification");
    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(responses[0]["result"]["protocolVersion"], json!("2024-11-05"));
    assert_eq!(responses[1]["id"], json!(2));
    assert_eq!(responses[1]["result"]["tools"].as_array().expect("tools").len(), 5);
    assert_eq!(responses[2]["id"], json!(3));
    assert_eq!(responses[2]["result"]["isError"], json!(false));
    let check_json: Value =
        serde_json::from_str(responses[2]["result"]["content"][0]["text"].as_str().expect("text")).expect("json");
    assert_eq!(check_json["valid"], json!(true));
    assert_eq!(check_json["node_count"], json!(3));
    assert_eq!(responses[3]["error"]["code"], json!(RPC_INVALID_REQUEST));
    assert_eq!(responses[4]["id"], json!(5));
    let audit_json: Value =
        serde_json::from_str(responses[4]["result"]["content"][0]["text"].as_str().expect("text")).expect("json");
    assert_eq!(audit_json["authorized"], json!(true));
}

fn build_agent_prompt_file_nickel(prompt_file_literal: &str) -> String {
    format!(
        r#"
{{
  meta = {{
    name = "mcp-agent-prompt-file",
    description = "Workflow with relative Markdown agent prompt file for MCP confinement tests",
    created = "2026-12-21T00:00:00Z",
    modified = "2026-12-21T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "prepare",
      x = 0,
      y = 0,
      input_ports = [{{ id = 10, label = "stdin", type_tag = "string" }}],
      output_ports = [
        {{ id = 11, label = "stdout", type_tag = "string" }},
        {{ id = 12, label = "stderr", type_tag = "string" }},
        {{ id = 13, label = "exit", type_tag = "exitcode" }},
      ],
    }},
    {{
      id = 2,
      label = "review",
      x = 240,
      y = 0,
      input_ports = [
        {{ id = 20, label = "prompt", type_tag = "string" }},
        {{ id = 21, label = "image", type_tag = "image" }},
        {{ id = 22, label = "json", type_tag = "json" }},
      ],
      output_ports = [
        {{ id = 23, label = "text", type_tag = "string" }},
        {{ id = 24, label = "json", type_tag = "json" }},
        {{ id = 25, label = "image", type_tag = "image" }},
        {{ id = 26, label = "artifact", type_tag = "bytes" }},
        {{ id = 27, label = "metadata", type_tag = "json" }},
      ],
    }},
  ],
  edges = [
    {{ source = 11, target = 20 }},
  ],
  configs = [
    {{
      node_id = 1,
      kind = "shell",
      command = "printf 'context'",
      timeout_secs = 30,
      pipe_stdin = false,
    }},
    {{
      node_id = 2,
      kind = "agent",
      agent_target = "pi",
      agent_prompt = "",
      agent_prompt_file = ["{prompt_file_literal}"],
      agent_output_mode = "text",
      agent_tool_policy = "read-only",
    }},
  ],
}}
"#
    )
}

#[test]
fn on_disk_workflow_with_relative_markdown_agent_prompt_succeeds_across_mcp_tools() {
    let root = tempfile::tempdir().expect("temp root");
    let wf_dir = root.path().join("workflows");
    let prompts_dir = wf_dir.join("prompts");
    std::fs::create_dir_all(&prompts_dir).expect("create prompts dir");
    std::fs::write(prompts_dir.join("review.md"), "# Review\nAudit the upstream context.\n").expect("write prompt");
    std::fs::write(
        wf_dir.join("agent-review.ncl"),
        build_agent_prompt_file_nickel("prompts/review.md"),
    )
    .expect("write workflow");

    let ctx = McpServerContext::new(root.path());
    let rel_path = "workflows/agent-review.ncl";

    let (_, check, check_err) = call_tool(&ctx, 50, TOOL_CHECK_WORKFLOW, json!({ "path": rel_path }));
    assert!(!check_err, "check failed: {check}");
    assert_eq!(check["valid"], json!(true));
    assert_eq!(check["node_count"], json!(2));

    let (_, lint, lint_err) = call_tool(&ctx, 51, TOOL_LINT_WORKFLOW, json!({ "path": rel_path }));
    assert!(!lint_err, "lint failed: {lint}");
    assert_eq!(lint["ok"], json!(true));
    assert_eq!(lint["fatal_count"], json!(0));

    let (_, plan, plan_err) = call_tool(&ctx, 52, TOOL_EXPLAIN_PLAN, json!({ "path": rel_path }));
    assert!(!plan_err, "plan failed: {plan}");
    assert_eq!(plan["waves"].as_array().expect("waves").len(), 2);

    let (_, sim, sim_err) = call_tool(&ctx, 53, TOOL_SIMULATE_BRANCHES, json!({ "path": rel_path }));
    assert!(!sim_err, "sim failed: {sim}");
    assert_eq!(sim["completed_scenarios"], json!(1));
    assert_eq!(sim["deadlocked_scenarios"], json!(0));

    let (_, audit, audit_err) = call_tool(
        &ctx,
        54,
        TOOL_AUTHORITY_AUDIT,
        json!({ "path": rel_path, "granted_authorities": ["shell", "agent"] }),
    );
    assert!(!audit_err, "audit failed: {audit}");
    assert_eq!(audit["authorized"], json!(true));
    assert_eq!(audit["required_authorities"], json!(["agent", "shell"]));

    // Live smoke verification against production kiln workflows if present on disk.
    let kiln_root = Path::new("/home/brittonr/git/OnixResearch/kiln");
    for rel_kiln_wf in ["workflows/kiln-arena.ncl", "workflows/kiln-gc.ncl"] {
        if kiln_root.join(rel_kiln_wf).exists() {
            let kiln_ctx = McpServerContext::new(kiln_root);
            let (_, kiln_check, kiln_check_err) =
                call_tool(&kiln_ctx, 55, TOOL_CHECK_WORKFLOW, json!({ "path": rel_kiln_wf }));
            assert!(!kiln_check_err, "live kiln check failed for {rel_kiln_wf}: {kiln_check}");
            assert_eq!(kiln_check["valid"], json!(true));

            let (_, kiln_lint, kiln_lint_err) =
                call_tool(&kiln_ctx, 56, TOOL_LINT_WORKFLOW, json!({ "path": rel_kiln_wf }));
            assert!(!kiln_lint_err, "live kiln lint failed for {rel_kiln_wf}: {kiln_lint}");
            assert_eq!(kiln_lint["ok"], json!(true), "live kiln lint diagnostics: {kiln_lint}");
        }
    }
}

#[test]
fn agent_prompt_path_escape_rejected_fail_closed_in_mcp_server() {
    let root = tempfile::tempdir().expect("temp root");
    let outside = tempfile::tempdir().expect("outside dir");
    let outside_secret = outside.path().join("outside.md");
    std::fs::write(&outside_secret, "# Secret\nDo not leak this file.\n").expect("write outside secret");

    let wf_dir = root.path().join("workflows");
    let prompts_dir = wf_dir.join("prompts");
    std::fs::create_dir_all(&prompts_dir).expect("create prompts dir");

    // 1. Relative parent-directory traversal (`../../outside.md`)
    std::fs::write(
        wf_dir.join("escape-rel.ncl"),
        build_agent_prompt_file_nickel("../../outside.md"),
    )
    .expect("write escape-rel.ncl");

    // 2. Relative non-.md traversal (`../../../etc/passwd`)
    std::fs::write(
        wf_dir.join("escape-passwd.ncl"),
        build_agent_prompt_file_nickel("../../../etc/passwd"),
    )
    .expect("write escape-passwd.ncl");

    // 3. Absolute prompt path outside workspace root
    let abs_escaped = outside_secret.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        wf_dir.join("escape-abs.ncl"),
        build_agent_prompt_file_nickel(&abs_escaped),
    )
    .expect("write escape-abs.ncl");

    let ctx = McpServerContext::new(root.path());

    for (idx, rel_wf) in [
        "workflows/escape-rel.ncl",
        "workflows/escape-passwd.ncl",
        "workflows/escape-abs.ncl",
    ]
    .iter()
    .enumerate()
    {
        for tool in [
            TOOL_CHECK_WORKFLOW,
            TOOL_LINT_WORKFLOW,
            TOOL_EXPLAIN_PLAN,
            TOOL_SIMULATE_BRANCHES,
            TOOL_AUTHORITY_AUDIT,
        ] {
            let (_, payload, is_err) = call_tool(&ctx, 60 + idx as i64, tool, json!({ "path": rel_wf }));
            assert!(is_err, "{tool} on {rel_wf} must fail closed: {payload}");
            assert_eq!(
                payload["error"]["code"],
                json!("path_escape"),
                "{tool} on {rel_wf} must report path_escape: {payload}"
            );
        }
    }

    // 4. Symlink inside prompts/ pointing outside workspace root
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_secret, prompts_dir.join("sneaky.md")).expect("symlink");
        std::fs::write(
            wf_dir.join("escape-symlink.ncl"),
            build_agent_prompt_file_nickel("prompts/sneaky.md"),
        )
        .expect("write escape-symlink.ncl");

        let (_, payload, is_err) = call_tool(
            &ctx,
            70,
            TOOL_LINT_WORKFLOW,
            json!({ "path": "workflows/escape-symlink.ncl" }),
        );
        assert!(is_err, "escaping prompt symlink must fail closed: {payload}");
        assert_eq!(
            payload["error"]["code"],
            json!("path_escape"),
            "escaping prompt symlink must report path_escape: {payload}"
        );
    }
}
