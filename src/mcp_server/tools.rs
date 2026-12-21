//! MCP tool schema definitions and strictly read-only tool dispatch for `lattice mcp`.

use serde_json::Map;
use serde_json::Value;
use serde_json::json;

use super::McpServerContext;
use super::analysis;
use super::analysis::DEFAULT_MAX_SIM_SCENARIOS;
use super::analysis::MAX_SIM_SCENARIOS_CAP;
use super::analysis::SimulationModeKind;
use super::analysis::SimulationRequest;
use super::confinement;
use super::confinement::WorkflowLoadError;
use super::confinement::WorkflowSourceInput;

/// JSON-RPC error code for unknown method or unknown tool (`-32601`).
pub const RPC_METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC error code for invalid parameters (`-32602`).
pub const RPC_INVALID_PARAMS: i64 = -32602;

/// JSON-RPC level error returned directly in the envelope `error` object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    #[must_use]
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Canonical names of the 5 read-only tools exposed by `lattice mcp`.
pub const TOOL_CHECK_WORKFLOW: &str = "lattice_check_workflow";
pub const TOOL_LINT_WORKFLOW: &str = "lattice_lint_workflow";
pub const TOOL_SIMULATE_BRANCHES: &str = "lattice_simulate_branches";
pub const TOOL_EXPLAIN_PLAN: &str = "lattice_explain_plan";
pub const TOOL_AUTHORITY_AUDIT: &str = "lattice_authority_audit";

/// Return the MCP `tools/list` schema definitions for all 5 read-only Lattice tools.
#[must_use]
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": TOOL_CHECK_WORKFLOW,
            "description": "Read-only T-0 workflow validation. Parses and validates a workspace-confined .ncl workflow file or inline Nickel source string via Lattice's Nickel importer and validator, returning validity, workflow_revision, node/edge counts, and structured diagnostics.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-confined relative or absolute path to a .ncl workflow file (mutually exclusive with `source`)."
                    },
                    "source": {
                        "type": "string",
                        "description": "Inline Nickel (.ncl) workflow source text for pre-write validation without touching disk (mutually exclusive with `path`)."
                    }
                }
            }
        },
        {
            "name": TOOL_LINT_WORKFLOW,
            "description": "Read-only static workflow linter. Checks a .ncl workflow file or inline source for Condition->Merge(All) deadlocks, broken template references, shell-injection hazards, unbounded timeouts, dead branches, and typed edge contract issues.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-confined path to a .ncl workflow file (mutually exclusive with `source`)."
                    },
                    "source": {
                        "type": "string",
                        "description": "Inline Nickel (.ncl) workflow source text (mutually exclusive with `path`)."
                    },
                    "strict": {
                        "type": "boolean",
                        "default": false,
                        "description": "When true, promotes warnings (shell-injection hazards, unbounded timeouts, dead branches) to fatal diagnostics."
                    }
                }
            }
        },
        {
            "name": TOOL_SIMULATE_BRANCHES,
            "description": "Zero-I/O deterministic branch simulator. Exhaustively enumerates reachable Condition branch combinations (or simulates node failure at `fail_node_id`), reporting branch coverage, deadlocked Merge(All) scenarios, and per-branch execution traces.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-confined path to a .ncl workflow file (mutually exclusive with `source`)."
                    },
                    "source": {
                        "type": "string",
                        "description": "Inline Nickel (.ncl) workflow source text (mutually exclusive with `path`)."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["all_branches", "fail_at"],
                        "default": "all_branches",
                        "description": "Simulation mode: `all_branches` enumerates Condition branch choices; `fail_at` injects a failure at `fail_node_id`."
                    },
                    "fail_node_id": {
                        "type": "string",
                        "description": "Target node ID (e.g. \"2\", \"node:2\") or node label to fail when `mode` is \"fail_at\"."
                    },
                    "max_scenarios": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SIM_SCENARIOS_CAP,
                        "default": DEFAULT_MAX_SIM_SCENARIOS,
                        "description": "Upper bound on simulated branch scenarios."
                    }
                }
            }
        },
        {
            "name": TOOL_EXPLAIN_PLAN,
            "description": "Read-only static execution planner. Computes deterministic topological execution waves, critical path, worst-case timeout bound, and per-node required authorities for a .ncl workflow file or inline source.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-confined path to a .ncl workflow file (mutually exclusive with `source`)."
                    },
                    "source": {
                        "type": "string",
                        "description": "Inline Nickel (.ncl) workflow source text (mutually exclusive with `path`)."
                    }
                }
            }
        },
        {
            "name": TOOL_AUTHORITY_AUDIT,
            "description": "Read-only pre-execution authority auditor. Inspects all required capabilities/authorities (shell, http, file, agent, credentials) and standalone Choregraph grants for a .ncl workflow, comparing against optional `granted_authorities` to report missing and excess grants.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Workspace-confined path to a .ncl workflow file (mutually exclusive with `source`)."
                    },
                    "source": {
                        "type": "string",
                        "description": "Inline Nickel (.ncl) workflow source text (mutually exclusive with `path`)."
                    },
                    "granted_authorities": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of currently granted authorities (e.g. [\"shell\", \"http\", \"file\", \"agent\", \"credentials\", \"process/execute\", \"credential:env:API_KEY\"]) to diff against workflow requirements."
                    }
                }
            }
        }
    ])
}

