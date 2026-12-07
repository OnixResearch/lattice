//! Pure redaction-safe formatting for live headless node progress streaming.

use std::collections::HashMap;

use serde::Serialize;

use crate::engine::executor::NodeProgress;
use crate::engine::executor::NodeStatus;
use crate::engine::workflow::Workflow;

const UNKNOWN_NODE_LABEL: &str = "unknown";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFormat {
    Text,
    Jsonl,
}

#[derive(Debug, Serialize)]
struct JsonlEvent<'a> {
    event: &'static str,
    node_id: u64,
    label: &'a str,
    status: &'static str,
    cached: bool,
    duration_ms: Option<u64>,
    ts_ms: u64,
}

#[must_use]
pub fn node_labels(workflow: &Workflow) -> HashMap<u64, String> {
    workflow.graph.nodes().map(|node| (node.id.0, node.label.clone())).collect()
}

#[must_use]
pub fn format_line(format: StreamFormat, event: &NodeProgress, labels: &HashMap<u64, String>, ts_ms: u64) -> String {
    match event {
        NodeProgress::Started { node_id } => {
            let label = labels.get(&node_id.0).map_or(UNKNOWN_NODE_LABEL, String::as_str);
            match format {
                StreamFormat::Text => format!("[lattice] node {} ({label}) started", node_id.0),
                StreamFormat::Jsonl => render_jsonl(JsonlEvent {
                    event: "node_started",
                    node_id: node_id.0,
                    label,
                    status: "running",
                    cached: false,
                    duration_ms: None,
                    ts_ms,
                }),
            }
        }
        NodeProgress::Finished {
            node_id,
            duration_millis,
            result,
        } => {
            let label = labels.get(&node_id.0).map_or(UNKNOWN_NODE_LABEL, String::as_str);
            let (status, cached) = finished_status_metadata(&result.status);
            match format {
                StreamFormat::Text => {
                    let duration = duration_millis.unwrap_or(0);
                    format!("[lattice] node {} ({label}) {status} ({duration}ms)", node_id.0)
                }
                StreamFormat::Jsonl => render_jsonl(JsonlEvent {
                    event: "node_finished",
                    node_id: node_id.0,
                    label,
                    status,
                    cached,
                    duration_ms: *duration_millis,
                    ts_ms,
                }),
            }
        }
    }
}

const fn finished_status_metadata(status: &NodeStatus) -> (&'static str, bool) {
    match status {
        NodeStatus::Completed { cached: false, .. } => ("completed", false),
        NodeStatus::Completed { cached: true, .. } => ("cached", true),
        NodeStatus::Failed { .. } => ("failed", false),
        NodeStatus::Skipped => ("skipped", false),
        NodeStatus::Pending => ("pending", false),
        NodeStatus::Running => ("running", false),
    }
}

fn render_jsonl(payload: JsonlEvent<'_>) -> String {
    match serde_json::to_string(&payload) {
        Ok(line) => line,
        Err(_) => format!(
            "{{\"event\":\"{}\",\"node_id\":{},\"label\":\"\",\"status\":\"{}\",\"cached\":{},\"duration_ms\":null,\"ts_ms\":{}}}",
            payload.event, payload.node_id, payload.status, payload.cached, payload.ts_ms
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::engine::executor::StepResult;
    use crate::engine::value::ContentHash;
    use crate::engine::value::Value;
    use crate::engine::workflow::NodeId;
    use crate::engine::workflow::PortId;

    fn sample_step(node_id: NodeId, status: NodeStatus) -> StepResult {
        StepResult {
            node_id,
            status,
            input_hash: ContentHash::from_bytes(b"sample"),
        }
    }

    #[test]
    fn formats_text_and_jsonl_events_without_leaking_node_payloads() {
        let node_id = NodeId(7);
        let labels = HashMap::from([(7, "train-step".to_string())]);
        let started = NodeProgress::Started { node_id };
        assert_eq!(
            format_line(StreamFormat::Text, &started, &labels, 1_700_000_000_000),
            "[lattice] node 7 (train-step) started"
        );

        let started_json: serde_json::Value =
            serde_json::from_str(&format_line(StreamFormat::Jsonl, &started, &labels, 1_700_000_000_000))
                .expect("started jsonl parses");
        assert_eq!(
            started_json,
            serde_json::json!({
                "event": "node_started",
                "node_id": 7,
                "label": "train-step",
                "status": "running",
                "cached": false,
                "duration_ms": null,
                "ts_ms": 1_700_000_000_000_u64,
            })
        );

        let completed = NodeProgress::Finished {
            node_id,
            duration_millis: Some(42),
            result: sample_step(node_id, NodeStatus::Completed {
                outputs: HashMap::from([(PortId(1), Value::from_string("SECRET_STDOUT_TOKEN".to_string()))]),
                cached: false,
            }),
        };
        let completed_text = format_line(StreamFormat::Text, &completed, &labels, 1_700_000_000_042);
        assert_eq!(completed_text, "[lattice] node 7 (train-step) completed (42ms)");
        assert!(!completed_text.contains("SECRET_STDOUT_TOKEN"));

        let completed_jsonl = format_line(StreamFormat::Jsonl, &completed, &labels, 1_700_000_000_042);
        assert!(!completed_jsonl.contains("SECRET_STDOUT_TOKEN"));
        let completed_json: serde_json::Value = serde_json::from_str(&completed_jsonl).expect("completed jsonl parses");
        assert_eq!(completed_json["event"], "node_finished");
        assert_eq!(completed_json["status"], "completed");
        assert_eq!(completed_json["cached"], false);
        assert_eq!(completed_json["duration_ms"], 42);

        let cached = NodeProgress::Finished {
            node_id,
            duration_millis: None,
            result: sample_step(node_id, NodeStatus::Completed {
                outputs: HashMap::new(),
                cached: true,
            }),
        };
        assert_eq!(format_line(StreamFormat::Text, &cached, &labels, 10), "[lattice] node 7 (train-step) cached (0ms)");
        let cached_json: serde_json::Value =
            serde_json::from_str(&format_line(StreamFormat::Jsonl, &cached, &labels, 10)).expect("cached jsonl parses");
        assert_eq!(cached_json["status"], "cached");
        assert_eq!(cached_json["cached"], true);
        assert_eq!(cached_json["duration_ms"], serde_json::Value::Null);

        let failed = NodeProgress::Finished {
            node_id,
            duration_millis: Some(9),
            result: sample_step(node_id, NodeStatus::Failed {
                error: "SECRET_ERR_PAYLOAD".to_string(),
            }),
        };
        let failed_text = format_line(StreamFormat::Text, &failed, &labels, 20);
        let failed_jsonl = format_line(StreamFormat::Jsonl, &failed, &labels, 20);
        assert_eq!(failed_text, "[lattice] node 7 (train-step) failed (9ms)");
        assert!(!failed_text.contains("SECRET_ERR_PAYLOAD"));
        assert!(!failed_jsonl.contains("SECRET_ERR_PAYLOAD"));

        let skipped = NodeProgress::Finished {
            node_id: NodeId(99),
            duration_millis: None,
            result: sample_step(NodeId(99), NodeStatus::Skipped),
        };
        assert_eq!(format_line(StreamFormat::Text, &skipped, &labels, 30), "[lattice] node 99 (unknown) skipped (0ms)");
    }
}
