//! `lattice orchestration` and `lattice authority` CLI handlers.

use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use lattice::config;
use lattice::orchestration;
use lattice::store::Store;

use super::args::AuthorityCliCommand;
use super::args::AuthorityCommandArgs;
use super::args::AuthorityGrantArgs;
use super::args::InputArgs;
use super::args::OrchestrationCliCommand;
use super::args::OrchestrationCommandArgs;
use super::args::OrchestrationOutputFormat;
use super::exchange::open_store;
use super::exchange::write_stdout_and_flush;

// r[impl lattice.agent_orchestration.cli]
pub(crate) async fn run_orchestration_command(
    app_config: &config::AppConfig,
    args: &OrchestrationCommandArgs,
) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => return orchestration_failure(&error),
    };
    match &args.command {
        OrchestrationCliCommand::Validate { path, output } => run_orchestration_validate(&store, path, *output),
        OrchestrationCliCommand::Start { path, actor, output } => {
            run_orchestration_start(&store, app_config, path, actor, *output).await
        }
        OrchestrationCliCommand::Status { instance, output } => {
            render_orchestration_result(orchestration::load_instance(&store, instance), *output)
        }
        OrchestrationCliCommand::Pause {
            instance,
            actor,
            output,
        } => render_orchestration_result(orchestration::pause(&store, instance, actor), *output),
        OrchestrationCliCommand::Resume {
            instance,
            actor,
            output,
        } => render_orchestration_result(orchestration::resume(&store, instance, actor), *output),
        OrchestrationCliCommand::Cancel {
            instance,
            actor,
            output,
        } => render_orchestration_result(orchestration::cancel(&store, instance, actor), *output),
        OrchestrationCliCommand::Approve {
            instance,
            proposal,
            actor,
            output,
        } => run_orchestration_approve(&store, app_config, instance, proposal, actor, *output).await,
        OrchestrationCliCommand::Reject {
            instance,
            proposal_id,
            actor,
            output,
        } => render_orchestration_result(orchestration::reject(&store, instance, proposal_id, actor), *output),
        OrchestrationCliCommand::Replay { instance, output } => run_orchestration_replay(&store, instance, *output),
        OrchestrationCliCommand::Recover { instance, output } => run_orchestration_recover(&store, instance, *output),
        OrchestrationCliCommand::Retry {
            instance,
            actor,
            output,
        } => run_orchestration_retry(&store, app_config, instance, actor, *output).await,
        OrchestrationCliCommand::Abandon {
            instance,
            actor,
            output,
        } => run_orchestration_abandon(&store, instance, actor, *output),
    }
}

async fn run_orchestration_retry(
    store: &Store,
    app_config: &config::AppConfig,
    instance: &str,
    actor: &str,
    output: OrchestrationOutputFormat,
) -> ExitCode {
    let result = orchestration::retry_with_app_config(
        store,
        orchestration::RetryRequest {
            instance_id: instance,
            actor,
        },
        app_config,
    )
    .await;
    render_orchestration_result(result, output)
}

fn run_orchestration_abandon(
    store: &Store,
    instance: &str,
    actor: &str,
    output: OrchestrationOutputFormat,
) -> ExitCode {
    let result = orchestration::abandon_pending(store, orchestration::AbandonPendingRequest {
        instance_id: instance,
        actor,
    });
    render_orchestration_result(result, output)
}

