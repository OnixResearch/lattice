//! Read-only JSON-RPC 2.0 Model Context Protocol (`lattice mcp`) stdio server.
//!
//! Transport: line-delimited JSON-RPC 2.0 on stdin/stdout (one request per line,
//! one response per line). Request lines are strictly capped at
//! [`MAX_MCP_LINE_BYTES`] and batches are rejected. Every tool is strictly
//! read-only: the server never writes files and never executes workflow nodes.

mod analysis;
mod confinement;
mod tools;

use std::io::BufRead;
use std::io::ErrorKind;
use std::io::Write;
use std::path::PathBuf;

use serde_json::Value;
use serde_json::json;

pub use analysis::AuthorityAuditReport;
pub use analysis::DEFAULT_MAX_SIM_SCENARIOS;
pub use analysis::MAX_SIM_SCENARIOS_CAP;
pub use analysis::McpAnalysisHooks;
pub use analysis::NodeAuthoritySummary;
pub use analysis::SimulationModeKind;
pub use analysis::SimulationRequest;
pub use analysis::StandaloneGrantSummary;
pub use analysis::StructuredDiagnostic;
pub use analysis::WorkflowCheckReport;
pub use analysis::audit_workflow_authorities;
pub use analysis::check_workflow;
pub use analysis::default_lint_hook;
pub use analysis::default_plan_hook;
pub use analysis::default_sim_hook;
pub use confinement::MAX_WORKFLOW_FILE_BYTES;
pub use confinement::MAX_WORKFLOW_SOURCE_BYTES;
pub use confinement::WorkflowLoadError;
pub use confinement::WorkflowSourceInput;
pub use confinement::confine_path_to_root;
pub use tools::RPC_INVALID_PARAMS;
pub use tools::RPC_METHOD_NOT_FOUND;
pub use tools::TOOL_AUTHORITY_AUDIT;
pub use tools::TOOL_CHECK_WORKFLOW;
pub use tools::TOOL_EXPLAIN_PLAN;
pub use tools::TOOL_LINT_WORKFLOW;
pub use tools::TOOL_SIMULATE_BRANCHES;
pub use tools::tool_definitions;

use tools::RpcError;

/// MCP protocol version advertised during `initialize`.
pub const PROTOCOL_VERSION: &str = "2024-11-05";
/// Maximum accepted JSON-RPC request line size in bytes (1 MiB), excluding newline.
pub const MAX_MCP_LINE_BYTES: usize = 1_048_576;
/// JSON-RPC 2.0 parse error code (`-32700`).
pub const RPC_PARSE_ERROR: i64 = -32700;
/// JSON-RPC 2.0 invalid request code (`-32600`).
pub const RPC_INVALID_REQUEST: i64 = -32600;
/// JSON-RPC 2.0 internal error code (`-32603`).
pub const RPC_INTERNAL_ERROR: i64 = -32603;

const SERVER_NAME: &str = "lattice";
const JSONRPC_VERSION: &str = "2.0";

/// Immutable, strictly read-only configuration for a `lattice mcp` session.
#[derive(Debug, Clone)]
pub struct McpServerContext {
    pub workspace_root: PathBuf,
    pub hooks: McpAnalysisHooks,
}

impl McpServerContext {
    /// Construct a context confined to `workspace_root` using default analysis hooks.
    #[must_use]
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            hooks: McpAnalysisHooks::default(),
        }
    }

    /// Construct a context confined to `workspace_root` with custom pluggable hooks.
    #[must_use]
    pub fn with_hooks(workspace_root: impl Into<PathBuf>, hooks: McpAnalysisHooks) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            hooks,
        }
    }
}

/// Dispatch one line-delimited JSON-RPC 2.0 MCP message strictly read-only.
///
/// Returns `None` for blank lines and JSON-RPC notifications (such as
/// `notifications/initialized`). Oversized or malformed lines return clean
/// JSON-RPC error envelopes without panicking.
#[must_use]
pub fn handle_json_rpc_line(line: &str, ctx: &McpServerContext) -> Option<Value> {
    if line.len() > MAX_MCP_LINE_BYTES {
        return Some(oversized_error_value());
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let request = match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => value,
        Err(error) => {
            return Some(error_envelope(
                Value::Null,
                &RpcError::new(RPC_PARSE_ERROR, format!("parse error: {error}")),
            ));
        }
    };
    handle_json_rpc_value(&request, ctx)
}

/// Run the read-only JSON-RPC 2.0 MCP server over standard input and output until EOF.
pub fn run_mcp_stdio(ctx: &McpServerContext) -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    run_mcp_io(&mut stdin.lock(), &mut stdout.lock(), ctx)
}

