//! Imperative shell loader for Nickel workflow files and Markdown agent prompt assets.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use super::choregraph;
use super::export::workflow_to_portable;
use super::import::admit_portable_workflow_shape;
use super::import::portable_to_runtime_admitted;
use super::import::reject_relative_operation_pack_paths;
use super::import::resolve_portable_operation_pack_paths;
use super::nodes::invalid_agent_prompt_source;
use super::types::MARKDOWN_EXTENSION;
use super::types::MAX_MARKDOWN_AGENT_PROMPT_BYTES;
use super::types::MAX_OPTIONAL_AGENT_VALUES;
use super::types::PortableNodeConfig;
use super::types::PortableWorkflow;
use super::types::WorkflowFormatError;
use crate::config;
use crate::engine::workflow::Workflow;

// r[impl n8nclone.workflow_format.nickel.import]
// r[impl n8nclone.workflow_format.markdown_agent_prompts]
// r[impl lattice.choregraph_adoption.lowering]
pub fn load_workflow_nickel_file(path: &Path) -> Result<Workflow, WorkflowFormatError> {
    // Keep ordinary file-context import semantics. Capturing this bounded snapshot
    // is not a receipt for the evaluator's ambient import closure.
    let captured = crate::authoring::shell::capture_file(path, crate::authoring::ProgramKind::Workflow).ok();
    let json = config::load_nickel_as_json(path).map_err(WorkflowFormatError::Nickel)?;
    let evaluated_output = crate::authoring::identity("lattice.author-evaluation-json.v1", &json)
        .map_err(|message| WorkflowFormatError::Nickel(message.into()))?;
    let portable = serde_json::from_value(json).map_err(|error| WorkflowFormatError::Json(error.to_string()))?;
    let mut portable = admit_portable_workflow_shape(portable)?;
    resolve_portable_operation_pack_paths(path, &mut portable)?;
    let resolved_agent_prompts = load_markdown_agent_prompts(path, &portable)?;
    let captured = captured.and_then(|program| capture_prompt_assets(program, &portable, &resolved_agent_prompts));
    let mut workflow = portable_to_runtime_admitted(portable, &resolved_agent_prompts)?;
    admit_imported(&mut workflow)?;
    workflow.authoring = captured
        .filter(|program| program.validate().is_ok())
        .map(|program| retained_source_snapshot(program, &workflow, evaluated_output))
        .transpose()?;
    Ok(workflow)
}

fn capture_prompt_assets(
    mut program: crate::authoring::CapturedProgram,
    portable: &PortableWorkflow,
    prompts: &HashMap<u64, String>,
) -> Option<crate::authoring::CapturedProgram> {
    for config in &portable.configs {
        let Some(path) = config.agent_prompt_file.first() else {
            continue;
        };
        let Some(prompt) = prompts.get(&config.node_id) else {
            continue;
        };
        if program.files.get(path).is_some_and(|bytes| bytes.as_slice() != prompt.as_bytes()) {
            return None;
        }
        program.files.insert(path.clone(), prompt.as_bytes().to_vec());
    }
    Some(program)
}

fn retained_source_snapshot(
    program: crate::authoring::CapturedProgram,
    workflow: &Workflow,
    evaluated_output: crate::authoring::ContentIdentity,
) -> Result<crate::authoring::SourceAssociation, WorkflowFormatError> {
    debug_assert!(workflow.authoring.is_none(), "source capture attaches only to a newly materialized import");
    debug_assert!(workflow.catalog_revision.is_none(), "source capture cannot overwrite an admitted catalog revision");
    Ok(crate::authoring::SourceAssociation {
        source_revision: program.identity().map_err(|message| WorkflowFormatError::Nickel(message.into()))?,
        program: std::sync::Arc::new(program),
        compiler: crate::authoring::CompilerIdentity::current()
            .map_err(|message| WorkflowFormatError::Nickel(message.into()))?,
        evaluated_output,
        expanded_artifact: crate::authoring::expanded_identity(workflow)
            .map_err(|message| WorkflowFormatError::Nickel(message.into()))?,
        state: crate::authoring::AssociationState::RetainedEntrySnapshot,
        observation: None,
        construction: None,
    })
}