fn run_orchestration_validate(store: &Store, path: &Path, output: OrchestrationOutputFormat) -> ExitCode {
    let definition = match orchestration::load_definition_nickel_file(path) {
        Ok(definition) => definition,
        Err(error) => return orchestration_failure(&error.to_string()),
    };
    match orchestration::validate_definition_in_store(store, &definition) {
        Ok(report) => {
            let valid = report.valid();
            if render_orchestration_validation(&report, output).is_err() || !valid {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => orchestration_failure(&error.to_string()),
    }
}

async fn run_orchestration_start(
    store: &Store,
    app_config: &config::AppConfig,
    path: &Path,
    actor: &str,
    output: OrchestrationOutputFormat,
) -> ExitCode {
    let definition = match orchestration::load_definition_nickel_file(path) {
        Ok(definition) => definition,
        Err(error) => return orchestration_failure(&error.to_string()),
    };
    render_orchestration_result(
        orchestration::start_with_app_config(store, definition, actor, app_config).await,
        output,
    )
}

async fn run_orchestration_approve(
    store: &Store,
    app_config: &config::AppConfig,
    instance: &str,
    proposal_path: &Path,
    actor: &str,
    output: OrchestrationOutputFormat,
) -> ExitCode {
    let proposal = match orchestration::load_proposal_nickel_file(proposal_path) {
        Ok(proposal) => proposal,
        Err(error) => return orchestration_failure(&error.to_string()),
    };
    let result = orchestration::approve_with_app_config(store, orchestration::AppConfigApproval {
        instance_id: instance.to_string(),
        proposal,
        actor: actor.to_string(),
        app_config,
    })
    .await;
    render_orchestration_result(result, output)
}

fn run_orchestration_replay(store: &Store, instance: &str, output: OrchestrationOutputFormat) -> ExitCode {
    match orchestration::replay(store, instance) {
        Ok(report) => match output {
            OrchestrationOutputFormat::Text => {
                let rendered = format!("replay valid\n{}\n", orchestration::render_status_text(&report.instance));
                render_orchestration_output(&rendered)
            }
            OrchestrationOutputFormat::Json => render_orchestration_json(&report),
        },
        Err(error) => orchestration_failure(&error.to_string()),
    }
}

fn run_orchestration_recover(store: &Store, instance: &str, output: OrchestrationOutputFormat) -> ExitCode {
    match orchestration::recover_pending(store, instance) {
        Ok(outcome) => match output {
            OrchestrationOutputFormat::Text => render_orchestration_output(&format!("{outcome:?}\n")),
            OrchestrationOutputFormat::Json => render_orchestration_json(&outcome),
        },
        Err(error) => orchestration_failure(&error.to_string()),
    }
}

fn render_orchestration_result<E: std::fmt::Display>(
    result: Result<orchestration::Instance, E>,
    output: OrchestrationOutputFormat,
) -> ExitCode {
    match result {
        Ok(instance) => render_orchestration_instance(&instance, output),
        Err(error) => orchestration_failure(&error.to_string()),
    }
}

fn render_orchestration_validation(
    report: &orchestration::DefinitionValidationReport,
    output: OrchestrationOutputFormat,
) -> Result<(), std::io::Error> {
    let rendered = match output {
        OrchestrationOutputFormat::Json => serde_json::to_string_pretty(report)
            .unwrap_or_else(|_| "{\"valid\":false,\"error\":\"render failed\"}".to_string()),
        OrchestrationOutputFormat::Text => format!(
            "orchestration definition {}: {} orchestration diagnostics, {} workflow diagnostics\n",
            if report.valid() { "valid" } else { "invalid" },
            report.orchestration_diagnostics.len(),
            report.workflow_diagnostics.len()
        ),
    };
    write_stdout_and_flush(&rendered)
}

fn render_orchestration_instance(instance: &orchestration::Instance, output: OrchestrationOutputFormat) -> ExitCode {
    match output {
        OrchestrationOutputFormat::Text => {
            render_orchestration_output(&format!("{}\n", orchestration::render_status_text(instance)))
        }
        OrchestrationOutputFormat::Json => render_orchestration_json(instance),
    }
}

fn render_orchestration_json(value: &impl serde::Serialize) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(rendered) => render_orchestration_output(&format!("{rendered}\n")),
        Err(error) => orchestration_failure(&format!("JSON render failed: {error}")),
    }
}

fn render_orchestration_output(output: &str) -> ExitCode {
    match write_stdout_and_flush(output) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => orchestration_failure(&format!("output failed: {error}")),
    }
}