/// Run the read-only JSON-RPC 2.0 MCP server over any `BufRead` / `Write` pair.
///
/// Enforces [`MAX_MCP_LINE_BYTES`] while reading so oversized frames are cleanly
/// rejected and drained without crashing or exhausting memory.
pub fn run_mcp_io(reader: &mut impl BufRead, writer: &mut impl Write, ctx: &McpServerContext) -> Result<(), String> {
    let mut line_buf = Vec::new();
    loop {
        line_buf.clear();
        let response = match read_bounded_line(reader, &mut line_buf)? {
            LineReadStatus::Eof => return Ok(()),
            LineReadStatus::Oversized => Some(oversized_error_value()),
            LineReadStatus::Line => match std::str::from_utf8(&line_buf) {
                Ok(text) => handle_json_rpc_line(text, ctx),
                Err(error) => Some(error_envelope(
                    Value::Null,
                    &RpcError::new(RPC_PARSE_ERROR, format!("parse error: request line is not valid UTF-8: {error}")),
                )),
            },
        };

        if let Some(payload) = response {
            let encoded = encode_json_line(&payload);
            writer
                .write_all(encoded.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .and_then(|()| writer.flush())
                .map_err(|error| format!("failed to write MCP response: {error}"))?;
        }
    }
}

fn handle_json_rpc_value(request: &Value, ctx: &McpServerContext) -> Option<Value> {
    let Some(object) = request.as_object() else {
        return Some(error_envelope(
            Value::Null,
            &RpcError::new(
                RPC_INVALID_REQUEST,
                "request must be a JSON object (batches are not supported)",
            ),
        ));
    };

    let raw_id = object.get("id").cloned();
    let safe_error_id = raw_id
        .as_ref()
        .filter(|value| is_valid_rpc_id(value))
        .cloned()
        .unwrap_or(Value::Null);

    if object.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return Some(error_envelope(
            safe_error_id,
            &RpcError::new(RPC_INVALID_REQUEST, "`jsonrpc` must be \"2.0\""),
        ));
    }

    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(error_envelope(
            safe_error_id,
            &RpcError::new(RPC_INVALID_REQUEST, "`method` must be a string"),
        ));
    };

    if let Some(candidate_id) = &raw_id
        && !is_valid_rpc_id(candidate_id)
    {
        return Some(error_envelope(
            Value::Null,
            &RpcError::new(RPC_INVALID_REQUEST, "`id` must be a string, number, or null"),
        ));
    }

    // JSON-RPC 2.0 notifications omit `id` and receive no response.
    let id = raw_id?;
    let params = object.get("params").unwrap_or(&Value::Null);

    let outcome = dispatch_method(method, params, ctx);
    Some(match outcome {
        Ok(result) => json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "result": result,
        }),
        Err(error) => error_envelope(id, &error),
    })
}

fn dispatch_method(method: &str, params: &Value, ctx: &McpServerContext) -> Result<Value, RpcError> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": {},
            },
            "serverInfo": {
                "name": SERVER_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
        })),
        "notifications/initialized" | "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": tools::tool_definitions(),
        })),
        "tools/call" => tools::dispatch_tool_call(params, ctx),
        other => Err(RpcError::new(RPC_METHOD_NOT_FOUND, format!("method not found: {other}"))),
    }
}

fn is_valid_rpc_id(id: &Value) -> bool {
    matches!(id, Value::Null | Value::String(_) | Value::Number(_))
}

fn error_envelope(id: Value, error: &RpcError) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "error": {
            "code": error.code,
            "message": error.message,
        },
    })
}

fn oversized_error_value() -> Value {
    error_envelope(
        Value::Null,
        &RpcError::new(
            RPC_INVALID_REQUEST,
            format!("request line exceeds {MAX_MCP_LINE_BYTES} bytes"),
        ),
    )
}

