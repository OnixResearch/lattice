//! Strictly read-only workspace path confinement and Nickel workflow loading.
//!
//! Never writes to disk, never executes workflow nodes, and rejects path
//! traversal (`..`), absolute escapes, and symlinks resolving outside the
//! configured workspace root.

use std::collections::BTreeMap;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;

use crate::engine::workflow::Workflow;
use crate::nickel;
use crate::workflow_format;

/// Maximum `.ncl` workflow file size read from disk (5 MiB, matching `CAPTURED_LIMITS`).
pub const MAX_WORKFLOW_FILE_BYTES: u64 = 5_242_880;
/// Maximum inline Nickel source length accepted per MCP tool call (1 MiB).
pub const MAX_WORKFLOW_SOURCE_BYTES: usize = 1_048_576;

/// How a caller supplied a workflow to an MCP analysis tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowSourceInput<'a> {
    Path(&'a str),
    Source(&'a str),
}

/// Structured, secret-safe error emitted when loading or parsing a workflow fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowLoadError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl WorkflowLoadError {
    #[must_use]
    pub fn simple(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            line: None,
            column: None,
            contract: None,
            field: None,
        }
    }

    #[must_use]
    pub fn from_safe_nickel_error(error: &nickel::SafeError) -> Self {
        let code = match error.failure() {
            nickel::SafeFailure::InvalidRequest => "nickel_invalid_request",
            nickel::SafeFailure::FileAccess => "nickel_file_access_error",
            nickel::SafeFailure::Evaluation => "nickel_evaluation_error",
            nickel::SafeFailure::ContractViolation => "nickel_contract_violation",
            nickel::SafeFailure::TargetDecode => "nickel_decode_error",
            nickel::SafeFailure::Serialization => "nickel_serialization_error",
        };
        Self {
            code: code.to_owned(),
            message: error.to_string(),
            line: error.line(),
            column: error.column(),
            contract: error.contract().map(str::to_owned),
            field: error.field().map(str::to_owned),
        }
    }
}

/// Confine a relative or absolute path strictly within `root`.
///
/// Rejects empty paths, NUL bytes, `..` traversal components, absolute paths
/// outside `root`, and symlinks whose canonical target escapes `root`.
pub fn confine_path_to_root(root: &Path, rel_or_abs: &Path) -> Result<PathBuf, String> {
    if rel_or_abs.as_os_str().is_empty() {
        return Err("workflow path must not be empty".to_owned());
    }
    if rel_or_abs.to_string_lossy().contains('\0') {
        return Err("workflow path must not contain NUL bytes".to_owned());
    }

    let canonical_root =
        std::fs::canonicalize(root).map_err(|_| "workspace root does not exist or is not accessible".to_owned())?;
    let root_meta =
        std::fs::metadata(&canonical_root).map_err(|_| "workspace root metadata could not be read".to_owned())?;
    if !root_meta.is_dir() {
        return Err("workspace root must be a directory".to_owned());
    }

    for component in rel_or_abs.components() {
        match component {
            Component::ParentDir => {
                return Err("path escape rejected: parent directory traversal ('..') is not allowed".to_owned());
            }
            Component::Prefix(_) | Component::RootDir | Component::CurDir | Component::Normal(_) => {}
        }
    }

    let candidate = if rel_or_abs.is_absolute() {
        if !rel_or_abs.starts_with(root) && !rel_or_abs.starts_with(&canonical_root) {
            return Err("path escape rejected: absolute path is outside workspace root".to_owned());
        }
        rel_or_abs.to_path_buf()
    } else {
        canonical_root.join(rel_or_abs)
    };

    let canonical_target = std::fs::canonicalize(&candidate)
        .map_err(|_| "workflow path could not be resolved inside workspace root".to_owned())?;

    if !canonical_target.starts_with(&canonical_root) {
        return Err("path escape rejected: resolved path escapes workspace root".to_owned());
    }

    Ok(canonical_target)
}