/// Dispatch an MCP `tools/call` request strictly read-only.
pub fn dispatch_tool_call(params: &Value, ctx: &McpServerContext) -> Result<Value, RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::new(RPC_INVALID_PARAMS, "`params.name` must be a string"));
    };
    let empty = Map::new();
    let args = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(RpcError::new(RPC_INVALID_PARAMS, "`params.arguments` must be an object"));
        }
    };

    let (payload, is_error) = match name {
        TOOL_CHECK_WORKFLOW => handle_check_workflow(args, ctx),
        TOOL_LINT_WORKFLOW => handle_lint_workflow(args, ctx),
        TOOL_SIMULATE_BRANCHES => handle_simulate_branches(args, ctx),
        TOOL_EXPLAIN_PLAN => handle_explain_plan(args, ctx),
        TOOL_AUTHORITY_AUDIT => handle_authority_audit(args, ctx),
        other => {
            return Err(RpcError::new(RPC_METHOD_NOT_FOUND, format!("unknown tool: {other}")));
        }
    };

    let text = serde_json::to_string_pretty(&payload)
        .unwrap_or_else(|error| format!("{{\"error\":{{\"code\":\"encode_error\",\"message\":\"{error}\"}}}}"));
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    }))
}

fn handle_check_workflow(args: &Map<String, Value>, ctx: &McpServerContext) -> (Value, bool) {
    if let Err(err) = check_allowed_keys(args, &["path", "source"]) {
        return (structured_error_payload("invalid_arguments", &err), true);
    }
    let input = match parse_workflow_input(args) {
        Ok(input) => input,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let workflow = match confinement::load_workflow_input(&ctx.workspace_root, input) {
        Ok(workflow) => workflow,
        Err(load_err) => {
            let diagnostic = json!({
                "severity": "fatal",
                "code": load_err.code,
                "node_id": Value::Null,
                "port_id": Value::Null,
                "message": load_err.message,
            });
            return (
                json!({
                    "schema": "lattice.check.v1",
                    "valid": false,
                    "workflow_revision": Value::Null,
                    "node_count": 0,
                    "edge_count": 0,
                    "fatal_count": 1,
                    "warning_count": 0,
                    "diagnostics": [diagnostic],
                    "error": load_err,
                }),
                true,
            );
        }
    };

    let report = analysis::check_workflow(&workflow);
    match serde_json::to_value(&report) {
        Ok(value) => (value, false),
        Err(error) => (structured_error_payload("serialization_error", &error.to_string()), true),
    }
}

fn handle_lint_workflow(args: &Map<String, Value>, ctx: &McpServerContext) -> (Value, bool) {
    if let Err(err) = check_allowed_keys(args, &["path", "source", "strict"]) {
        return (structured_error_payload("invalid_arguments", &err), true);
    }
    let input = match parse_workflow_input(args) {
        Ok(input) => input,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let strict = match parse_optional_bool(args, "strict") {
        Ok(value) => value.unwrap_or(false),
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let workflow = match confinement::load_workflow_input(&ctx.workspace_root, input) {
        Ok(workflow) => workflow,
        Err(load_err) => return (load_error_payload(&load_err), true),
    };

    match (ctx.hooks.lint_hook)(&workflow, strict) {
        Ok(value) => (value, false),
        Err(err) => (structured_error_payload("lint_error", &err), true),
    }
}

fn handle_simulate_branches(args: &Map<String, Value>, ctx: &McpServerContext) -> (Value, bool) {
    if let Err(err) = check_allowed_keys(args, &["path", "source", "mode", "fail_node_id", "max_scenarios"]) {
        return (structured_error_payload("invalid_arguments", &err), true);
    }
    let input = match parse_workflow_input(args) {
        Ok(input) => input,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let sim_request = match parse_simulation_request(args) {
        Ok(req) => req,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let workflow = match confinement::load_workflow_input(&ctx.workspace_root, input) {
        Ok(workflow) => workflow,
        Err(load_err) => return (load_error_payload(&load_err), true),
    };

    match (ctx.hooks.sim_hook)(&workflow, &sim_request) {
        Ok(value) => (value, false),
        Err(err) => (structured_error_payload("simulation_error", &err), true),
    }
}

fn handle_explain_plan(args: &Map<String, Value>, ctx: &McpServerContext) -> (Value, bool) {
    if let Err(err) = check_allowed_keys(args, &["path", "source"]) {
        return (structured_error_payload("invalid_arguments", &err), true);
    }
    let input = match parse_workflow_input(args) {
        Ok(input) => input,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let workflow = match confinement::load_workflow_input(&ctx.workspace_root, input) {
        Ok(workflow) => workflow,
        Err(load_err) => return (load_error_payload(&load_err), true),
    };

    match (ctx.hooks.plan_hook)(&workflow) {
        Ok(value) => (value, false),
        Err(err) => (structured_error_payload("plan_error", &err), true),
    }
}

fn handle_authority_audit(args: &Map<String, Value>, ctx: &McpServerContext) -> (Value, bool) {
    if let Err(err) = check_allowed_keys(args, &["path", "source", "granted_authorities"]) {
        return (structured_error_payload("invalid_arguments", &err), true);
    }
    let input = match parse_workflow_input(args) {
        Ok(input) => input,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let granted = match parse_optional_string_array(args, "granted_authorities") {
        Ok(list) => list,
        Err(err) => return (structured_error_payload("invalid_arguments", &err), true),
    };
    let workflow = match confinement::load_workflow_input(&ctx.workspace_root, input) {
        Ok(workflow) => workflow,
        Err(load_err) => return (load_error_payload(&load_err), true),
    };

    let report = analysis::audit_workflow_authorities(&workflow, granted.as_deref());
    match serde_json::to_value(&report) {
        Ok(value) => (value, false),
        Err(error) => (structured_error_payload("serialization_error", &error.to_string()), true),
    }
}

fn check_allowed_keys(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unexpected argument `{key}`"));
        }
    }
    Ok(())
}

fn parse_workflow_input(args: &Map<String, Value>) -> Result<WorkflowSourceInput<'_>, String> {
    let path_val = match args.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) => Some(path.as_str()),
        Some(_) => return Err("`path` must be a string".to_owned()),
    };
    let source_val = match args.get("source") {
        None | Some(Value::Null) => None,
        Some(Value::String(source)) => Some(source.as_str()),
        Some(_) => return Err("`source` must be a string".to_owned()),
    };
    match (path_val, source_val) {
        (Some(_), Some(_)) => Err("provide either `path` or `source`, not both".to_owned()),
        (None, None) => Err("either `path` or `source` must be provided".to_owned()),
        (Some(path), None) => Ok(WorkflowSourceInput::Path(path)),
        (None, Some(source)) => Ok(WorkflowSourceInput::Source(source)),
    }
}

fn parse_optional_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    }
}