fn orchestration_failure(message: &str) -> ExitCode {
    eprintln!("Orchestration failed: {message}");
    ExitCode::FAILURE
}

/// `authority inspect` output for a workflow bound to inputs: the grants of the bound revision
/// and the content-omitting identity of the inputs.
#[derive(serde::Serialize)]
struct InputAuthorityInspection<'a> {
    #[serde(flatten)]
    inspection: &'a lattice::engine::effect::standalone::ProfileInspection,
    inputs: lattice::run::inspection::SafeInputs,
}

// r[impl lattice.standalone_effect_authority.hosts.scenario.inspect]
// r[impl lattice.workflow_templates.run_inputs.authority]
pub(crate) fn run_authority_command(
    app_config: &config::AppConfig,
    catalog_root: &Path,
    args: &AuthorityCommandArgs,
) -> ExitCode {
    match &args.command {
        AuthorityCliCommand::Inspect { workflow_name, input } => {
            run_authority_inspect_command(app_config, catalog_root, workflow_name, input)
        }
        AuthorityCliCommand::Grant(grant_args) => run_authority_grant_command(app_config, catalog_root, grant_args),
    }
}

fn run_authority_inspect_command(
    app_config: &config::AppConfig,
    catalog_root: &Path,
    workflow_name: &str,
    input: &InputArgs,
) -> ExitCode {
    let store_path = config::store_path(&app_config.data_dir);
    let result = (|| -> Result<String, String> {
        if let Some(read) = input.read(catalog_root).map_err(|error| error.to_string())? {
            let admitted = lattice::workflow_template::admit_saved_inputs_read_only(
                &store_path,
                workflow_name,
                read.catalog_root,
                &read.raw,
            )
            .map_err(|error| error.to_string())?;
            let inspection = lattice::engine::effect::standalone::inspect_workflow(admitted.bundle().workflow())
                .map_err(|error| format!("{error:?}"))?;
            let inputs = lattice::run::inspection::authority_inputs(admitted.identity());
            let output = InputAuthorityInspection {
                inspection: &inspection,
                inputs,
            };
            return serde_json::to_string_pretty(&output).map_err(|error| error.to_string());
        }
        let workflow = Store::load_workflow_read_only(&store_path, workflow_name)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("workflow not found: {workflow_name}"))?;
        let inspection =
            lattice::engine::effect::standalone::inspect_workflow(&workflow).map_err(|error| format!("{error:?}"))?;
        serde_json::to_string_pretty(&inspection).map_err(|error| error.to_string())
    })();
    match result {
        Ok(rendered) => match write_stdout_and_flush(&format!("{rendered}\n")) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Authority inspection failed: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("Authority inspection failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_authority_grant_command(
    app_config: &config::AppConfig,
    catalog_root: &Path,
    args: &AuthorityGrantArgs,
) -> ExitCode {
    match execute_authority_grant(app_config, catalog_root, args) {
        Ok(stdout_text) => match write_stdout_and_flush(&stdout_text) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Authority grant failed: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("Authority grant failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute_authority_grant(
    app_config: &config::AppConfig,
    catalog_root: &Path,
    args: &AuthorityGrantArgs,
) -> Result<String, String> {
    use lattice::engine::effect::standalone;

    let output_path = args.output.as_deref();
    let write_config_path = args.write_config.as_deref();
    if write_config_path.is_some() {
        let Some(path) = output_path else {
            return Err("--write-config requires --output <PATH.ncl>".to_owned());
        };
        if !path.extension().is_some_and(|ext| ext == "ncl") {
            return Err(
                "--write-config requires --output ending in .ncl (Lattice evaluates effect_authority profiles as Nickel)"
                    .to_owned(),
            );
        }
    }

    let ttl_ms = standalone::grant::parse_ttl_millis(&args.ttl)?;
    let roots = parse_canonical_grant_roots(&args.root)?;
    let store_path = config::store_path(&app_config.data_dir);
    let workflow = load_workflow_read_only_with_inputs(&store_path, &args.workflow_name, catalog_root, &args.input)?;
    let now_ms = standalone::current_unix_millis().map_err(|error| format!("failed to observe clock: {error:?}"))?;
    let profile = standalone::grant::build_profile(&workflow, roots, now_ms, ttl_ms)?;

    let Some(output_path) = output_path else {
        let rendered = standalone::grant::render_profile_json(&profile)?;
        return Ok(format!("{rendered}\n"));
    };

    let is_nickel = output_path.extension().is_some_and(|ext| ext == "ncl");
    let rendered = if is_nickel {
        standalone::grant::render_profile_nickel(&profile)?
    } else {
        standalone::grant::render_profile_json(&profile)?
    };
    write_file_with_parents(output_path, &format!("{rendered}\n"))?;

    let mut summary = format!(
        "Granted standalone effect authority for '{}' ({} grant(s), expires_at_unix_ms={}) -> {}\n",
        workflow.meta.name,
        profile.grants.len(),
        profile.expires_at_unix_ms,
        output_path.display()
    );
    if let Some(config_path) = write_config_path {
        let abs_output = std::fs::canonicalize(output_path)
            .map_err(|error| format!("failed to canonicalize {}: {error}", output_path.display()))?;
        let abs_data_dir = absolutize_path(&app_config.data_dir)?;
        let rendered_config = standalone::grant::render_config_nickel(app_config, &abs_data_dir, &abs_output)?;
        write_file_with_parents(config_path, &format!("{rendered_config}\n"))?;
        summary.push_str(&format!("Wrote Lattice config -> {}\n", config_path.display()));
    }
    Ok(summary)
}

fn load_workflow_read_only_with_inputs(
    store_path: &Path,
    workflow_name: &str,
    catalog_root: &Path,
    input: &InputArgs,
) -> Result<lattice::engine::Workflow, String> {
    if let Some(read) = input.read(catalog_root).map_err(|error| error.to_string())? {
        let admitted = lattice::workflow_template::admit_saved_inputs_read_only(
            store_path,
            workflow_name,
            read.catalog_root,
            &read.raw,
        )
        .map_err(|error| error.to_string())?;
        return Ok(admitted.bundle().workflow().clone());
    }
    Store::load_workflow_read_only(store_path, workflow_name)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow not found: {workflow_name}"))
}

fn parse_canonical_grant_roots(entries: &[String]) -> Result<std::collections::BTreeMap<String, PathBuf>, String> {
    let mut roots = std::collections::BTreeMap::new();
    for entry in entries {
        let (name, path) = lattice::engine::effect::standalone::grant::parse_root_binding_entry(entry)?;
        if roots.contains_key(&name) {
            return Err(format!("duplicate --root binding for `{name}`"));
        }
        let canonical = std::fs::canonicalize(&path).map_err(|error| {
            format!(
                "invalid --root path `{}` for `{name}`: path does not exist or cannot be canonicalized ({error})",
                path.display()
            )
        })?;
        if !canonical.is_dir() {
            return Err(format!(
                "invalid --root path `{}` for `{name}`: must be an existing directory",
                path.display()
            ));
        }
        if canonical.to_str().is_none() {
            return Err(format!("invalid --root path for `{name}`: canonical path is not valid UTF-8"));
        }
        roots.insert(name, canonical);
    }
    Ok(roots)
}

fn write_file_with_parents(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create directory {}: {error}", parent.display()))?;
    }
    std::fs::write(path, contents).map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn absolutize_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("failed to determine current directory: {error}"))?
            .join(path)
    };
    if absolute.exists() {
        std::fs::canonicalize(&absolute)
            .map_err(|error| format!("failed to canonicalize {}: {error}", absolute.display()))
    } else {
        Ok(absolute)
    }
}
