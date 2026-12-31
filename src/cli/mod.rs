//! CLI entrypoint dispatch, logging setup, and command module tree for the `lattice` binary.

pub(crate) mod args;
mod doctor;
mod exchange;
mod governance;
pub(crate) mod headless;
mod runs;
mod temporal;
mod triggers;

use std::io::IsTerminal as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use args::Args;
use args::CliCommand;
use args::LineageCliCommand;
use args::RunsCliCommand;
use clap::Parser;
use lattice::config;
use lattice::tui::State;
use tracing::info;

const LOG_FILE_ENV: &str = "LATTICE_LOG_FILE";
pub(crate) const LOG_FILE_NAME: &str = "lattice.log";
pub(crate) const ENV_CREDENTIAL_PROVIDER_ID: &str = "env";
#[cfg(unix)]
pub(crate) const PRIVATE_LOG_FILE_MODE: u32 = 0o600;

pub(crate) async fn run_main() -> Result<ExitCode, lattice::error::Error> {
    let args = Args::parse();
    let config_path = exchange::resolve_config_path(args.config.as_deref(), args.init);

    if args.init {
        setup_logging(args.verbose, None);
        exchange::init_config(&config_path, args.data_dir.as_deref())?;
        println!("Initialized config at {}", config_path.display());
        return Ok(ExitCode::SUCCESS);
    }

    match args.command {
        None => run_interactive_tui(args.verbose, &config_path, args.data_dir.as_deref()).await,
        Some(command) => dispatch_cli_command(command, args.verbose, &config_path, args.data_dir.as_deref()).await,
    }
}

fn load_effective_app_config(
    config_path: &Path,
    data_dir_override: Option<&Path>,
) -> Result<config::AppConfig, lattice::error::Error> {
    let mut app_config = config::load_app_config(config_path)?;
    if let Some(cli_data_dir) = data_dir_override {
        app_config.data_dir = config::normalize_data_dir(cli_data_dir.to_path_buf(), config_path);
    }
    Ok(app_config)
}

fn prepare_data_dir_and_logging(verbose: bool, config_path: &Path, app_config: &config::AppConfig) {
    if let Err(error) = std::fs::create_dir_all(&app_config.data_dir) {
        tracing::warn!(error = %error, "failed to create data dir");
    }
    setup_logging(verbose, Some(&app_config.data_dir));
    info!(config = ?config_path, data_dir = ?app_config.data_dir, "starting lattice");
}

async fn run_interactive_tui(
    verbose: bool,
    config_path: &Path,
    data_dir_override: Option<&Path>,
) -> Result<ExitCode, lattice::error::Error> {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Err(lattice::error::Error::Config {
            message: "interactive TUI requires terminal stdin and stdout; use a headless subcommand".to_string(),
        });
    }
    let app_config = load_effective_app_config(config_path, data_dir_override)?;
    prepare_data_dir_and_logging(verbose, config_path, &app_config);
    let config_root = config_path.parent().unwrap_or_else(|| Path::new("."));
    let template_load = config::load_node_templates_with_diagnostics(&config_root.join("templates"));
    let workflow_template_catalog = lattice::workflow_template::load_catalog(&config_root.join("workflow-templates"))
        .map_err(|error| lattice::error::Error::Config {
        message: error.to_string(),
    })?;
    let mut app = State::new(app_config);
    app.set_node_templates(template_load.templates);
    app.set_workflow_templates(workflow_template_catalog.bundles);
    for diagnostic in template_load.diagnostics {
        app.output
            .push_line(&format!("Template diagnostic {}: {}", diagnostic.path.display(), diagnostic.message));
    }
    for diagnostic in workflow_template_catalog.diagnostics {
        app.output.push_line(&format!(
            "Workflow-template diagnostic {} {}: {}",
            diagnostic.bundle,
            diagnostic.code.as_str(),
            diagnostic.message,
        ));
    }
    app.run_tui().await.map_err(|source| lattice::error::Error::Io { source })?;
    Ok(ExitCode::SUCCESS)
}

