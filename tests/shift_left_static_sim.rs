use std::collections::HashMap;
use std::path::Path;

use lattice::agent_node::OutputMode;
use lattice::agent_node::Target;
use lattice::control_flow::ConditionBranch;
use lattice::control_flow::ConditionNodeConfig;
use lattice::control_flow::ConditionPredicate;
use lattice::control_flow::MergeNodeConfig;
use lattice::control_flow::MergePolicy;
use lattice::credentials::NodeCredentialRefs;
use lattice::credentials::SecretRef;
use lattice::engine::workflow::NodeConfig;
use lattice::engine::workflow::NodeId;
use lattice::engine::workflow::NodeRunnerSettings;
use lattice::engine::workflow::Workflow;
use lattice::engine::workflow::WorkflowTimestamp;
use lattice::file_node::FileOperationKind;
use lattice::shift_left::LINT_REPORT_SCHEMA;
use lattice::shift_left::LintOptions;
use lattice::shift_left::PLAN_REPORT_SCHEMA;
use lattice::shift_left::SIM_REPORT_SCHEMA;
use lattice::shift_left::ScenarioStatus;
use lattice::shift_left::ShiftLeftDiagnosticCode;
use lattice::shift_left::ShiftLeftSeverity;
use lattice::shift_left::SimulationMode;
use lattice::shift_left::explain_workflow_plan;
use lattice::shift_left::lint_nickel_file;
use lattice::shift_left::lint_nickel_source;
use lattice::shift_left::lint_workflow;
use lattice::shift_left::lint_workflow_with_options;
use lattice::shift_left::load_workflow_from_nickel_file;
use lattice::shift_left::load_workflow_from_nickel_source;
use lattice::shift_left::simulate_workflow;

fn connect(workflow: &mut Workflow, src: NodeId, src_port_label: &str, dst: NodeId, dst_port_label: &str) {
    let source_port = workflow
        .graph
        .node(src)
        .expect("source node")
        .output_ports
        .iter()
        .find(|port| port.label == src_port_label)
        .expect("source port")
        .id;
    let target_port = workflow
        .graph
        .node(dst)
        .expect("target node")
        .input_ports
        .iter()
        .find(|port| port.label == dst_port_label)
        .expect("target port")
        .id;
    workflow.graph.add_edge(source_port, target_port).expect("connect edge");
}

fn build_condition_diamond(name: &str, merge_policy: MergePolicy) -> Workflow {
    let mut workflow = Workflow::new(name, WorkflowTimestamp::epoch());
    let start = workflow.add_shell_node("start", "echo true");
    let cond = workflow.add_condition_node("gate", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "true".to_string(),
                predicate: ConditionPredicate::BoolEquals(true),
            },
            ConditionBranch {
                label: "false".to_string(),
                predicate: ConditionPredicate::BoolEquals(false),
            },
        ],
    });
    let left = workflow.add_shell_node("arm_true", "echo passed");
    let right = workflow.add_shell_node("arm_false", "echo fallback");
    let merge = workflow.add_merge_node("join", MergeNodeConfig {
        policy: merge_policy,
        required_inputs: vec!["from_true".to_string(), "from_false".to_string()],
    });
    let finish = workflow.add_shell_node("finish", "echo done");

    connect(&mut workflow, start, "stdout", cond, "value");
    connect(&mut workflow, cond, "true", left, "stdin");
    connect(&mut workflow, cond, "false", right, "stdin");
    connect(&mut workflow, left, "stdout", merge, "from_true");
    connect(&mut workflow, right, "stdout", merge, "from_false");
    connect(&mut workflow, merge, "merged", finish, "stdin");
    workflow
}

#[test]
fn condition_merge_all_deadlock_caught_by_both_linter_and_simulator() {
    let workflow = build_condition_diamond("deadlock-diamond", MergePolicy::All);

    let lint = lint_workflow(&workflow);
    assert_eq!(lint.schema, LINT_REPORT_SCHEMA);
    assert!(!lint.passed, "guaranteed deadlock must fail lint");
    assert!(
        lint.diagnostics.iter().any(|diag| {
            diag.code == ShiftLeftDiagnosticCode::ConditionMergeAllDeadlock
                && diag.severity == ShiftLeftSeverity::Fatal
                && diag.node_label.as_deref() == Some("join")
        }),
        "expected ConditionMergeAllDeadlock on 'join', got: {:?}",
        lint.diagnostics
    );
    assert!(
        lint.diagnostics.iter().any(|diag| {
            diag.code == ShiftLeftDiagnosticCode::DeadBranchOrOrphanNode && diag.node_label.as_deref() == Some("finish")
        }),
        "expected downstream 'finish' flagged as unreachable, got: {:?}",
        lint.diagnostics
    );

    let sim = simulate_workflow(&workflow, SimulationMode::AllBranches { max_scenarios: 256 });
    assert_eq!(sim.schema, SIM_REPORT_SCHEMA);
    assert_eq!(sim.scenarios_run, 2);
    assert_eq!(sim.completed_scenarios, 0);
    assert_eq!(sim.deadlocked_scenarios, 2);
    assert_eq!(sim.total_branches, 2);
    assert_eq!(sim.branches_covered, 2);
    for scenario in &sim.scenarios {
        assert_eq!(scenario.status, ScenarioStatus::Deadlocked);
        assert!(scenario.deadlocked_nodes.contains(&"join".to_string()));
        assert!(scenario.deadlocked_nodes.contains(&"finish".to_string()));
    }
}

