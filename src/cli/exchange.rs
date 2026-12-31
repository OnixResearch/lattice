//! Workflow import/export, n8n interchange, workflow exchange, protocol CLI, and shared CLI
//! helpers.

use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use lattice::config;
use lattice::headless::HeadlessProcessResult;
use lattice::n8n_json;
use lattice::orchestration;
use lattice::store::Store;
use lattice::workflow_format;
use lattice::workflow_validation;

use super::args::ExportN8nWorkflowArgs;
use super::args::ExportWorkflowArgs;
use super::args::ImportN8nWorkflowArgs;
use super::args::ImportWorkflowArgs;
use super::args::WorkflowExchangeCliCommand;
use super::args::WorkflowExchangeCommandArgs;

pub(crate) fn write_stdout_and_flush(output: &str) -> Result<(), std::io::Error> {
    print!("{output}");
    std::io::stdout().flush()
}

pub(crate) fn print_json_pretty<T: serde::Serialize>(label: &str, value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(rendered) => {
            println!("{rendered}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{label} failed: {error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn finish_cli_result(label: &str, result: Result<ExitCode, String>) -> ExitCode {
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{label} failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The `workflow-templates/` catalog next to `config.ncl`.
pub(crate) fn workflow_templates_root(config_path: &Path) -> PathBuf {
    config_path.parent().unwrap_or_else(|| Path::new(".")).join("workflow-templates")
}

// r[impl n8nclone.workflow_format.nickel.export]
pub(crate) fn export_workflow_command(app_config: &config::AppConfig, args: &ExportWorkflowArgs) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Export failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    let workflow = match store.load_workflow(&args.workflow) {
        Ok(Some(workflow)) => workflow,
        Ok(None) => {
            eprintln!("Export failed: workflow not found: {}", args.workflow);
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Export failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(message) = lattice::authoring::shell::validate_export_path(&workflow, args.expanded, &args.output) {
        eprintln!("Export failed: {message}");
        return ExitCode::FAILURE;
    }
    let content = match lattice::authoring::shell::default_export(&workflow, args.expanded) {
        Ok(content) => content,
        Err(message) => {
            eprintln!("Export failed: {message}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(parent) = args.output.parent().filter(|parent| !parent.as_os_str().is_empty())
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        eprintln!("Export failed: {error}");
        return ExitCode::FAILURE;
    }

    match std::fs::write(&args.output, content) {
        Ok(()) => {
            println!("Exported '{}' to {}", workflow.meta.name, args.output.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Export failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn load_workflow_for_import(args: &ImportWorkflowArgs) -> Result<lattice::engine::Workflow, String> {
    if !args.construction {
        return workflow_format::load_workflow_nickel_file(&args.path).map_err(|error| error.to_string());
    }
    let mut program =
        lattice::authoring::shell::capture_file(&args.path, lattice::authoring::ProgramKind::Construction)
            .map_err(str::to_owned)?;
    let root = args.path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    lattice::authoring::shell::capture_members(&mut program, root, &args.member).map_err(str::to_owned)?;
    // The compiled candidate is durably previewed and replayed at import admission.
    lattice::authoring::shell::compile(&program).map_err(str::to_owned)
}

// r[impl n8nclone.workflow_format.nickel.import]
// r[impl lattice.graph_construction.profile.cli]
pub(crate) fn import_workflow_command(app_config: &config::AppConfig, args: &ImportWorkflowArgs) -> ExitCode {
    let workflow = match load_workflow_for_import(args) {
        Ok(workflow) => workflow,
        Err(error) => {
            eprintln!("Import failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    let diagnostics = workflow_validation::validate_workflow(&workflow);
    if workflow_validation::has_fatal_diagnostics(&diagnostics) {
        eprintln!("Import failed: workflow validation rejected the input");
        for diagnostic in workflow_validation::fatal_diagnostics(&diagnostics) {
            eprintln!("  {}", workflow_validation::format_diagnostic(&diagnostic));
        }
        return ExitCode::FAILURE;
    }

    if args.check {
        let revision = match orchestration::workflow_revision(&workflow) {
            Ok(revision) => revision,
            Err(error) => {
                eprintln!("Check failed: {error}");
                return ExitCode::FAILURE;
            }
        };
        println!(
            "Checked '{}' ({} nodes, {} edges, workflow_revision=blake3:{})",
            workflow.meta.name,
            workflow.graph.node_count(),
            workflow.graph.edges().len(),
            revision.content_hash.as_str(),
        );
        return ExitCode::SUCCESS;
    }

    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Import failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    match save_workflow_with_import_triggers(&store, workflow) {
        Ok(workflow) => {
            println!("Imported '{}'", workflow.meta.name);
            if workflow.authoring.is_none() {
                eprintln!("Author source retention unavailable; imported materialized workflow only");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Import failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn save_workflow_with_import_triggers(
    store: &Store,
    workflow: lattice::engine::Workflow,
) -> Result<lattice::engine::Workflow, String> {
    let previous = store.load_workflow(&workflow.meta.name).map_err(|error| error.to_string())?;
    let expected = previous.and_then(|workflow| workflow.catalog_revision);
    let workflow = if let Some(source) = workflow
        .authoring
        .as_ref()
        .filter(|source| source.state == lattice::authoring::AssociationState::CapturedModules)
    {
        let draft = lattice::authoring::SourceDraft {
            id: format!("import-{:032x}", rand::random::<u128>()),
            workflow_name: workflow.meta.name.clone(),
            expected_revision: expected,
            program: source.program.as_ref().clone(),
            diagnostic: None,
            preview: Some(lattice::authoring::SourcePreview {
                input_identity: source.source_revision.clone(),
                compiler: source.compiler.clone(),
                candidate: workflow,
            }),
        };
        store.save_source_draft(&draft).map_err(|error| error.to_string())?;
        store.admit_source_draft(&draft).map_err(|error| error.to_string())?
    } else {
        store.admit_imported_workflow(&workflow, expected.as_ref()).map_err(|error| error.to_string())?
    };
    for trigger in &workflow.triggers {
        store.save_trigger(trigger).map_err(|error| error.to_string())?;
    }
    Ok(workflow)
}

// r[impl n8nclone.workflow_format.n8n_json.import_cli]
pub(crate) fn import_n8n_workflow_command(app_config: &config::AppConfig, args: &ImportN8nWorkflowArgs) -> ExitCode {
    let input = match std::fs::read_to_string(&args.path) {
        Ok(input) => input,
        Err(error) => {
            eprintln!("n8n import failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let timestamp = lattice::engine::workflow::WorkflowTimestamp::from_datetime(chrono::Utc::now());
    let result = n8n_json::import_n8n_json_str(&input, timestamp);
    if let Some(report_path) = &args.report
        && let Err(error) = write_n8n_report(report_path, &result.report)
    {
        eprintln!("n8n import failed: {error}");
        return ExitCode::FAILURE;
    }
    let Some(workflow) = result.workflow else {
        eprintln!("n8n import failed with {} diagnostics", result.report.diagnostics.len());
        return ExitCode::FAILURE;
    };
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("n8n import failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    match save_workflow_with_import_triggers(&store, workflow) {
        Ok(workflow) => {
            println!("Imported n8n workflow '{}'", workflow.meta.name);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("n8n import failed: {error}");
            ExitCode::FAILURE
        }
    }
}

// r[impl n8nclone.workflow_format.n8n_json.export]
pub(crate) fn export_n8n_workflow_command(app_config: &config::AppConfig, args: &ExportN8nWorkflowArgs) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("n8n export failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let workflow = match store.load_workflow(&args.workflow) {
        Ok(Some(workflow)) => workflow,
        Ok(None) => {
            eprintln!("n8n export failed: workflow not found: {}", args.workflow);
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("n8n export failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = n8n_json::export_workflow_to_n8n_json(&workflow);
    if let Some(report_path) = &args.report
        && let Err(error) = write_n8n_report(report_path, &result.report)
    {
        eprintln!("n8n export failed: {error}");
        return ExitCode::FAILURE;
    }
    let Some(json) = result.json else {
        eprintln!("n8n export failed with {} diagnostics", result.report.diagnostics.len());
        return ExitCode::FAILURE;
    };
    if let Err(error) = write_output_file(&args.output, n8n_json::n8n_json_to_pretty_string(&json)) {
        eprintln!("n8n export failed: {error}");
        return ExitCode::FAILURE;
    }
    println!("Exported '{}' to n8n JSON {}", workflow.meta.name, args.output.display());
    ExitCode::SUCCESS
}

fn write_n8n_report(path: &Path, report: &n8n_json::N8nMappingReport) -> Result<(), String> {
    write_output_file(path, n8n_json::report_to_pretty_json(report))
}

fn write_output_file(path: &Path, contents: String) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, contents).map_err(|error| error.to_string())
}

pub(crate) fn run_protocol_command(
    app_config: &config::AppConfig,
    args: &lattice::protocol_cli::CommandArgs,
) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Protocol command failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = lattice::protocol_cli::run(&store, args);
    if write_stdout_and_flush(&result.output).is_err() {
        return ExitCode::FAILURE;
    }
    if result.success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// r[impl lattice.workflow_interchange.application_command]
pub(crate) fn run_workflow_exchange_command(
    app_config: &config::AppConfig,
    args: &WorkflowExchangeCommandArgs,
) -> ExitCode {
    let WorkflowExchangeCliCommand::Serve {
        profile,
        checkpoint_binding,
    } = &args.command;
    let checkpoint = match checkpoint_binding.as_deref().map(lattice::checkpoint::cli::read_binding).transpose() {
        Ok(checkpoint) => checkpoint,
        Err(refused) => {
            eprintln!("checkpoint binding refused: {refused}");
            return ExitCode::FAILURE;
        }
    };
    let profile = match lattice::workflow_exchange::load_profile(profile) {
        Ok(profile) => profile,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(_) => {
            eprintln!("workflow exchange durable store is unavailable");
            return ExitCode::FAILURE;
        }
    };
    match lattice::workflow_exchange::serve_with_app_config(store, profile, app_config, checkpoint) {
        Ok(report) => {
            println!(
                "workflow exchange stopped after {} accepted connections, {} completed exchanges, {} denied peers, and {} failed exchanges",
                report.accepted_connections, report.completed_exchanges, report.rejected_peers, report.failed_exchanges,
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn open_store(app_config: &config::AppConfig) -> Result<Store, String> {
    Store::new(config::store_path(&app_config.data_dir)).map_err(|error| error.to_string())
}

pub(crate) fn process_result_to_exit_code(result: HeadlessProcessResult) -> ExitCode {
    match result {
        HeadlessProcessResult::Success => ExitCode::SUCCESS,
        HeadlessProcessResult::Failure => ExitCode::FAILURE,
    }
}

pub(crate) fn count_to_u64(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}

fn shellexpand(path: &str) -> PathBuf {
    if let Some(stripped_path) = path.strip_prefix("~/")
        && let Some(home) = home::home_dir()
    {
        return home.join(stripped_path);
    }
    PathBuf::from(path)
}

pub(crate) fn resolve_config_path(requested: Option<&str>, initializes_config: bool) -> PathBuf {
    let uses_canonical_default = requested.is_none();
    let requested_path = shellexpand(requested.unwrap_or(config::identity::DEFAULT_CONFIG_PATH));
    let legacy_path = shellexpand(config::identity::LEGACY_CONFIG_PATH);
    config::identity::select_startup_path(config::identity::StartupPathFacts {
        has_canonical_config: requested_path.exists(),
        has_legacy_config: legacy_path.exists(),
        requested_path,
        legacy_path,
        uses_canonical_default,
        initializes_config,
    })
}

// r[impl lattice.config.init_no_clobber]
// r[impl lattice.workflow_templates.init]
pub(crate) fn init_config(config_path: &Path, data_dir_override: Option<&Path>) -> Result<(), lattice::error::Error> {
    lattice::workflow_template::initialize_with_data_dir(config_path, data_dir_override)
        .map(|report| {
            debug_assert!(!report.created.is_empty());
        })
        .map_err(|error| lattice::error::Error::Config {
            message: error.to_string(),
        })
}

pub(crate) fn now_epoch_ms_u64() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)
}

pub(crate) fn resolve_workflow_revision_strict(
    app_config: &config::AppConfig,
    workflow_name: &str,
    explicit: Option<&str>,
) -> Result<String, String> {
    if let Some(rev) = explicit.filter(|value| !value.trim().is_empty()) {
        if !rev.starts_with("blake3:") {
            return Err(format!("invalid explicit workflow_revision '{rev}': must be a blake3:<hex> digest"));
        }
        return Ok(rev.to_string());
    }
    let store_path = config::store_path(&app_config.data_dir);
    let workflow = Store::load_workflow_read_only(&store_path, workflow_name)
        .map_err(|error| format!("could not load workflow '{workflow_name}': {error}"))?
        .ok_or_else(|| format!("workflow '{workflow_name}' not found in store"))?;
    let revision = orchestration::workflow_revision(&workflow)
        .map_err(|error| format!("could not compute revision for '{workflow_name}': {error}"))?;
    Ok(format!("blake3:{}", revision.content_hash))
}