async fn dispatch_cli_command(
    command: CliCommand,
    verbose: bool,
    config_path: &Path,
    data_dir_override: Option<&Path>,
) -> Result<ExitCode, lattice::error::Error> {
    match command {
        CliCommand::Doctor(doctor_args) => {
            setup_logging(verbose, None);
            Ok(doctor::run_doctor_command(config_path, data_dir_override, &doctor_args))
        }
        CliCommand::ImplementationAttempt(attempt_args) => {
            lattice::implementation_attempt::cli::run_command(&attempt_args, config_path)
                .await
                .map(|()| ExitCode::SUCCESS)
                .map_err(|message| lattice::error::Error::Config { message })
        }
        CliCommand::ModelGateway(gateway_args) => lattice::model_gateway::run_command(&gateway_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message }),
        CliCommand::AgentRevision(revision_args) => lattice::agent_revision::run_command(&revision_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message }),
        CliCommand::WorkflowIntent(intent_args) => lattice::workflow::intent::cli::run(&intent_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message }),
        CliCommand::Guarded(guarded_args) => {
            setup_logging(verbose, None);
            lattice::guarded::run_command(&guarded_args).map_err(|error| lattice::error::Error::Config {
                message: error.to_string(),
            })
        }
        CliCommand::Lint(lint_args) => Ok(lattice::shift_left_cli::run_lint(&lint_args)),
        CliCommand::PreCommit(pre_commit_args) => Ok(lattice::pre_commit::run_pre_commit(&pre_commit_args).await),
        CliCommand::Plan(plan_args) => Ok(lattice::shift_left_cli::run_plan(&plan_args)),
        CliCommand::Sim(sim_args) => Ok(lattice::shift_left_cli::run_sim(&sim_args)),
        CliCommand::Mcp(mcp_args) => Ok(lattice::shift_left_cli::run_mcp(&mcp_args)),
        CliCommand::ValenceGate(gate_args) => Ok(lattice::shift_left_cli::run_valence_gate(&gate_args)),
        other => dispatch_configured_command(other, verbose, config_path, data_dir_override).await,
    }
}

async fn dispatch_configured_command(
    command: CliCommand,
    verbose: bool,
    config_path: &Path,
    data_dir_override: Option<&Path>,
) -> Result<ExitCode, lattice::error::Error> {
    let app_config = load_effective_app_config(config_path, data_dir_override)?;
    match command {
        CliCommand::Runs(runs_args) => {
            let log_dir = match &runs_args.command {
                RunsCliCommand::Show { .. }
                | RunsCliCommand::List { .. }
                | RunsCliCommand::Query { .. }
                | RunsCliCommand::ExportIncident(_) => None,
                RunsCliCommand::Signal { .. } | RunsCliCommand::Repair => Some(app_config.data_dir.as_path()),
            };
            setup_logging(verbose, log_dir);
            Ok(runs::run_runs_command(&app_config, &runs_args))
        }
        CliCommand::Run(run_args) if run_args.replay_cassette.is_some() => {
            setup_logging(verbose, None);
            Ok(headless::run_cassette_replay_command(
                &app_config,
                &exchange::workflow_templates_root(config_path),
                &run_args,
            ))
        }
        CliCommand::Lineage(args::LineageCommandArgs {
            command: LineageCliCommand::Show { root_run_id, output },
        }) => {
            setup_logging(verbose, None);
            Ok(temporal::run_lineage_show_read_only(&app_config, root_run_id, output))
        }
        CliCommand::Authority(authority_args) => Ok(governance::run_authority_command(
            &app_config,
            &exchange::workflow_templates_root(config_path),
            &authority_args,
        )),
        CliCommand::Operation(operation_args) => {
            setup_logging(verbose, Some(&app_config.data_dir));
            Ok(lattice::operation::cli::run(&app_config, &operation_args))
        }
        CliCommand::OperationData(operation_data_args) => {
            setup_logging(verbose, Some(&app_config.data_dir));
            Ok(lattice::operation_data::cli::run(&app_config, &operation_data_args))
        }
        CliCommand::Pack(pack_args) => {
            setup_logging(verbose, Some(&app_config.data_dir));
            Ok(lattice::operation_pack::cli::run(&app_config, &pack_args))
        }
        CliCommand::Render(render_args) => Ok(lattice::render::cli::run(&app_config, &render_args)),
        CliCommand::Authoring(authoring_args) => {
            if matches!(&authoring_args.command, lattice::authoring::cli::Command::Draft(_)) {
                std::fs::create_dir_all(&app_config.data_dir).map_err(|source| lattice::error::Error::Io { source })?;
            }
            lattice::authoring::cli::run(&config::store_path(&app_config.data_dir), &authoring_args)
                .map(|()| ExitCode::SUCCESS)
                .map_err(|message| lattice::error::Error::Config { message })
        }
        other => dispatch_data_dir_command(other, verbose, config_path, &app_config).await,
    }
}