#[test]
fn valid_condition_merge_first_diamond_achieves_full_branch_coverage_and_zero_deadlocks() {
    let workflow = build_condition_diamond("valid-diamond", MergePolicy::First);

    let lint = lint_workflow(&workflow);
    assert_eq!(lint.schema, LINT_REPORT_SCHEMA);
    assert!(lint.passed, "valid Merge(First) diamond should pass lint: {:?}", lint.diagnostics);
    assert_eq!(lint.fatal_count, 0);
    assert_eq!(lint.warning_count, 0);

    let sim = simulate_workflow(&workflow, SimulationMode::AllBranches { max_scenarios: 256 });
    assert_eq!(sim.schema, SIM_REPORT_SCHEMA);
    assert_eq!(sim.scenarios_run, 2);
    assert_eq!(sim.completed_scenarios, 2);
    assert_eq!(sim.deadlocked_scenarios, 0);
    assert_eq!(sim.failed_scenarios, 0);
    assert_eq!(sim.branches_covered, 2);
    assert_eq!(sim.total_branches, 2);
    assert!((sim.branch_coverage_pct - 100.0).abs() < f64::EPSILON);

    assert_eq!(sim.scenarios[0].status, ScenarioStatus::Completed);
    assert!(sim.scenarios[0].executed_nodes.contains(&"arm_true".to_string()));
    assert!(sim.scenarios[0].skipped_nodes.contains(&"arm_false".to_string()));
    assert!(sim.scenarios[0].executed_nodes.contains(&"join".to_string()));
    assert!(sim.scenarios[0].executed_nodes.contains(&"finish".to_string()));

    assert_eq!(sim.scenarios[1].status, ScenarioStatus::Completed);
    assert!(sim.scenarios[1].executed_nodes.contains(&"arm_false".to_string()));
    assert!(sim.scenarios[1].skipped_nodes.contains(&"arm_true".to_string()));
    assert!(sim.scenarios[1].executed_nodes.contains(&"join".to_string()));
    assert!(sim.scenarios[1].executed_nodes.contains(&"finish".to_string()));
}

#[test]
fn valid_separate_terminal_sinks_achieve_full_branch_coverage_and_zero_deadlocks() {
    let mut workflow = Workflow::new("split-sinks", WorkflowTimestamp::epoch());
    let start = workflow.add_shell_node("probe", "echo PASS");
    let cond = workflow.add_condition_node("router", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "pass".to_string(),
                predicate: ConditionPredicate::StringEquals("PASS".to_string()),
            },
            ConditionBranch {
                label: "fail".to_string(),
                predicate: ConditionPredicate::StringNotEquals("PASS".to_string()),
            },
        ],
    });
    let ok_sink = workflow.add_shell_node("promote", "echo promote");
    let err_sink = workflow.add_shell_node("rollback", "echo rollback");

    connect(&mut workflow, start, "stdout", cond, "value");
    connect(&mut workflow, cond, "pass", ok_sink, "stdin");
    connect(&mut workflow, cond, "fail", err_sink, "stdin");

    let lint = lint_workflow(&workflow);
    assert!(lint.passed, "separate terminal sinks should pass: {:?}", lint.diagnostics);

    let sim = simulate_workflow(&workflow, SimulationMode::default());
    assert_eq!(sim.scenarios_run, 2);
    assert_eq!(sim.completed_scenarios, 2);
    assert_eq!(sim.deadlocked_scenarios, 0);
    assert_eq!(sim.branches_covered, 2);
    assert_eq!(sim.total_branches, 2);
    assert!((sim.branch_coverage_pct - 100.0).abs() < f64::EPSILON);
}

#[test]
fn broken_template_refs_detect_missing_and_non_ancestor_nodes() {
    let mut workflow = Workflow::new("broken-templates", WorkflowTimestamp::epoch());
    let root = workflow.add_shell_node("root", "echo seed");
    let root_stdout = workflow.graph.node(root).expect("root").output_ports[0].id;

    // Sibling branch: not an ancestor of `consumer`
    let sibling = workflow.add_shell_node("sibling", "echo parallel");
    let sibling_stdout = workflow.graph.node(sibling).expect("sibling").output_ports[0].id;

    // Consumer has valid ancestor ref to `root` (via env), broken ref to `sibling`, and unknown ref.
    let mut env = HashMap::new();
    env.insert("VALID_ROOT".to_string(), format!("{{{{node:{}:port:{}}}}}", root.0, root_stdout.0));
    env.insert("BAD_SIBLING".to_string(), format!("{{{{node:{}:port:{}}}}}", sibling.0, sibling_stdout.0));
    env.insert("MISSING_STEP".to_string(), "{{steps.nonexistent_step.stdout}}".to_string());

    let consumer = workflow.add_shell_node("consumer", "echo \"$VALID_ROOT\"");
    workflow.set_node_config(consumer, NodeConfig::Shell {
        command: "echo \"$VALID_ROOT\"".to_string(),
        cwd: None,
        env,
        timeout_secs: 60,
        pipe_stdin: true,
    });

    connect(&mut workflow, root, "stdout", sibling, "stdin");
    connect(&mut workflow, root, "stdout", consumer, "stdin");

    let lint = lint_workflow(&workflow);
    assert!(!lint.passed);
    let broken: Vec<_> = lint
        .diagnostics
        .iter()
        .filter(|diag| diag.code == ShiftLeftDiagnosticCode::BrokenTemplateRef)
        .collect();
    assert_eq!(broken.len(), 2, "expected 2 broken refs (sibling + missing), got: {broken:?}");
    assert!(broken.iter().any(|diag| diag.message.contains("not a strict topological ancestor")));
    assert!(broken.iter().any(|diag| diag.message.contains("unknown node 'nonexistent_step'")));
}