/// Load a workflow strictly read-only from either a workspace-confined file path
/// or an inline Nickel `.ncl` source string.
pub fn load_workflow_input(root: &Path, input: WorkflowSourceInput<'_>) -> Result<Workflow, WorkflowLoadError> {
    match input {
        WorkflowSourceInput::Path(path_str) => load_workflow_from_confined_path(root, Path::new(path_str)),
        WorkflowSourceInput::Source(source) => load_workflow_from_inline_source(source),
    }
}

fn load_workflow_from_confined_path(root: &Path, rel_or_abs: &Path) -> Result<Workflow, WorkflowLoadError> {
    let confined = confine_path_to_root(root, rel_or_abs).map_err(|message| {
        let code = if message.starts_with("path escape rejected") {
            "path_escape"
        } else {
            "invalid_path"
        };
        WorkflowLoadError::simple(code, message)
    })?;

    let metadata = std::fs::metadata(&confined)
        .map_err(|_| WorkflowLoadError::simple("file_read_error", "workflow file metadata could not be read"))?;
    if !metadata.is_file() {
        return Err(WorkflowLoadError::simple("invalid_path", "workflow path must point to a regular file"));
    }
    if metadata.len() > MAX_WORKFLOW_FILE_BYTES {
        return Err(WorkflowLoadError::simple(
            "file_too_large",
            format!("workflow file exceeds {MAX_WORKFLOW_FILE_BYTES}-byte read limit"),
        ));
    }

    let evaluated =
        nickel::evaluate_file(&confined).map_err(|error| WorkflowLoadError::from_safe_nickel_error(&error))?;
    let portable = workflow_format::prepare_portable_workflow_from_value(evaluated)
        .map_err(|error| WorkflowLoadError::simple("workflow_decode_error", error.to_string()))?;

    confine_agent_prompt_paths(root, &confined, &portable)?;

    workflow_format::admit_portable_workflow_from_file(&confined, portable)
        .map_err(|error| WorkflowLoadError::simple("workflow_import_error", error.to_string()))
}

fn confine_agent_prompt_paths(
    workspace_root: &Path,
    confined_workflow_path: &Path,
    portable: &workflow_format::PortableWorkflow,
) -> Result<(), WorkflowLoadError> {
    let workflow_dir = confined_workflow_path
        .parent()
        .ok_or_else(|| WorkflowLoadError::simple("invalid_path", "confined workflow path has no parent directory"))?;

    for config in &portable.configs {
        if config.kind != "agent" {
            continue;
        }
        for prompt_file in &config.agent_prompt_file {
            let prompt_path = Path::new(prompt_file);
            let candidate = if prompt_path.is_absolute() {
                prompt_path.to_path_buf()
            } else {
                workflow_dir.join(prompt_path)
            };
            confine_path_to_root(workspace_root, &candidate)
                .and_then(|_| confine_path_to_root(workflow_dir, prompt_path))
                .map_err(|message| {
                    let code = if message.starts_with("path escape rejected") {
                        "path_escape"
                    } else {
                        "invalid_path"
                    };
                    WorkflowLoadError::simple(
                        code,
                        format!("node {} agent prompt `{prompt_file}`: {message}", config.node_id),
                    )
                })?;
        }
    }

    Ok(())
}

fn load_workflow_from_inline_source(source: &str) -> Result<Workflow, WorkflowLoadError> {
    if source.trim().is_empty() {
        return Err(WorkflowLoadError::simple("empty_source", "inline Nickel workflow `source` must not be empty"));
    }
    if source.len() > MAX_WORKFLOW_SOURCE_BYTES {
        return Err(WorkflowLoadError::simple(
            "source_too_large",
            format!("inline Nickel workflow `source` exceeds {MAX_WORKFLOW_SOURCE_BYTES}-byte limit"),
        ));
    }

    let evaluated =
        nickel::evaluate_source(source).map_err(|error| WorkflowLoadError::from_safe_nickel_error(&error))?;
    let empty_assets = BTreeMap::new();
    workflow_format::from_nickel_value(evaluated, &empty_assets)
        .map_err(|error| WorkflowLoadError::simple("workflow_decode_error", error.to_string()))
}