async fn dispatch_data_dir_command(
    command: CliCommand,
    verbose: bool,
    config_path: &Path,
    app_config: &config::AppConfig,
) -> Result<ExitCode, lattice::error::Error> {
    prepare_data_dir_and_logging(verbose, config_path, app_config);
    match command {
        CliCommand::Run(run_args) => {
            Ok(
                headless::run_headless_command(app_config, &exchange::workflow_templates_root(config_path), &run_args)
                    .await,
            )
        }
        CliCommand::WorkflowExchange(exchange_args) => {
            Ok(exchange::run_workflow_exchange_command(app_config, &exchange_args))
        }
        CliCommand::ApplicationCheckpoint(checkpoint_args) => {
            Ok(lattice::checkpoint::cli::run(app_config, &checkpoint_args))
        }
        CliCommand::Export(export_args) => Ok(exchange::export_workflow_command(app_config, &export_args)),
        CliCommand::Import(import_args) => Ok(exchange::import_workflow_command(app_config, &import_args)),
        CliCommand::ImportN8n(import_args) => Ok(exchange::import_n8n_workflow_command(app_config, &import_args)),
        CliCommand::ExportN8n(export_args) => Ok(exchange::export_n8n_workflow_command(app_config, &export_args)),
        CliCommand::SchedulerDaemon(scheduler_args) => {
            triggers::run_scheduler_daemon_once(app_config, &scheduler_args).await
        }
        CliCommand::SchedulerOccurrences(occurrence_args) => {
            Ok(triggers::run_scheduler_occurrences_command(app_config, &occurrence_args).await)
        }
        CliCommand::Triggers(trigger_args) => Ok(triggers::run_triggers_command(app_config, &trigger_args)),
        CliCommand::WebhookListen(webhook_args) => {
            Ok(triggers::run_webhook_listener_command(app_config, &webhook_args).await)
        }
        CliCommand::Orchestration(orchestration_args) => {
            Ok(governance::run_orchestration_command(app_config, &orchestration_args).await)
        }
        CliCommand::Protocol(protocol_args) => Ok(exchange::run_protocol_command(app_config, &protocol_args)),
        CliCommand::Approvals(approval_args) => {
            Ok(lattice::workflow::gate::cli::run_approvals(app_config, &approval_args))
        }
        CliCommand::Workflow(workflow_args) => Ok(headless::run_workflow_command(app_config, &workflow_args).await),
        CliCommand::Evaluation(evaluation_args) => {
            Ok(lattice::agent_evaluation::cli::run(app_config, &evaluation_args))
        }
        CliCommand::Lineage(lineage_args) => Ok(temporal::run_lineage_command(app_config, &lineage_args)),
        CliCommand::Queue(queue_args) => Ok(temporal::run_queue_command(app_config, &queue_args)),
        CliCommand::Doctor(_)
        | CliCommand::ImplementationAttempt(_)
        | CliCommand::ModelGateway(_)
        | CliCommand::AgentRevision(_)
        | CliCommand::WorkflowIntent(_)
        | CliCommand::Guarded(_)
        | CliCommand::Lint(_)
        | CliCommand::PreCommit(_)
        | CliCommand::Plan(_)
        | CliCommand::Sim(_)
        | CliCommand::Mcp(_)
        | CliCommand::ValenceGate(_)
        | CliCommand::Runs(_)
        | CliCommand::Authority(_)
        | CliCommand::Operation(_)
        | CliCommand::OperationData(_)
        | CliCommand::Pack(_)
        | CliCommand::Render(_)
        | CliCommand::Authoring(_) => Ok(ExitCode::FAILURE),
    }
}

fn resolve_log_file_path(data_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os(LOG_FILE_ENV).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(override_path));
    }
    data_dir.filter(|dir| dir.is_dir()).map(|dir| dir.join(LOG_FILE_NAME))
}

pub(crate) fn open_log_file(log_path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_LOG_FILE_MODE).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(log_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(log_path, std::fs::Permissions::from_mode(PRIVATE_LOG_FILE_MODE))?;
    }
    Ok(file)
}

fn setup_logging(verbose: bool, data_dir: Option<&Path>) {
    let Some(log_path) = resolve_log_file_path(data_dir) else {
        return;
    };
    if let Some(parent) = log_path.parent().filter(|parent| !parent.as_os_str().is_empty())
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let Ok(file) = open_log_file(&log_path) else {
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive(if verbose {
            tracing::Level::DEBUG.into()
        } else {
            tracing::Level::INFO.into()
        }))
        .with_writer(file)
        .try_init();
}