#[test]
fn shell_injection_hazard_is_warning_by_default_and_fatal_under_strict() {
    let mut workflow = Workflow::new("shell-injection", WorkflowTimestamp::epoch());
    let fetch = workflow.add_shell_node("fetch", "echo untrusted");
    let fetch_stdout = workflow.graph.node(fetch).expect("fetch").output_ports[0].id;

    let unsafe_node = workflow
        .add_shell_node("unsafe_exec", format!("sh -c \"echo {{{{node:{}:port:{}}}}}\"", fetch.0, fetch_stdout.0));
    let safe_node = workflow.add_shell_node("safe_exec", "echo \"$PAYLOAD\"");
    let mut safe_env = HashMap::new();
    safe_env.insert("PAYLOAD".to_string(), format!("{{{{node:{}:port:{}}}}}", fetch.0, fetch_stdout.0));
    workflow.set_node_config(safe_node, NodeConfig::Shell {
        command: "echo \"$PAYLOAD\"".to_string(),
        cwd: None,
        env: safe_env,
        timeout_secs: 60,
        pipe_stdin: true,
    });

    connect(&mut workflow, fetch, "stdout", unsafe_node, "stdin");
    connect(&mut workflow, fetch, "stdout", safe_node, "stdin");

    let normal = lint_workflow(&workflow);
    assert!(normal.passed, "default mode should treat shell injection as warning, got: {:?}", normal.diagnostics);
    let warnings: Vec<_> = normal
        .diagnostics
        .iter()
        .filter(|diag| diag.code == ShiftLeftDiagnosticCode::ShellInjectionHazard)
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].severity, ShiftLeftSeverity::Warning);
    assert_eq!(warnings[0].node_label.as_deref(), Some("unsafe_exec"));

    let strict = lint_workflow_with_options(&workflow, LintOptions { strict: true });
    assert!(!strict.passed, "--strict must promote ShellInjectionHazard to Fatal");
    assert!(strict.diagnostics.iter().any(|diag| {
        diag.code == ShiftLeftDiagnosticCode::ShellInjectionHazard
            && diag.severity == ShiftLeftSeverity::Fatal
            && diag.node_label.as_deref() == Some("unsafe_exec")
    }));
}

#[test]
fn edge_contracts_detect_schema_and_unit_mismatches_and_accept_declared_conversions() {
    let mut workflow = Workflow::new("edge-contracts", WorkflowTimestamp::epoch());

    let producer = workflow.add_shell_node(
        "emit_codegen",
        "# @output_schema:kamacite.quantities-codegen.v1\n# @output_unit:length:meter\necho 42",
    );
    let mismatched_consumer = workflow.add_shell_node(
        "consume_cache",
        "# @input_schema:valence.verification-cache.v1\n# @input_unit:length:millimeter\ncat",
    );
    let converted_consumer = workflow.add_shell_node(
        "consume_converted",
        "# @input_schema:kamacite.quantities-codegen.v1\n# @input_unit:length:millimeter\n# @convert_unit:length:meter->length:millimeter\ncat",
    );

    connect(&mut workflow, producer, "stdout", mismatched_consumer, "stdin");
    connect(&mut workflow, producer, "stdout", converted_consumer, "stdin");

    let lint = lint_workflow(&workflow);
    assert!(!lint.passed);
    let schema_errors: Vec<_> = lint
        .diagnostics
        .iter()
        .filter(|diag| diag.code == ShiftLeftDiagnosticCode::EdgeContractMismatch)
        .collect();
    let unit_errors: Vec<_> = lint
        .diagnostics
        .iter()
        .filter(|diag| diag.code == ShiftLeftDiagnosticCode::EdgeUnitMismatch)
        .collect();

    assert_eq!(schema_errors.len(), 1, "expected 1 schema mismatch, got: {schema_errors:?}");
    assert_eq!(schema_errors[0].severity, ShiftLeftSeverity::Fatal);
    assert_eq!(schema_errors[0].node_label.as_deref(), Some("consume_cache"));
    assert!(schema_errors[0].message.contains("kamacite.quantities-codegen.v1"));
    assert!(schema_errors[0].message.contains("valence.verification-cache.v1"));

    assert_eq!(unit_errors.len(), 1, "expected 1 unit mismatch (converted edge must pass), got: {unit_errors:?}");
    assert_eq!(unit_errors[0].severity, ShiftLeftSeverity::Fatal);
    assert_eq!(unit_errors[0].node_label.as_deref(), Some("consume_cache"));
    assert!(unit_errors[0].message.contains("length:meter"));
    assert!(unit_errors[0].message.contains("length:millimeter"));
}