fn parse_optional_string_array(args: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, String> {
    let Some(raw) = args.get(key) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(items) = raw.as_array() else {
        return Err(format!("`{key}` must be an array of strings"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(format!("every entry in `{key}` must be a string"));
        };
        out.push(text.to_owned());
    }
    Ok(Some(out))
}

fn parse_simulation_request(args: &Map<String, Value>) -> Result<SimulationRequest, String> {
    let mode_str = match args.get("mode") {
        None | Some(Value::Null) => "all_branches",
        Some(Value::String(value)) => value.as_str(),
        Some(_) => return Err("`mode` must be a string (\"all_branches\" or \"fail_at\")".to_owned()),
    };
    let mode = match mode_str {
        "all_branches" => SimulationModeKind::AllBranches,
        "fail_at" => SimulationModeKind::FailAt,
        other => {
            return Err(format!(
                "invalid `mode` `{other}`; expected \"all_branches\" or \"fail_at\""
            ));
        }
    };

    let fail_node_id = match args.get("fail_node_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()),
        Some(_) => return Err("`fail_node_id` must be a string".to_owned()),
    };

    if mode == SimulationModeKind::FailAt && fail_node_id.as_deref().is_none_or(|id| id.trim().is_empty()) {
        return Err("`fail_node_id` is required when `mode` is \"fail_at\"".to_owned());
    }

    let max_scenarios = match args.get("max_scenarios") {
        None | Some(Value::Null) => DEFAULT_MAX_SIM_SCENARIOS,
        Some(Value::Number(num)) => {
            let parsed = num
                .as_u64()
                .ok_or_else(|| "`max_scenarios` must be a positive integer".to_owned())?;
            if parsed == 0 {
                return Err("`max_scenarios` must be at least 1".to_owned());
            }
            usize::try_from(parsed)
                .unwrap_or(MAX_SIM_SCENARIOS_CAP)
                .min(MAX_SIM_SCENARIOS_CAP)
        }
        Some(_) => return Err("`max_scenarios` must be a positive integer".to_owned()),
    };

    Ok(SimulationRequest {
        mode,
        fail_node_id,
        max_scenarios,
    })
}

fn load_error_payload(error: &WorkflowLoadError) -> Value {
    json!({
        "ok": false,
        "error": error,
    })
}

fn structured_error_payload(code: &str, message: &str) -> Value {
    json!({
        "ok": false,
        "error": {
            "code": code,
            "message": message,
        },
    })
}