fn encode_json_line(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|error| {
        let safe_msg = error.to_string().replace(['"', '\\'], "'");
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{RPC_INTERNAL_ERROR},\"message\":\"failed to encode response: {safe_msg}\"}}}}"
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineReadStatus {
    Eof,
    Line,
    Oversized,
}

fn read_bounded_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<LineReadStatus, String> {
    let mut oversized = false;
    let mut saw_any_bytes = false;

    loop {
        let available = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("failed to read MCP request: {error}")),
        };
        if available.is_empty() {
            return Ok(match (saw_any_bytes, oversized) {
                (false, _) => LineReadStatus::Eof,
                (true, true) => LineReadStatus::Oversized,
                (true, false) => LineReadStatus::Line,
            });
        }
        saw_any_bytes = true;

        let newline_pos = available.iter().position(|&byte| byte == b'\n');
        let slice = &available[..newline_pos.unwrap_or(available.len())];

        if !oversized {
            if buf.len().saturating_add(slice.len()) > MAX_MCP_LINE_BYTES {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(slice);
            }
        }

        let consumed = newline_pos.map_or(available.len(), |pos| pos.saturating_add(1));
        reader.consume(consumed);

        if newline_pos.is_some() {
            return Ok(if oversized {
                LineReadStatus::Oversized
            } else {
                LineReadStatus::Line
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;
    use std::path::Path;

    use serde_json::Value;
    use serde_json::json;

    use super::*;

    #[test]
    fn confine_path_rejects_traversal_and_outside_absolute() {
        let root = tempfile::tempdir().expect("temp workspace root");
        let inside = root.path().join("ok.ncl");
        std::fs::write(&inside, "{}").expect("write fixture");

        let resolved = confine_path_to_root(root.path(), Path::new("ok.ncl")).expect("inside file allowed");
        assert_eq!(resolved, std::fs::canonicalize(&inside).expect("canonical inside"));

        let err_parent = confine_path_to_root(root.path(), Path::new("../../etc/passwd"))
            .expect_err("parent traversal rejected");
        assert!(err_parent.contains("path escape rejected"), "got: {err_parent}");

        let err_abs = confine_path_to_root(root.path(), Path::new("/etc/passwd"))
            .expect_err("outside absolute rejected");
        assert!(err_abs.contains("path escape rejected"), "got: {err_abs}");
    }

    #[cfg(unix)]
    #[test]
    fn confine_path_rejects_escaping_symlink() {
        let root = tempfile::tempdir().expect("temp workspace root");
        let outside = tempfile::tempdir().expect("temp outside dir");
        let secret = outside.path().join("outside.ncl");
        std::fs::write(&secret, "{}").expect("write outside file");
        let link = root.path().join("escape.ncl");
        std::os::unix::fs::symlink(&secret, &link).expect("create symlink");

        let err = confine_path_to_root(root.path(), Path::new("escape.ncl"))
            .expect_err("escaping symlink must be rejected");
        assert!(err.contains("path escape rejected"), "got: {err}");
    }

    #[test]
    fn notification_returns_none_and_oversized_recovers() {
        let root = tempfile::tempdir().expect("temp workspace root");
        let ctx = McpServerContext::new(root.path());

        let notif = handle_json_rpc_line(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &ctx,
        );
        assert!(notif.is_none());

        let oversized = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"pad\":\"{}\"}}",
            "a".repeat(MAX_MCP_LINE_BYTES + 32)
        );
        let stream = format!("{oversized}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}}\n");
        let mut reader = BufReader::new(stream.as_bytes());
        let mut out = Vec::new();
        run_mcp_io(&mut reader, &mut out, &ctx).expect("io loop recovers from oversized line");

        let rendered = String::from_utf8(out).expect("utf8 output");
        let lines: Vec<Value> = rendered
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid json line"))
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["error"]["code"], json!(RPC_INVALID_REQUEST));
        assert_eq!(lines[1]["id"], json!(2));
        assert_eq!(lines[1]["result"], json!({}));
    }

    #[test]
    fn custom_pluggable_hooks_are_invoked() {
        let root = tempfile::tempdir().expect("temp workspace root");
        let hooks = McpAnalysisHooks {
            lint_hook: |_wf, strict| Ok(json!({ "custom_lint": true, "strict": strict })),
            sim_hook: |_wf, req| Ok(json!({ "custom_sim": true, "mode": req.mode })),
            plan_hook: |_wf| Ok(json!({ "custom_plan": true })),
        };
        let ctx = McpServerContext::with_hooks(root.path(), hooks);
        let sample = std::fs::read_to_string("examples/workflows/log-triage.ncl").expect("read example");

        let lint_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": TOOL_LINT_WORKFLOW,
                "arguments": { "source": sample, "strict": true }
            }
        });
        let resp = handle_json_rpc_line(&lint_req.to_string(), &ctx).expect("response");
        assert_eq!(resp["result"]["isError"], json!(false));
        let text = resp["result"]["content"][0]["text"].as_str().expect("text");
        let parsed: Value = serde_json::from_str(text).expect("json");
        assert_eq!(parsed["custom_lint"], json!(true));
        assert_eq!(parsed["strict"], json!(true));
    }
}