#[test]
fn edge_contracts_support_env_and_json_metadata() {
    let mut workflow = Workflow::new("edge-contracts-json", WorkflowTimestamp::epoch());
    let producer = workflow.add_shell_node("p", "echo '{}'");
    let mut p_env = HashMap::new();
    p_env.insert(
        "LATTICE_EDGE_CONTRACT".to_string(),
        r#"{"output_schema":"mneme-compiled-guards.v1","output_unit":"time:ms"}"#.to_string(),
    );
    workflow.set_node_config(producer, NodeConfig::Shell {
        command: "echo '{}'".to_string(),
        cwd: None,
        env: p_env,
        timeout_secs: 30,
        pipe_stdin: false,
    });

    let consumer = workflow.add_shell_node("c", "cat");
    let mut c_env = HashMap::new();
    c_env.insert("INPUT_SCHEMA".to_string(), "mneme-compiled-guards.v1".to_string());
    c_env.insert("INPUT_UNIT".to_string(), "time:s".to_string());
    workflow.set_node_config(consumer, NodeConfig::Shell {
        command: "cat".to_string(),
        cwd: None,
        env: c_env,
        timeout_secs: 30,
        pipe_stdin: true,
    });

    connect(&mut workflow, producer, "stdout", consumer, "stdin");

    let lint = lint_workflow(&workflow);
    assert!(!lint.passed);
    assert!(
        !lint.diagnostics.iter().any(|diag| diag.code == ShiftLeftDiagnosticCode::EdgeContractMismatch),
        "matching schema via JSON + env must not trigger EdgeContractMismatch"
    );
    assert!(
        lint.diagnostics.iter().any(|diag| diag.code == ShiftLeftDiagnosticCode::EdgeUnitMismatch),
        "mismatched time:ms -> time:s must trigger EdgeUnitMismatch"
    );
}

#[test]
fn unbounded_execution_and_dead_branch_orphan_warnings() {
    let mut workflow = Workflow::new("warnings-audit", WorkflowTimestamp::epoch());
    let entry = workflow.add_shell_node("entry", "echo hi");
    workflow.set_node_config(entry, NodeConfig::Shell {
        command: "echo hi".to_string(),
        cwd: None,
        env: HashMap::new(),
        timeout_secs: 0,
        pipe_stdin: false,
    });
    let mut runner = NodeRunnerSettings::new("shell", "local");
    runner.retry_policy = "unbounded".to_string();
    workflow.set_node_runner_settings(entry, runner);

    let cond = workflow.add_condition_node("cond", ConditionNodeConfig {
        branches: vec![
            ConditionBranch {
                label: "wired".to_string(),
                predicate: ConditionPredicate::BoolEquals(true),
            },
            ConditionBranch {
                label: "dangling".to_string(),
                predicate: ConditionPredicate::BoolEquals(false),
            },
        ],
    });
    let handler = workflow.add_shell_node("handler", "echo ok");
    let orphan = workflow.add_shell_node("orphan", "echo lonely");
    let _ = orphan;

    connect(&mut workflow, entry, "stdout", cond, "value");
    connect(&mut workflow, cond, "wired", handler, "stdin");

    let lint = lint_workflow(&workflow);
    assert!(
        lint.diagnostics
            .iter()
            .filter(|diag| diag.code == ShiftLeftDiagnosticCode::UnboundedExecution)
            .count()
            >= 2,
        "expected UnboundedExecution for timeout_secs=0 and retry_policy=unbounded: {:?}",
        lint.diagnostics
    );
    assert!(
        lint.diagnostics.iter().any(|diag| {
            diag.code == ShiftLeftDiagnosticCode::DeadBranchOrOrphanNode && diag.message.contains("dangling")
        }),
        "expected DeadBranchOrOrphanNode for dangling condition branch: {:?}",
        lint.diagnostics
    );
    assert!(
        lint.diagnostics.iter().any(|diag| {
            diag.code == ShiftLeftDiagnosticCode::DeadBranchOrOrphanNode && diag.node_label.as_deref() == Some("orphan")
        }),
        "expected DeadBranchOrOrphanNode for orphan node: {:?}",
        lint.diagnostics
    );
}

#[test]
fn fail_at_node_simulation_marks_impacted_scenarios_failed_and_skips_downstream() {
    let workflow = build_condition_diamond("fail-injection", MergePolicy::First);
    let sim = simulate_workflow(&workflow, SimulationMode::FailAtNode {
        node_id: "arm_true".to_string(),
    });

    assert_eq!(sim.scenarios_run, 2);
    assert_eq!(sim.failed_scenarios, 1);
    assert_eq!(sim.completed_scenarios, 1);
    assert_eq!(sim.deadlocked_scenarios, 0);

    let failed_trace =
        sim.scenarios.iter().find(|trace| trace.status == ScenarioStatus::Failed).expect("one failed trace");
    assert_eq!(failed_trace.failed_nodes, vec!["arm_true".to_string()]);
    assert!(failed_trace.skipped_nodes.contains(&"join".to_string()));
    assert!(failed_trace.skipped_nodes.contains(&"finish".to_string()));

    let ok_trace = sim
        .scenarios
        .iter()
        .find(|trace| trace.status == ScenarioStatus::Completed)
        .expect("one completed trace");
    assert!(ok_trace.executed_nodes.contains(&"arm_false".to_string()));
    assert!(ok_trace.executed_nodes.contains(&"join".to_string()));
    assert!(ok_trace.executed_nodes.contains(&"finish".to_string()));
}