/// Decode an already evaluated workflow and resolve prompt files from captured bundle assets.
pub fn from_nickel_value(
    value: serde_json::Value,
    assets: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<Workflow, WorkflowFormatError> {
    let portable: PortableWorkflow =
        serde_json::from_value(value).map_err(|error| WorkflowFormatError::Json(error.to_string()))?;
    let portable = admit_portable_workflow_shape(portable)?;
    reject_relative_operation_pack_paths(&portable)?;
    let resolved_agent_prompts = captured_markdown_agent_prompts(&portable, assets)?;
    let mut workflow = portable_to_runtime_admitted(portable, &resolved_agent_prompts)?;
    admit_imported(&mut workflow)?;
    Ok(workflow)
}

pub(super) fn admit_imported(workflow: &mut Workflow) -> Result<(), WorkflowFormatError> {
    if workflow.construction_profile {
        // Flat interchange may omit executable claims; an explicit binding must still
        // match the selected immutable runtime during materialized admission.
        if workflow.construction_runtime.is_none() {
            workflow.construction_runtime = Some(
                crate::authoring::construction::selected_runtime()
                    .map_err(|message| WorkflowFormatError::Nickel(message.into()))?,
            );
        }
        crate::authoring::construction::admit_materialized(workflow)
            .map_err(|message| WorkflowFormatError::Nickel(message.into()))?;
    } else {
        if !workflow.control_dependencies.is_empty() {
            return Err(WorkflowFormatError::ChoregraphLoweringContract);
        }
        choregraph::lower_portable(&workflow_to_portable(workflow))?;
    }
    Ok(())
}

fn captured_markdown_agent_prompts(
    portable: &PortableWorkflow,
    assets: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<HashMap<u64, String>, WorkflowFormatError> {
    let mut prompts = HashMap::with_capacity(portable.configs.len());
    for config in &portable.configs {
        if config.kind != "agent" {
            continue;
        }
        let Some(prompt_file) = prompt_file_for_loading(config)? else {
            continue;
        };
        let relative_path = validate_markdown_prompt_path(config.node_id, prompt_file)?;
        let asset_key = relative_path.to_string_lossy();
        let bytes = assets.get(asset_key.as_ref()).ok_or_else(|| {
            agent_prompt_file_error(config.node_id, prompt_file, "declared prompt asset is missing".to_string())
        })?;
        if bytes.len() > MAX_MARKDOWN_AGENT_PROMPT_BYTES {
            return Err(agent_prompt_file_error(
                config.node_id,
                prompt_file,
                format!("file exceeds the {MAX_MARKDOWN_AGENT_PROMPT_BYTES}-byte limit"),
            ));
        }
        let prompt = std::str::from_utf8(bytes)
            .map_err(|_| agent_prompt_file_error(config.node_id, prompt_file, "file is not valid UTF-8".to_string()))?;
        if prompt.trim().is_empty() {
            return Err(agent_prompt_file_error(config.node_id, prompt_file, "file is empty".to_string()));
        }
        prompts.insert(config.node_id, prompt.to_string());
    }
    debug_assert!(prompts.len() <= portable.configs.len());
    Ok(prompts)
}

pub(super) fn workflow_root_dir(workflow_path: &Path) -> &Path {
    match workflow_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

pub(super) fn load_markdown_agent_prompts(
    workflow_path: &Path,
    portable: &PortableWorkflow,
) -> Result<HashMap<u64, String>, WorkflowFormatError> {
    let workflow_root = workflow_root_dir(workflow_path);
    let mut prompts = HashMap::with_capacity(portable.configs.len());

    for config in &portable.configs {
        if config.kind != "agent" {
            continue;
        }
        let Some(prompt_file) = prompt_file_for_loading(config)? else {
            continue;
        };
        let relative_path = validate_markdown_prompt_path(config.node_id, prompt_file)?;
        let prompt = read_markdown_agent_prompt(config.node_id, prompt_file, workflow_root, &relative_path)?;
        prompts.insert(config.node_id, prompt);
    }
    debug_assert!(prompts.len() <= portable.configs.len());
    debug_assert!(
        prompts
            .keys()
            .all(|node_id| portable.configs.iter().any(|config| config.node_id == *node_id && config.kind == "agent"))
    );
    Ok(prompts)
}

fn prompt_file_for_loading(config: &PortableNodeConfig) -> Result<Option<&str>, WorkflowFormatError> {
    if config.agent_prompt_file.len() > MAX_OPTIONAL_AGENT_VALUES {
        return Err(invalid_agent_prompt_source(
            config.node_id,
            format!("{} prompt files declared; expected zero or one", config.agent_prompt_file.len()),
        ));
    }
    let Some(prompt_file) = config.agent_prompt_file.first() else {
        return Ok(None);
    };
    if !config.agent_prompt.trim().is_empty() {
        return Err(invalid_agent_prompt_source(
            config.node_id,
            "inline prompt and prompt file are both declared".to_string(),
        ));
    }
    Ok(Some(prompt_file.as_str()))
}

fn validate_markdown_prompt_path(node_id: u64, prompt_file: &str) -> Result<PathBuf, WorkflowFormatError> {
    if prompt_file.trim().is_empty() {
        return Err(invalid_agent_prompt_source(node_id, "prompt file path is empty".to_string()));
    }
    let path = Path::new(prompt_file);
    if path.is_absolute() {
        return Err(invalid_agent_prompt_source(
            node_id,
            "prompt file path must be relative to the workflow root".to_string(),
        ));
    }
    if path.extension().and_then(|extension| extension.to_str()) != Some(MARKDOWN_EXTENSION) {
        return Err(invalid_agent_prompt_source(node_id, "prompt file must use the .md extension".to_string()));
    }
    if path.components().any(|component| !matches!(component, std::path::Component::Normal(_))) {
        return Err(invalid_agent_prompt_source(
            node_id,
            "prompt file path must not contain traversal or platform root components".to_string(),
        ));
    }
    debug_assert!(!path.is_absolute());
    debug_assert!(path.components().all(|component| matches!(component, std::path::Component::Normal(_))));
    Ok(path.to_path_buf())
}

// r[impl n8nclone.workflow_format.markdown_agent_prompts.capability_read]
fn read_markdown_agent_prompt(
    node_id: u64,
    prompt_file: &str,
    workflow_root: &Path,
    relative_path: &Path,
) -> Result<String, WorkflowFormatError> {
    let rooted_path = crate::capability::rooted_relative_path(workflow_root, relative_path).ok_or_else(|| {
        agent_prompt_file_error(node_id, prompt_file, "path is not safely relative to the workflow root".to_string())
    })?;
    let file = crate::capability::open_rooted_read(&rooted_path)
        .map_err(|error| agent_prompt_file_error(node_id, prompt_file, format!("file could not be opened: {error}")))?;
    let bytes = crate::capability::read_bounded(file, MAX_MARKDOWN_AGENT_PROMPT_BYTES)
        .map_err(|error| agent_prompt_file_error(node_id, prompt_file, format!("file could not be read: {error}")))?;
    if bytes.len() > MAX_MARKDOWN_AGENT_PROMPT_BYTES {
        return Err(agent_prompt_file_error(
            node_id,
            prompt_file,
            format!("file exceeds the {MAX_MARKDOWN_AGENT_PROMPT_BYTES}-byte limit"),
        ));
    }
    let prompt = String::from_utf8(bytes)
        .map_err(|error| agent_prompt_file_error(node_id, prompt_file, format!("file is not valid UTF-8: {error}")))?;
    if prompt.trim().is_empty() {
        return Err(agent_prompt_file_error(node_id, prompt_file, "file is empty".to_string()));
    }
    debug_assert!(prompt.len() <= MAX_MARKDOWN_AGENT_PROMPT_BYTES);
    Ok(prompt)
}

fn agent_prompt_file_error(node_id: u64, path: &str, message: String) -> WorkflowFormatError {
    WorkflowFormatError::AgentPromptFile {
        node_id,
        path: path.to_string(),
        message,
    }
}