#[test]
fn fail_at_node_simulation_executes_merge_settled_cleanup_while_reporting_failed_scenario() {
    let workflow = build_condition_diamond("fail-injection-settled", MergePolicy::Settled);
    let lint = lint_workflow(&workflow);
    assert!(lint.passed, "Merge(Settled) diamond should pass lint: {:?}", lint.diagnostics);

    let sim = simulate_workflow(&workflow, SimulationMode::FailAtNode {
        node_id: "arm_true".to_string(),
    });

    assert_eq!(sim.scenarios_run, 2);
    assert_eq!(sim.failed_scenarios, 1);
    assert_eq!(sim.completed_scenarios, 1);
    assert_eq!(sim.deadlocked_scenarios, 0);

    let failed_trace =
        sim.scenarios.iter().find(|trace| trace.status == ScenarioStatus::Failed).expect("one failed trace");
    assert_eq!(failed_trace.failed_nodes, vec!["arm_true".to_string()]);
    assert!(
        failed_trace.executed_nodes.contains(&"join".to_string()),
        "Merge(Settled) join must execute after upstream failure: {failed_trace:?}"
    );
    assert!(
        failed_trace.executed_nodes.contains(&"finish".to_string()),
        "downstream cleanup after Merge(Settled) must execute after upstream failure: {failed_trace:?}"
    );

    let ok_trace = sim
        .scenarios
        .iter()
        .find(|trace| trace.status == ScenarioStatus::Completed)
        .expect("one completed trace");
    assert!(ok_trace.executed_nodes.contains(&"arm_false".to_string()));
    assert!(ok_trace.executed_nodes.contains(&"join".to_string()));
    assert!(ok_trace.executed_nodes.contains(&"finish".to_string()));
}

#[test]
fn explain_workflow_plan_computes_waves_critical_path_and_authorities() {
    let mut workflow = Workflow::new("plan-audit", WorkflowTimestamp::epoch());

    let fetch = workflow.add_http_node("fetch_spec", "GET", "https://example.invalid/spec");
    workflow.set_node_config(fetch, NodeConfig::Http {
        method: "GET".to_string(),
        url: "https://example.invalid/spec".to_string(),
        headers: HashMap::new(),
        body: None,
        timeout_secs: 15,
    });

    let fast_shell = workflow.add_shell_node("fast_check", "echo fast");
    workflow.set_node_config(fast_shell, NodeConfig::Shell {
        command: "echo fast".to_string(),
        cwd: None,
        env: HashMap::new(),
        timeout_secs: 10,
        pipe_stdin: true,
    });

    let slow_shell = workflow.add_shell_node("slow_build", "echo build");
    workflow.set_node_config(slow_shell, NodeConfig::Shell {
        command: "echo build".to_string(),
        cwd: None,
        env: HashMap::new(),
        timeout_secs: 120,
        pipe_stdin: true,
    });
    let mut creds = NodeCredentialRefs::default();
    creds.env.insert("API_TOKEN".to_string(), SecretRef::new("env", "API_TOKEN", None));
    workflow.set_node_credentials(slow_shell, creds);

    let save_file = workflow.add_file_node("save_report", FileOperationKind::Write, "out/report.json");
    let review =
        workflow.add_agent_node("agent_review", Target::Pi, "review report @timeout_secs:45", OutputMode::Text);

    connect(&mut workflow, fetch, "body", fast_shell, "stdin");
    connect(&mut workflow, fetch, "body", slow_shell, "stdin");
    connect(&mut workflow, slow_shell, "stdout", save_file, "content");
    connect(&mut workflow, save_file, "content", review, "prompt");

    let plan = explain_workflow_plan(&workflow);
    assert_eq!(plan.schema, PLAN_REPORT_SCHEMA);
    assert!(!plan.has_cycle);
    assert_eq!(plan.waves, vec![
        vec!["fetch_spec".to_string()],
        vec!["fast_check".to_string(), "slow_build".to_string()],
        vec!["save_report".to_string()],
        vec!["agent_review".to_string()],
    ]);
    assert_eq!(plan.critical_path_nodes, vec![
        "fetch_spec".to_string(),
        "slow_build".to_string(),
        "save_report".to_string(),
        "agent_review".to_string(),
    ]);
    // 15s + 120s + 0s + 45s = 180s = 180_000 ms
    assert_eq!(plan.estimated_max_timeout_ms, 180_000);

    assert_eq!(plan.required_authorities["fetch_spec"], vec!["http_network".to_string()]);
    assert_eq!(plan.required_authorities["fast_check"], vec!["local_shell".to_string()]);
    assert_eq!(plan.required_authorities["slow_build"], vec!["credentials".to_string(), "local_shell".to_string()]);
    assert!(plan.required_authorities["save_report"].contains(&"filesystem".to_string()));
    assert_eq!(plan.required_authorities["agent_review"], vec!["agent_model".to_string()]);
    assert!(plan.unbounded_nodes.is_empty());
}

#[test]
fn lint_nickel_source_and_live_fleet_workflow() {
    let inline_ncl = r#"
{
  meta = {
    name = "inline-hardening-loop",
    description = "Inline Nickel DAG with condition + merge(first)",
    created = "2026-12-21T00:00:00Z",
    modified = "2026-12-21T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "audit",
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
      label = "gate",
      x = 200,
      y = 0,
      input_ports = [{ id = 20, label = "value", type_tag = "any" }],
      output_ports = [
        { id = 21, label = "clean", type_tag = "any" },
        { id = 22, label = "repair", type_tag = "any" },
      ],
    },
    {
      id = 3,
      label = "publish",
      x = 400,
      y = -80,
      input_ports = [{ id = 30, label = "stdin", type_tag = "string" }],
      output_ports = [
        { id = 31, label = "stdout", type_tag = "string" },
        { id = 32, label = "stderr", type_tag = "string" },
        { id = 33, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 4,
      label = "remediate",
      x = 400,
      y = 80,
      input_ports = [{ id = 40, label = "stdin", type_tag = "string" }],
      output_ports = [
        { id = 41, label = "stdout", type_tag = "string" },
        { id = 42, label = "stderr", type_tag = "string" },
        { id = 43, label = "exit", type_tag = "exitcode" },
      ],
    },
    {
      id = 5,
      label = "summary",
      x = 600,
      y = 0,
      input_ports = [
        { id = 50, label = "clean_in", type_tag = "any" },
        { id = 51, label = "repair_in", type_tag = "any" },
      ],
      output_ports = [{ id = 52, label = "merged", type_tag = "any" }],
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
    { node_id = 1, kind = "shell", command = "echo CLEAN", timeout_secs = 60, pipe_stdin = false },
    {
      node_id = 2,
      kind = "condition",
      condition_branches = [
        { label = "clean", predicate = "eq:CLEAN" },
        { label = "repair", predicate = "ne:CLEAN" },
      ],
    },
    { node_id = 3, kind = "shell", command = "echo published", timeout_secs = 60, pipe_stdin = true },
    { node_id = 4, kind = "shell", command = "echo remediated", timeout_secs = 120, pipe_stdin = true },
    {
      node_id = 5,
      kind = "merge",
      merge_policy = "first",
      merge_required_inputs = ["clean_in", "repair_in"],
    },
  ],
  triggers = [],
}
"#;

    let report = lint_nickel_source(inline_ncl).expect("inline Nickel workflow lints");
    assert_eq!(report.schema, LINT_REPORT_SCHEMA);
    assert!(report.passed, "inline Nickel DAG should pass lint: {:?}", report.diagnostics);

    let wf = load_workflow_from_nickel_source(inline_ncl).expect("load inline Nickel workflow");
    let sim = simulate_workflow(&wf, SimulationMode::default());
    assert_eq!(sim.completed_scenarios, 2);
    assert_eq!(sim.deadlocked_scenarios, 0);
    assert!((sim.branch_coverage_pct - 100.0).abs() < f64::EPSILON);

    let plan = explain_workflow_plan(&wf);
    assert_eq!(plan.estimated_max_timeout_ms, 180_000);

    // Live fleet workflow smoke check if available on this host.
    let candidate_paths = [
        "/home/brittonr/git/OnixResearch/cairn/workflows/autonomous-hardening-loop.ncl",
        "/home/brittonr/git/OnixResearch/vein/workflows/fleet-seam-audit.ncl",
    ];
    for candidate in candidate_paths {
        let path = Path::new(candidate);
        if path.exists() {
            let live_report =
                lint_nickel_file(path, LintOptions::default()).expect("live fleet Nickel workflow parses and lints");
            assert_eq!(live_report.schema, LINT_REPORT_SCHEMA);
            assert!(
                live_report.passed,
                "live fleet workflow {candidate} should have zero fatal lint diagnostics: {:?}",
                live_report.diagnostics
            );
            let live_wf = load_workflow_from_nickel_file(path).expect("load live fleet workflow");
            let live_plan = explain_workflow_plan(&live_wf);
            assert!(!live_plan.has_cycle);
            assert!(!live_plan.waves.is_empty());
            let live_sim = simulate_workflow(&live_wf, SimulationMode::default());
            assert_eq!(live_sim.deadlocked_scenarios, 0);
            assert!(live_sim.completed_scenarios >= 1);
            break;
        }
    }
}

fn build_markdown_agent_prompt_nickel(prompt_file_literal: &str) -> String {
    format!(
        r#"
{{
  meta = {{
    name = "markdown-agent-pipeline",
    description = "Workflow with relative Markdown agent prompt file",
    created = "2026-12-21T00:00:00Z",
    modified = "2026-12-21T00:00:00Z",
  }},
  nodes = [
    {{
      id = 1,
      label = "collect",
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
      label = "reviewer",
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
      command = "printf 'ready'",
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
  triggers = [],
}}
"#
    )
}

#[test]
fn markdown_agent_prompt_file_resolves_cleanly_in_lint_plan_and_sim() {
    let root = tempfile::tempdir().expect("tempdir");
    let wf_dir = root.path().join("workflows");
    let prompt_dir = wf_dir.join("prompts");
    std::fs::create_dir_all(&prompt_dir).expect("create prompts dir");

    let prompt_body = "# Review Agent\nInspect upstream context and emit a concise summary.\n";
    std::fs::write(prompt_dir.join("review.md"), prompt_body).expect("write prompt");
    let wf_path = wf_dir.join("agent-pipeline.ncl");
    std::fs::write(&wf_path, build_markdown_agent_prompt_nickel("prompts/review.md")).expect("write workflow");

    let workflow = load_workflow_from_nickel_file(&wf_path).expect("workflow with Markdown prompt file loads");
    let agent_settings = workflow
        .graph
        .nodes()
        .find_map(|node| match workflow.node_config(node.id) {
            Some(NodeConfig::Agent(settings)) => Some(settings),
            _ => None,
        })
        .expect("agent node present");
    assert_eq!(agent_settings.prompt, prompt_body);
    assert_eq!(agent_settings.prompt_file.as_deref(), Some("prompts/review.md"));

    let lint = lint_nickel_file(&wf_path, LintOptions::default()).expect("lint resolves Markdown prompt file");
    assert_eq!(lint.schema, LINT_REPORT_SCHEMA);
    assert!(lint.passed, "expected zero fatal diagnostics, got: {:?}", lint.diagnostics);
    assert_eq!(lint.fatal_count, 0);

    let plan = explain_workflow_plan(&workflow);
    assert_eq!(plan.schema, PLAN_REPORT_SCHEMA);
    assert!(!plan.has_cycle);
    assert_eq!(plan.waves, vec![vec!["collect".to_string()], vec!["reviewer".to_string()]]);
    assert_eq!(plan.required_authorities["reviewer"], vec!["agent_model".to_string()]);

    let sim = simulate_workflow(&workflow, SimulationMode::default());
    assert_eq!(sim.schema, SIM_REPORT_SCHEMA);
    assert_eq!(sim.completed_scenarios, 1);
    assert_eq!(sim.deadlocked_scenarios, 0);
    assert_eq!(sim.failed_scenarios, 0);

    // Traversal prompt path must still be rejected cleanly.
    let escape_path = wf_dir.join("escape-agent.ncl");
    std::fs::write(&escape_path, build_markdown_agent_prompt_nickel("../../outside.md")).expect("write escape wf");
    let escape_err = load_workflow_from_nickel_file(&escape_path).expect_err("traversal prompt path must fail");
    assert!(
        escape_err.contains("traversal") || escape_err.contains("relative"),
        "unexpected error message for traversal prompt path: {escape_err}"
    );
}

#[test]
fn live_kiln_markdown_agent_workflows_load_lint_plan_and_sim() {
    let kiln_candidates = [
        "/home/brittonr/git/OnixResearch/kiln/workflows/kiln-arena.ncl",
        "/home/brittonr/git/OnixResearch/kiln/workflows/kiln-gc.ncl",
    ];
    for candidate in kiln_candidates {
        let path = Path::new(candidate);
        if !path.exists() {
            continue;
        }
        let wf = load_workflow_from_nickel_file(path)
            .unwrap_or_else(|err| panic!("live kiln workflow {candidate} failed to load: {err}"));
        let agent_count = wf
            .graph
            .nodes()
            .filter(|node| match wf.node_config(node.id) {
                Some(NodeConfig::Agent(settings)) => {
                    assert!(
                        !settings.prompt.trim().is_empty(),
                        "{candidate} node '{}' must have resolved non-empty prompt",
                        node.label
                    );
                    assert!(
                        settings.prompt_file.is_some(),
                        "{candidate} node '{}' expected prompt_file metadata",
                        node.label
                    );
                    true
                }
                _ => false,
            })
            .count();
        assert!(agent_count >= 1, "expected at least one agent node in {candidate}");

        let lint = lint_nickel_file(path, LintOptions::default())
            .unwrap_or_else(|err| panic!("live kiln workflow {candidate} failed to lint: {err}"));
        assert_eq!(lint.schema, LINT_REPORT_SCHEMA);
        assert!(
            lint.passed,
            "live kiln workflow {candidate} should pass lint with 0 fatal diagnostics: {:?}",
            lint.diagnostics
        );

        let plan = explain_workflow_plan(&wf);
        assert!(!plan.has_cycle, "{candidate} should be acyclic");
        assert!(!plan.waves.is_empty(), "{candidate} should have execution waves");

        let sim = simulate_workflow(&wf, SimulationMode::default());
        assert_eq!(sim.deadlocked_scenarios, 0, "{candidate} should have zero deadlocks");
        assert!(sim.completed_scenarios >= 1, "{candidate} should complete at least one scenario");
    }
}

#[test]
fn lint_and_validate_workflow_agree_on_invalid_expression_syntax() {
    use lattice::workflow_validation::WorkflowDiagnosticCode;
    use lattice::workflow_validation::has_fatal_diagnostics;
    use lattice::workflow_validation::validate_workflow;

    // 1. Nested POSIX fallback `${A:-${B:-}}` produces unescaped `}}` in shell commands:
    // both `validate_workflow` (used by `lattice import`) and `lint_workflow` must reject it.
    let nested_posix_ncl = r#"
{
  meta = {
    name = "nested-posix-fallback",
    description = "Shell command with nested POSIX fallback braces",
    created = "2026-12-29T00:00:00Z",
    modified = "2026-12-29T00:00:00Z",
  },
  nodes = [
    {
      id = 1,
      label = "run_shell",
      x = 0,
      y = 0,
      input_ports = [{ id = 10, label = "stdin", type_tag = "string" }],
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
      command = "val=\"${A:-${B:-}}\"; printf '%s\\n' \"$val\"",
      timeout_secs = 30,
      pipe_stdin = false,
    },
  ],
  triggers = [],
}
"#;

    let wf = load_workflow_from_nickel_source(nested_posix_ncl).expect("load nested POSIX workflow");
    let validation = validate_workflow(&wf);
    assert!(
        validation.iter().any(|diag| diag.code == WorkflowDiagnosticCode::InvalidExpressionSyntax),
        "validate_workflow / import must reject nested POSIX fallback '${{A:-${{B:-}}}}': {validation:?}"
    );
    let lint_strict = lint_workflow_with_options(&wf, LintOptions { strict: true });
    assert!(
        !lint_strict.passed,
        "lattice lint --strict must also reject nested POSIX fallback '${{A:-${{B:-}}}}': {:?}",
        lint_strict.diagnostics
    );
    assert!(
        lint_strict.diagnostics.iter().any(|diag| {
            diag.code == ShiftLeftDiagnosticCode::BrokenTemplateRef
                && diag.severity == ShiftLeftSeverity::Fatal
                && diag.message.contains("unexpected closing '}}' delimiter")
        }),
        "expected fatal BrokenTemplateRef for unexpected closing '}}', got: {:?}",
        lint_strict.diagnostics
    );

    // 2. Valid expression followed by stray `}}` in the same field must fail both.
    let mut mixed_wf = Workflow::new("valid-expr-plus-stray-close", WorkflowTimestamp::epoch());
    let root = mixed_wf.add_shell_node("root", "echo seed");
    let root_stdout = mixed_wf.graph.node(root).expect("root").output_ports[0].id;
    let consumer = mixed_wf.add_shell_node("consumer", "echo \"$VAL\"");
    let mut env = HashMap::new();
    env.insert("VAL".to_string(), format!("{{{{node:{}:port:{}}}}}:${{A:-${{B:-}}}}", root.0, root_stdout.0));
    mixed_wf.set_node_config(consumer, NodeConfig::Shell {
        command: "echo \"$VAL\"".to_string(),
        cwd: None,
        env,
        timeout_secs: 30,
        pipe_stdin: true,
    });
    connect(&mut mixed_wf, root, "stdout", consumer, "stdin");

    assert!(
        validate_workflow(&mixed_wf)
            .iter()
            .any(|diag| diag.code == WorkflowDiagnosticCode::InvalidExpressionSyntax)
    );
    let mixed_lint = lint_workflow_with_options(&mixed_wf, LintOptions { strict: true });
    assert!(!mixed_lint.passed, "stray '}}' after valid ref must fail lint: {:?}", mixed_lint.diagnostics);

    // 3. Unsupported `{{steps.<ancestor>.stdout}}` referencing a real ancestor fails
    // `validate_workflow` with `InvalidExpressionSyntax` and must also fail `lint_workflow`.
    let mut steps_wf = Workflow::new("unsupported-steps-syntax", WorkflowTimestamp::epoch());
    let producer = steps_wf.add_shell_node("producer", "echo ok");
    let reader = steps_wf.add_shell_node("reader", "echo \"$OUT\"");
    let mut reader_env = HashMap::new();
    reader_env.insert("OUT".to_string(), "{{steps.producer.stdout}}".to_string());
    steps_wf.set_node_config(reader, NodeConfig::Shell {
        command: "echo \"$OUT\"".to_string(),
        cwd: None,
        env: reader_env,
        timeout_secs: 30,
        pipe_stdin: true,
    });
    connect(&mut steps_wf, producer, "stdout", reader, "stdin");

    assert!(
        validate_workflow(&steps_wf)
            .iter()
            .any(|diag| diag.code == WorkflowDiagnosticCode::InvalidExpressionSyntax)
    );
    let steps_lint = lint_workflow_with_options(&steps_wf, LintOptions { strict: true });
    assert!(
        !steps_lint.passed,
        "unsupported '{{steps.<ancestor>.stdout}}' must fail lint: {:?}",
        steps_lint.diagnostics
    );

    // 4. OperationPack invalid binding syntax is not scanned by `collect_template_fields`,
    // so `lint_workflow` must still forward `validate_workflow`'s fatal `InvalidExpressionSyntax`.
    let mut pack_wf = Workflow::new("broken-pack-binding", WorkflowTimestamp::epoch());
    let pack_node = pack_wf.add_operation_pack_node("bad_pack", lattice::operation_pack::OperationPackNodeConfig {
        pack_path: "pack".to_string(),
        lock_path: "pack.lock".to_string(),
        instances_path: "instances.ncl".to_string(),
        instance_id: "acme-1".to_string(),
        method: "inspect".to_string(),
        arguments: serde_json::json!({
            "query": "$ref:node_output:not_a_node_id"
        }),
        input_bindings: std::collections::BTreeMap::new(),
        allow_licenses: Vec::new(),
        confirm_trust_local: true,
        confirm_read_only: true,
        mutation_approval_digest: None,
        mutation_approval_binding: None,
        side_effect: lattice::operation::model::SideEffectClass::ReadOnly,
        timeout_secs: Some(30),
        sequence: 1,
        ca_store_path: None,
    });
    let _ = pack_node;

    let pack_validation = validate_workflow(&pack_wf);
    assert!(
        pack_validation.iter().any(|diag| diag.code == WorkflowDiagnosticCode::InvalidExpressionSyntax),
        "broken OperationPack binding must fail validate_workflow with InvalidExpressionSyntax: {pack_validation:?}"
    );
    let pack_lint = lint_workflow_with_options(&pack_wf, LintOptions { strict: true });
    assert!(
        !pack_lint.passed && has_fatal_diagnostics(&pack_validation),
        "broken OperationPack binding must also fail lint_workflow: {:?}",
        pack_lint.diagnostics
    );
}
