use std::collections::HashSet;
use std::io::IsTerminal as _;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use clap::Subcommand;
use clap::ValueEnum;
use lattice::config;
use lattice::credentials::CredentialProvider as _;
use lattice::credentials::CredentialProviderRegistry;
use lattice::headless;
use lattice::headless::HeadlessProcessResult;
use lattice::n8n_json;
use lattice::orchestration;
use lattice::scheduler;
use lattice::scheduler::ScheduleDaemonOutcome;
use lattice::scheduler::ScheduleSkipReason;
use lattice::store::Store;
use lattice::triggers::TriggerDefinition;
use lattice::triggers::TriggerRunRecord;
use lattice::tui::State;
use lattice::webhooks;
use lattice::workflow_format;
use lattice::workflow_validation;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tracing::info;

const LOG_FILE_ENV: &str = "LATTICE_LOG_FILE";
const LOG_FILE_NAME: &str = "lattice.log";
const DEFAULT_TRIGGER_HISTORY_LIMIT: usize = 20;
const ENV_CREDENTIAL_PROVIDER_ID: &str = "env";
const WEBHOOK_MAX_IN_FLIGHT_CONNECTIONS: usize = 32;
const DEFAULT_SCHEDULE_OCCURRENCE_LIMIT: u64 = 20;
const MAX_SCHEDULE_OCCURRENCE_LIMIT: u64 = 100;

#[path = "doctor/core.rs"]
mod doctor;

// r[impl lattice.project_identity.canonical]
#[derive(Parser, Debug)]
#[command(
    name = "lattice",
    version,
    about = "Graph-native workflow automation in your terminal"
)]
struct Args {
    /// Enable verbose logging
    #[arg(short, long)]
    verbose: bool,

    /// Config file path (Nickel .ncl)
    #[arg(short, long)]
    config: Option<String>,

    /// Initialize config directory with defaults
    #[arg(long)]
    init: bool,

    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Subcommand, Debug)]
enum CliCommand {
    /// Run a saved workflow without starting the TUI
    Run(RunCommandArgs),
    /// Inspect persisted run evidence without emitting arbitrary content
    Runs(RunsCommandArgs),
    /// Inspect saved workflow identities and effect requirements without granting authority
    Authority(AuthorityCommandArgs),
    /// Serve the bounded durable workflow exchange
    WorkflowExchange(WorkflowExchangeCommandArgs),
    /// Restore or inspect committed application checkpoints of the workflow exchange
    ApplicationCheckpoint(lattice::checkpoint::cli::CommandArgs),
    /// Export a saved workflow to a typed Nickel file
    Export(ExportWorkflowArgs),
    /// Import a typed Nickel workflow file into the store
    Import(ImportWorkflowArgs),
    /// Import an n8n workflow JSON file into the store
    ImportN8n(ImportN8nWorkflowArgs),
    /// Export a saved workflow to n8n workflow JSON
    ExportN8n(ExportN8nWorkflowArgs),
    /// Run one scheduler daemon evaluation without starting the TUI
    SchedulerDaemon(SchedulerDaemonArgs),
    /// Inspect and explicitly close durable scheduled occurrences
    SchedulerOccurrences(SchedulerOccurrencesCommandArgs),
    /// Inspect persisted triggers and trigger run history
    Triggers(TriggersCommandArgs),
    /// Listen for persisted webhook trigger HTTP requests
    WebhookListen(WebhookListenArgs),
    /// Diagnose local operator configuration and readiness
    Doctor(DoctorCommandArgs),
    /// Manage durable multi-run agent orchestrations
    Orchestration(OrchestrationCommandArgs),
    /// Manage durable projected role-protocol sessions
    Protocol(lattice::protocol_cli::CommandArgs),
    /// Inspect and decide durable workflow approvals
    Approvals(lattice::workflow::gate::cli::CommandArgs),
    /// Inspect saved workflows or resume a durably suspended workflow
    Workflow(WorkflowCommandArgs),
    /// Run fixed guarded-round discovery, probe, and progress adapters
    Guarded(lattice::guarded::CommandArgs),
    /// Execute or reconcile one exact coordinator-admitted coding attempt
    ImplementationAttempt(lattice::implementation_attempt::cli::CommandArgs),
    /// Serve a VM-bound attempt's forwarded model requests on the host
    ModelGateway(lattice::model_gateway::CommandArgs),
    /// Prepare, promote, roll back and pin immutable agent revisions
    AgentRevision(lattice::agent_revision::CommandArgs),
    /// Inspect identity-bound agent evaluations and durable trial state
    Evaluation(lattice::agent_evaluation::cli::CommandArgs),
    /// Inspect, plan, run, and promote typed operation contracts
    Operation(lattice::operation::cli::CommandArgs),
    /// Inspect and manage immutable versioned operation data
    OperationData(lattice::operation_data::cli::CommandArgs),
    /// Inspect, lock, install, run, and diagnose content-addressed operation packs
    Pack(lattice::operation_pack::cli::CommandArgs),
    /// Compile or compare inert Cairn workflow intent without execution authority
    WorkflowIntent(lattice::workflow::intent::cli::Args),
    /// Inspect and edit durable author-source revisions without running workloads
    Authoring(lattice::authoring::cli::Args),
    /// Advance an exactly bound artifact-backed Aspen render operation
    Render(lattice::render::cli::Args),
}

#[derive(clap::Args, Debug)]
struct RunCommandArgs {
    /// Saved workflow name to run
    workflow: String,

    /// Output format for the run summary
    #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
    output: RunOutputFormat,

    #[command(flatten)]
    input: InputArgs,

    /// Explicitly authorize local effectful node execution (shell, file, network) for this workflow revision and run
    #[arg(long)]
    allow_local_effects: bool,

    /// Explicit runtime environment variable overrides (KEY=VAL), repeatable
    #[arg(long = "env", value_name = "KEY=VAL")]
    env: Vec<String>,
}

/// Typed inputs for a saved workflow retained from a parameterized workflow-template bundle.
#[derive(clap::Args, Debug)]
struct InputArgs {
    /// Typed input NAME=VALUE for a declared parameter; repeatable
    #[arg(long = "input", value_name = "NAME=VALUE")]
    inputs: Vec<String>,

    /// JSON object of typed inputs; a name may appear only once across both sources
    #[arg(long, value_name = "PATH")]
    input_file: Option<PathBuf>,
}

/// Raw inputs read before any store is opened, and the catalog to bind them through.
struct ReadInputs<'a> {
    catalog_root: &'a Path,
    raw: std::collections::BTreeMap<String, lattice::workflow_template::inputs::RawInput>,
}

impl InputArgs {
    /// Read the inputs, or `None` when no input flag was given.
    fn read<'a>(&self, catalog_root: &'a Path) -> Result<Option<ReadInputs<'a>>, lattice::workflow_template::Error> {
        let request = lattice::workflow_template::InputRequest {
            cli: &self.inputs,
            file: self.input_file.as_deref(),
        };
        if !request.is_present() {
            return Ok(None);
        }
        let raw = request.read()?;
        Ok(Some(ReadInputs { catalog_root, raw }))
    }
}

#[derive(clap::Args, Debug)]
struct WorkflowCommandArgs {
    #[command(subcommand)]
    command: WorkflowCliCommand,
}

#[derive(Subcommand, Debug)]
enum WorkflowCliCommand {
    /// List saved workflows in the store
    List {
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Show a saved workflow's exact workflow_revision hash, nodes, and edges
    Show {
        name: String,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Forward additional workflow subcommands (such as `resume`)
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Parser, Debug)]
#[command(name = "workflow")]
struct WorkflowResumeParser {
    #[command(flatten)]
    args: lattice::workflow::gate::cli::ResumeGroupArgs,
}

#[derive(clap::Args, Debug)]
struct RunsCommandArgs {
    #[command(subcommand)]
    command: RunsCliCommand,
}

#[derive(Subcommand, Debug)]
enum RunsCliCommand {
    /// Show one persisted run through a content-omitting evidence report
    Show {
        run_id: u64,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Explicitly repair an existing redb store after an unclean writer exit
    Repair,
}

#[derive(clap::Args, Debug)]
struct AuthorityCommandArgs {
    #[command(subcommand)]
    command: AuthorityCliCommand,
}

#[derive(Subcommand, Debug)]
enum AuthorityCliCommand {
    /// Print exact workflow identities and required grants as JSON without executing it
    Inspect {
        /// Saved workflow name to inspect
        workflow_name: String,

        #[command(flatten)]
        input: InputArgs,
    },
}

#[derive(clap::Args, Debug)]
struct WorkflowExchangeCommandArgs {
    #[command(subcommand)]
    command: WorkflowExchangeCliCommand,
}

#[derive(Subcommand, Debug)]
enum WorkflowExchangeCliCommand {
    /// Serve one typed handler profile over its configured Unix socket
    Serve {
        /// Typed Nickel workflow exchange handler profile
        #[arg(long)]
        profile: PathBuf,
        /// `lattice.application-checkpoint-binding.v1` JSON enabling checkpoint publication and
        /// the restart of adopted executions on its route
        #[arg(long)]
        checkpoint_binding: Option<PathBuf>,
    },
}

#[derive(clap::Args, Debug)]
struct ExportWorkflowArgs {
    /// Saved workflow name to export
    workflow: String,

    /// Author-source archive, or a Nickel file with --expanded
    output: PathBuf,

    /// Export the expanded materialized workflow instead of retained author source
    #[arg(long)]
    expanded: bool,
}

#[derive(clap::Args, Debug)]
struct ImportWorkflowArgs {
    /// Nickel workflow file to import
    path: PathBuf,
    /// Compile captured modules with the selected native graph-construction target.
    #[arg(long)]
    construction: bool,
    /// Additional explicitly captured relative modules (no ambient import resolution).
    #[arg(long, requires = "construction")]
    member: Vec<String>,
}

#[derive(clap::Args, Debug)]
struct ImportN8nWorkflowArgs {
    /// n8n workflow JSON file to import
    path: PathBuf,

    /// Mapping report JSON file to write
    #[arg(long)]
    report: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
struct ExportN8nWorkflowArgs {
    /// Saved workflow name to export
    workflow: String,

    /// n8n workflow JSON file to write
    output: PathBuf,

    /// Mapping report JSON file to write
    #[arg(long)]
    report: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
struct SchedulerDaemonArgs {
    /// Explicit current time for deterministic daemon evaluation
    #[arg(long)]
    now_epoch_ms: Option<i64>,
}

#[derive(clap::Args, Debug)]
struct SchedulerOccurrencesCommandArgs {
    #[command(subcommand)]
    command: SchedulerOccurrenceCliCommand,
}

#[derive(Subcommand, Debug)]
enum SchedulerOccurrenceCliCommand {
    /// List bounded durable occurrence state without workflow content
    List {
        #[arg(long, default_value_t = DEFAULT_SCHEDULE_OCCURRENCE_LIMIT)]
        limit: u64,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Show one durable occurrence by its BLAKE3 identity
    Show {
        identity: String,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Reconcile one pending occurrence from exact owned terminal run evidence
    Recover {
        identity: String,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Explicitly perform the one bounded retry despite duplicate-effect risk
    Retry {
        identity: String,
        #[arg(long)]
        acknowledge_duplicate_risk: bool,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Close one pending occurrence without inventing its unknown outcome
    Abandon {
        identity: String,
        #[arg(long)]
        acknowledge_unknown_outcome: bool,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
}

#[derive(clap::Args, Debug)]
struct TriggersCommandArgs {
    #[command(subcommand)]
    command: TriggerCliCommand,
}

#[derive(clap::Args, Debug)]
struct WebhookListenArgs {
    /// Bind address for the webhook HTTP listener
    #[arg(long, default_value = webhooks::DEFAULT_BIND_ADDR)]
    bind: String,

    /// Validate listener inputs and exit without binding a socket
    #[arg(long)]
    dry_run: bool,

    /// Maximum accepted request body size in bytes
    #[arg(long, default_value_t = webhooks::DEFAULT_MAX_BODY_BYTES)]
    max_body_bytes: usize,
}

#[derive(clap::Args, Debug)]
struct OrchestrationCommandArgs {
    #[command(subcommand)]
    command: OrchestrationCliCommand,
}

#[derive(Subcommand, Debug)]
enum OrchestrationCliCommand {
    /// Validate a typed Nickel orchestration definition
    Validate {
        path: PathBuf,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Start a validated orchestration and execute its first round
    Start {
        path: PathBuf,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Inspect one persisted orchestration instance
    Status {
        instance: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Pause new orchestration dispatch
    Pause {
        instance: String,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Resume a paused orchestration
    Resume {
        instance: String,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Request orchestration cancellation
    Cancel {
        instance: String,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Approve a hash-bound Nickel proposal and execute its successor round
    Approve {
        instance: String,
        proposal: PathBuf,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Reject a pending proposal
    Reject {
        instance: String,
        proposal_id: String,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Replay persisted orchestration events without executing effects
    Replay {
        instance: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Reconcile a pending dispatch against persisted run history
    Recover {
        instance: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Retry an exact observed terminal failure under immutable policy and budget bounds
    Retry {
        instance: String,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
    /// Fail a cancelled, locally unobserved dispatch without retrying its effect
    Abandon {
        instance: String,
        #[arg(long)]
        actor: String,
        #[arg(long, value_enum, default_value_t = OrchestrationOutputFormat::Text)]
        output: OrchestrationOutputFormat,
    },
}

#[derive(clap::Args, Debug)]
struct DoctorCommandArgs {
    /// Output format for the doctor report
    #[arg(long, value_enum, default_value_t = DoctorOutputFormat::Text)]
    output: DoctorOutputFormat,
    /// Optional typed operation catalog to check
    #[arg(long)]
    operation_catalog: Option<PathBuf>,
    /// Optional data-only operation instances to check
    #[arg(long)]
    operation_instances: Option<PathBuf>,
    /// Optional exact Cairn pilot executor to check
    #[arg(long)]
    operation_executable: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum TriggerCliCommand {
    /// List persisted trigger definitions
    List,
    /// List recent trigger run history
    History {
        /// Maximum trigger run records to print
        #[arg(long, default_value_t = DEFAULT_TRIGGER_HISTORY_LIMIT)]
        limit: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum RunOutputFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum DoctorOutputFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum OrchestrationOutputFormat {
    Text,
    Json,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run_main().await {
        Ok(exit_code) => exit_code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run_main() -> Result<ExitCode, lattice::error::Error> {
    let args = Args::parse();

    let config_path = resolve_config_path(args.config.as_deref(), args.init);

    if args.init {
        setup_logging(args.verbose, None);
        init_config(&config_path)?;
        println!("Initialized config at {}", config_path.display());
        return Ok(ExitCode::SUCCESS);
    }

    if args.command.is_none() && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return Err(lattice::error::Error::Config {
            message: "interactive TUI requires terminal stdin and stdout; use a headless subcommand".to_string(),
        });
    }

    if let Some(CliCommand::Doctor(doctor_args)) = &args.command {
        setup_logging(args.verbose, None);
        return Ok(run_doctor_command(&config_path, doctor_args));
    }
    if let Some(CliCommand::ImplementationAttempt(attempt_args)) = &args.command {
        // Only a `run` of a repair-policy request reads the configuration,
        // for its operator effect-authority profile.
        return lattice::implementation_attempt::cli::run_command(attempt_args, &config_path)
            .await
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message });
    }
    if let Some(CliCommand::ModelGateway(gateway_args)) = &args.command {
        return lattice::model_gateway::run_command(gateway_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message });
    }
    if let Some(CliCommand::AgentRevision(revision_args)) = &args.command {
        return lattice::agent_revision::run_command(revision_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message });
    }
    if let Some(CliCommand::WorkflowIntent(intent_args)) = &args.command {
        return lattice::workflow::intent::cli::run(intent_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message });
    }
    if let Some(CliCommand::Guarded(guarded_args)) = &args.command {
        setup_logging(args.verbose, None);
        return lattice::guarded::run_command(guarded_args).map_err(|error| lattice::error::Error::Config {
            message: error.to_string(),
        });
    }

    let app_config = config::load_app_config(&config_path)?;

    if let Some(CliCommand::Runs(runs_args)) = &args.command {
        setup_logging(args.verbose, Some(&app_config.data_dir));
        return Ok(run_runs_command(&app_config, runs_args));
    }
    if let Some(CliCommand::Authority(authority_args)) = &args.command {
        return Ok(run_authority_command(&app_config, &workflow_templates_root(&config_path), authority_args));
    }
    if let Some(CliCommand::Operation(operation_args)) = &args.command {
        setup_logging(args.verbose, Some(&app_config.data_dir));
        return Ok(lattice::operation::cli::run(&app_config, operation_args));
    }
    if let Some(CliCommand::OperationData(operation_data_args)) = &args.command {
        setup_logging(args.verbose, Some(&app_config.data_dir));
        return Ok(lattice::operation_data::cli::run(&app_config, operation_data_args));
    }
    if let Some(CliCommand::Pack(pack_args)) = &args.command {
        setup_logging(args.verbose, Some(&app_config.data_dir));
        return Ok(lattice::operation_pack::cli::run(&app_config, pack_args));
    }
    if let Some(CliCommand::Render(render_args)) = &args.command {
        return Ok(lattice::render::cli::run(&app_config, render_args));
    }
    if let Some(CliCommand::Authoring(authoring_args)) = &args.command {
        if matches!(&authoring_args.command, lattice::authoring::cli::Command::Draft(_)) {
            std::fs::create_dir_all(&app_config.data_dir).map_err(|source| lattice::error::Error::Io { source })?;
        }
        return lattice::authoring::cli::run(&config::store_path(&app_config.data_dir), authoring_args)
            .map(|()| ExitCode::SUCCESS)
            .map_err(|message| lattice::error::Error::Config { message });
    }

    if let Err(e) = std::fs::create_dir_all(&app_config.data_dir) {
        tracing::warn!(error = %e, "failed to create data dir");
    }
    setup_logging(args.verbose, Some(&app_config.data_dir));

    info!(config = ?config_path, data_dir = ?app_config.data_dir, "starting lattice");

    match args.command {
        Some(CliCommand::Run(run_args)) => {
            Ok(run_headless_command(&app_config, &workflow_templates_root(&config_path), &run_args).await)
        }
        Some(CliCommand::Runs(_)) => unreachable!("runs command returns before data-directory side effects"),
        Some(CliCommand::Authority(_)) => {
            unreachable!("authority inspection returns before data-directory side effects")
        }
        Some(CliCommand::WorkflowExchange(exchange_args)) => {
            Ok(run_workflow_exchange_command(&app_config, &exchange_args))
        }
        Some(CliCommand::ApplicationCheckpoint(checkpoint_args)) => {
            Ok(lattice::checkpoint::cli::run(&app_config, &checkpoint_args))
        }
        Some(CliCommand::Export(export_args)) => Ok(export_workflow_command(&app_config, &export_args)),
        Some(CliCommand::Import(import_args)) => Ok(import_workflow_command(&app_config, &import_args)),
        Some(CliCommand::ImportN8n(import_args)) => Ok(import_n8n_workflow_command(&app_config, &import_args)),
        Some(CliCommand::ExportN8n(export_args)) => Ok(export_n8n_workflow_command(&app_config, &export_args)),
        Some(CliCommand::SchedulerDaemon(scheduler_args)) => {
            run_scheduler_daemon_once(&app_config, &scheduler_args).await
        }
        Some(CliCommand::SchedulerOccurrences(occurrence_args)) => {
            Ok(run_scheduler_occurrences_command(&app_config, &occurrence_args).await)
        }
        Some(CliCommand::Triggers(trigger_args)) => Ok(run_triggers_command(&app_config, &trigger_args)),
        Some(CliCommand::WebhookListen(webhook_args)) => {
            Ok(run_webhook_listener_command(&app_config, &webhook_args).await)
        }
        Some(CliCommand::Doctor(_)) => unreachable!("doctor command returns before app config side effects"),
        Some(CliCommand::Orchestration(orchestration_args)) => {
            Ok(run_orchestration_command(&app_config, &orchestration_args).await)
        }
        Some(CliCommand::Protocol(protocol_args)) => Ok(run_protocol_command(&app_config, &protocol_args)),
        Some(CliCommand::Approvals(approval_args)) => {
            Ok(lattice::workflow::gate::cli::run_approvals(&app_config, &approval_args))
        }
        Some(CliCommand::Workflow(workflow_args)) => Ok(run_workflow_command(&app_config, &workflow_args).await),
        Some(CliCommand::Evaluation(evaluation_args)) => {
            Ok(lattice::agent_evaluation::cli::run(&app_config, &evaluation_args))
        }
        Some(CliCommand::Operation(_)) => {
            unreachable!("operation command returns before generic data-directory side effects")
        }
        Some(CliCommand::OperationData(_)) => {
            unreachable!("operation data command returns before generic data-directory side effects")
        }
        Some(CliCommand::Pack(_)) => {
            unreachable!("operation pack command returns before generic data-directory side effects")
        }
        Some(CliCommand::Guarded(_)) => unreachable!("guarded command returns before app config side effects"),
        Some(CliCommand::ImplementationAttempt(_)) => {
            unreachable!("implementation attempt returns before app config side effects")
        }
        Some(CliCommand::ModelGateway(_)) => {
            unreachable!("model gateway returns before app config side effects")
        }
        Some(CliCommand::AgentRevision(_)) => {
            unreachable!("agent revision command returns before app config side effects")
        }
        Some(CliCommand::WorkflowIntent(_) | CliCommand::Authoring(_) | CliCommand::Render(_)) => {
            unreachable!("specialized command returns before generic data-directory side effects")
        }
        None => {
            let config_root = config_path.parent().unwrap_or_else(|| std::path::Path::new("."));
            let templates_dir = config_root.join("templates");
            let workflow_templates_dir = config_root.join("workflow-templates");
            let template_load = config::load_node_templates_with_diagnostics(&templates_dir);
            let workflow_template_catalog =
                lattice::workflow_template::load_catalog(&workflow_templates_dir).map_err(|error| {
                    lattice::error::Error::Config {
                        message: error.to_string(),
                    }
                })?;
            let mut app = State::new(app_config);
            app.set_node_templates(template_load.templates);
            app.set_workflow_templates(workflow_template_catalog.bundles);
            for diagnostic in template_load.diagnostics {
                app.output.push_line(&format!(
                    "Template diagnostic {}: {}",
                    diagnostic.path.display(),
                    diagnostic.message
                ));
            }
            for diagnostic in workflow_template_catalog.diagnostics {
                app.output.push_line(&format!(
                    "Workflow-template diagnostic {} {}: {}",
                    diagnostic.bundle,
                    diagnostic.code.as_str(),
                    diagnostic.message,
                ));
            }
            app.run_tui().await.map_err(|e| lattice::error::Error::Io { source: e })?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[cfg(unix)]
const PRIVATE_LOG_FILE_MODE: u32 = 0o600;

fn resolve_log_file_path(data_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os(LOG_FILE_ENV).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(override_path));
    }
    data_dir.filter(|dir| dir.is_dir()).map(|dir| dir.join(LOG_FILE_NAME))
}

fn open_log_file(log_path: &Path) -> std::io::Result<std::fs::File> {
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

// r[impl n8nclone.operator_diagnostics.doctor_command]
fn run_doctor_command(config_path: &Path, args: &DoctorCommandArgs) -> ExitCode {
    let facts = collect_doctor_facts(config_path, args);
    let report = doctor::evaluate(&facts);
    let rendered = match args.output {
        DoctorOutputFormat::Text => doctor::render_text(&report),
        DoctorOutputFormat::Json => doctor::render_json(&report),
    };
    if let Err(error) = write_stdout_and_flush(&rendered) {
        eprintln!("Doctor failed: {error}");
        return ExitCode::FAILURE;
    }
    if doctor::has_fatal(&report) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn load_app_config_checked_for_doctor(config_path: &Path) -> Result<config::AppConfig, String> {
    if !config_path.exists() {
        return Err("config file not found".to_string());
    }
    let value =
        lattice::nickel::evaluate_file(config_path).map_err(|error| format!("Nickel config failed: {error}"))?;
    let mut app_config: config::AppConfig =
        serde_json::from_value(value).map_err(|_| "Nickel config schema decode failed".to_string())?;
    app_config.data_dir = config::normalize_data_dir(app_config.data_dir, config_path);
    app_config.validated_credential_hosts().map_err(|error| error.code().to_string())?;
    Ok(app_config)
}

// r[impl n8nclone.operator_diagnostics.doctor_checks]
fn collect_doctor_facts(config_path: &Path, args: &DoctorCommandArgs) -> doctor::Facts {
    let mut checks = Vec::new();
    let app_config = match load_app_config_checked_for_doctor(config_path) {
        Ok(app_config) => {
            checks.push(doctor::Fact::healthy(
                doctor::CHECK_CONFIG,
                format!("config loaded from {}", config_path.display()),
            ));
            app_config
        }
        Err(error) => {
            checks.push(
                doctor::Fact::fatal(doctor::CHECK_CONFIG, error)
                    .with_remediation("run `lattice --init --config <path>` or fix the Nickel config"),
            );
            return doctor::Facts::new(checks);
        }
    };

    collect_operation_doctor_facts(args, &mut checks);
    let store_path = config::store_path(&app_config.data_dir);
    if !store_path.exists() {
        checks.push(
            doctor::Fact::fatal(doctor::CHECK_STORE, format!("store database not found: {}", store_path.display()))
                .with_remediation("import or run a workflow to initialize the configured store"),
        );
        return doctor::Facts::new(checks);
    }

    let store = match Store::new(&store_path) {
        Ok(store) => {
            checks
                .push(doctor::Fact::healthy(doctor::CHECK_STORE, format!("store opened at {}", store_path.display())));
            store
        }
        Err(error) => {
            checks.push(
                doctor::Fact::fatal(doctor::CHECK_STORE, format!("store open failed: {error}"))
                    .with_remediation("check store path permissions and redb file integrity"),
            );
            return doctor::Facts::new(checks);
        }
    };

    collect_workflow_doctor_facts(&store, &app_config, &mut checks);
    let triggers = collect_trigger_doctor_facts(&store, &mut checks);
    collect_credential_doctor_facts(&app_config, &triggers, &mut checks);
    collect_webhook_listener_doctor_facts(&triggers, &mut checks);
    doctor::Facts::new(checks)
}

fn collect_operation_doctor_facts(args: &DoctorCommandArgs, checks: &mut Vec<doctor::Fact>) {
    let (catalog, instances, executable) = match (
        args.operation_catalog.as_deref(),
        args.operation_instances.as_deref(),
        args.operation_executable.as_deref(),
    ) {
        (None, None, None) => return,
        (Some(catalog), Some(instances), Some(executable)) => (catalog, instances, executable),
        _ => {
            checks.push(
                doctor::Fact::fatal(
                    doctor::CHECK_OPERATION_CONTRACTS,
                    "operation readiness needs a catalog, instances, and executable",
                )
                .with_remediation("supply all three operation readiness paths"),
            );
            return;
        }
    };
    match lattice::operation::readiness::inspect(catalog, instances, executable) {
        Ok(report) => checks.push(doctor::Fact::healthy(
            doctor::CHECK_OPERATION_CONTRACTS,
            format!(
                "operation catalog and Cairn pilot are ready: {} types, {} instances, {} credential references",
                report.type_count, report.instance_count, report.credential_reference_count
            ),
        )),
        Err(error) => checks.push(
            doctor::Fact::fatal(doctor::CHECK_OPERATION_CONTRACTS, format!("operation readiness failed: {error}"))
                .with_remediation("fix operation catalog, instance, root, executor, or credential-reference facts"),
        ),
    }
}

// r[impl n8nclone.operator_diagnostics.doctor_checks.config_store]
fn collect_workflow_doctor_facts(store: &Store, app_config: &config::AppConfig, checks: &mut Vec<doctor::Fact>) {
    let workflow_names = match store.list_workflows() {
        Ok(workflow_names) => workflow_names,
        Err(error) => {
            checks.push(
                doctor::Fact::fatal(doctor::CHECK_WORKFLOWS, format!("workflow listing failed: {error}"))
                    .with_remediation("check store integrity"),
            );
            return;
        }
    };
    let registry = if app_config.credential_providers.is_empty() {
        None
    } else {
        match app_config.credential_registry(&[], std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))) {
            Ok(registry) => Some(registry),
            Err(error) => {
                checks.push(
                    doctor::Fact::fatal(
                        doctor::CHECK_WORKFLOWS,
                        format!("credential provider setup failed: {}", error.code()),
                    )
                    .with_remediation("fix credential_providers and credential_hosts configuration"),
                );
                return;
            }
        }
    };
    let mut fatal_diagnostic_count = 0usize;
    for workflow_name in &workflow_names {
        match store.load_workflow(workflow_name) {
            Ok(Some(workflow)) => {
                let diagnostics = match &registry {
                    Some(registry) => {
                        workflow_validation::validate_workflow_with_credential_registry(&workflow, registry)
                    }
                    None => workflow_validation::validate_workflow(&workflow),
                };
                if workflow_validation::has_fatal_diagnostics(&diagnostics) {
                    fatal_diagnostic_count += diagnostics.len();
                }
            }
            Ok(None) => {
                checks.push(
                    doctor::Fact::fatal(
                        doctor::CHECK_WORKFLOWS,
                        format!("workflow disappeared while checking: {workflow_name}"),
                    )
                    .with_remediation("rerun doctor or inspect the store"),
                );
            }
            Err(error) => {
                checks.push(
                    doctor::Fact::fatal(
                        doctor::CHECK_WORKFLOWS,
                        format!("workflow load failed for {workflow_name}: {error}"),
                    )
                    .with_remediation("inspect or re-import the workflow"),
                );
            }
        }
    }
    if fatal_diagnostic_count == 0 {
        checks.push(doctor::Fact::healthy(
            doctor::CHECK_WORKFLOWS,
            format!("{} workflows validated", workflow_names.len()),
        ));
    } else {
        checks.push(
            doctor::Fact::fatal(
                doctor::CHECK_WORKFLOWS,
                format!("workflow validation found {fatal_diagnostic_count} fatal diagnostics"),
            )
            .with_remediation("run workflow validation or re-import invalid workflows"),
        );
    }
}

fn collect_trigger_doctor_facts(store: &Store, checks: &mut Vec<doctor::Fact>) -> Vec<TriggerDefinition> {
    match store.list_triggers() {
        Ok(triggers) => triggers,
        Err(error) => {
            checks.push(
                doctor::Fact::fatal(doctor::CHECK_WEBHOOK_LISTENER, format!("trigger listing failed: {error}"))
                    .with_remediation("check store trigger table integrity"),
            );
            Vec::new()
        }
    }
}

// r[impl n8nclone.operator_diagnostics.doctor_checks.credentials]
fn collect_credential_doctor_facts(
    app_config: &config::AppConfig,
    triggers: &[TriggerDefinition],
    checks: &mut Vec<doctor::Fact>,
) {
    let secret_refs = webhooks::secret_refs(triggers);
    let registry =
        match app_config.credential_registry(&[], std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))) {
            Ok(registry) => registry,
            Err(error) => {
                checks.push(
                    doctor::Fact::fatal(
                        doctor::CHECK_CREDENTIALS,
                        format!("credential provider configuration failed: {}", error.code()),
                    )
                    .with_remediation("fix credential_providers and credential_hosts configuration"),
                );
                return;
            }
        };
    let missing_env_count = secret_refs
        .iter()
        .filter(|secret_ref| secret_ref.provider == ENV_CREDENTIAL_PROVIDER_ID)
        .filter(|secret_ref| std::env::var_os(&secret_ref.key).is_none())
        .count();
    let mut unsupported_provider_count = 0usize;
    for secret_ref in secret_refs.iter().filter(|secret_ref| secret_ref.provider != ENV_CREDENTIAL_PROVIDER_ID) {
        if registry.validate_secret_ref(secret_ref).is_ok() {
            let _probe = registry.probe(secret_ref);
        } else {
            unsupported_provider_count += 1;
        }
    }

    if secret_refs.is_empty() {
        checks
            .push(doctor::Fact::healthy(doctor::CHECK_CREDENTIALS, "no credential-backed webhook triggers configured"));
    } else if missing_env_count == 0 && unsupported_provider_count == 0 {
        checks.push(doctor::Fact::healthy(
            doctor::CHECK_CREDENTIALS,
            format!("{} credential references are reachable", secret_refs.len()),
        ));
    } else {
        checks.push(
            doctor::Fact::fatal(
                doctor::CHECK_CREDENTIALS,
                format!(
                    "credential readiness failed: {missing_env_count} missing env refs, {unsupported_provider_count} unsupported providers"
                ),
            )
            .with_remediation("set required environment variables or configure a supported provider"),
        );
    }
}

// r[impl n8nclone.operator_diagnostics.doctor_checks.webhook_listener]
fn collect_webhook_listener_doctor_facts(triggers: &[TriggerDefinition], checks: &mut Vec<doctor::Fact>) {
    let enabled_webhook_count = webhooks::enabled_trigger_count(triggers);
    if enabled_webhook_count == 0 {
        checks.push(doctor::Fact::healthy(
            doctor::CHECK_WEBHOOK_LISTENER,
            "no enabled webhook triggers require listener startup",
        ));
    } else {
        checks.push(doctor::Fact::healthy(
            doctor::CHECK_WEBHOOK_LISTENER,
            format!("{enabled_webhook_count} enabled webhook triggers are ready for listener dry-run"),
        ));
    }
}

// r[impl lattice.agent_orchestration.cli]
async fn run_orchestration_command(app_config: &config::AppConfig, args: &OrchestrationCommandArgs) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => return orchestration_failure(&error),
    };
    match &args.command {
        OrchestrationCliCommand::Validate { path, output } => {
            let definition = match orchestration::load_definition_nickel_file(path) {
                Ok(definition) => definition,
                Err(error) => return orchestration_failure(&error.to_string()),
            };
            match orchestration::validate_definition_in_store(&store, &definition) {
                Ok(report) => {
                    let valid = report.valid();
                    if render_orchestration_validation(&report, *output).is_err() || !valid {
                        ExitCode::FAILURE
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => orchestration_failure(&error.to_string()),
            }
        }
        OrchestrationCliCommand::Start { path, actor, output } => {
            let definition = match orchestration::load_definition_nickel_file(path) {
                Ok(definition) => definition,
                Err(error) => return orchestration_failure(&error.to_string()),
            };
            match orchestration::start_with_app_config(&store, definition, actor, app_config).await {
                Ok(instance) => render_orchestration_instance(&instance, *output),
                Err(error) => orchestration_failure(&error.to_string()),
            }
        }
        OrchestrationCliCommand::Status { instance, output } => match orchestration::load_instance(&store, instance) {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Pause {
            instance,
            actor,
            output,
        } => match orchestration::pause(&store, instance, actor) {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Resume {
            instance,
            actor,
            output,
        } => match orchestration::resume(&store, instance, actor) {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Cancel {
            instance,
            actor,
            output,
        } => match orchestration::cancel(&store, instance, actor) {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Approve {
            instance,
            proposal,
            actor,
            output,
        } => {
            let proposal = match orchestration::load_proposal_nickel_file(proposal) {
                Ok(proposal) => proposal,
                Err(error) => return orchestration_failure(&error.to_string()),
            };
            match orchestration::approve_with_app_config(&store, orchestration::AppConfigApproval {
                instance_id: instance.clone(),
                proposal,
                actor: actor.clone(),
                app_config,
            })
            .await
            {
                Ok(instance) => render_orchestration_instance(&instance, *output),
                Err(error) => orchestration_failure(&error.to_string()),
            }
        }
        OrchestrationCliCommand::Reject {
            instance,
            proposal_id,
            actor,
            output,
        } => match orchestration::reject(&store, instance, proposal_id, actor) {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Replay { instance, output } => match orchestration::replay(&store, instance) {
            Ok(report) => match output {
                OrchestrationOutputFormat::Text => {
                    let rendered = format!("replay valid\n{}\n", orchestration::render_status_text(&report.instance));
                    render_orchestration_output(&rendered)
                }
                OrchestrationOutputFormat::Json => render_orchestration_json(&report),
            },
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Recover { instance, output } => {
            match orchestration::recover_pending(&store, instance) {
                Ok(outcome) => match output {
                    OrchestrationOutputFormat::Text => render_orchestration_output(&format!("{outcome:?}\n")),
                    OrchestrationOutputFormat::Json => render_orchestration_json(&outcome),
                },
                Err(error) => orchestration_failure(&error.to_string()),
            }
        }
        OrchestrationCliCommand::Retry {
            instance,
            actor,
            output,
        } => match orchestration::retry_with_app_config(
            &store,
            orchestration::RetryRequest {
                instance_id: instance,
                actor,
            },
            app_config,
        )
        .await
        {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
        OrchestrationCliCommand::Abandon {
            instance,
            actor,
            output,
        } => match orchestration::abandon_pending(&store, orchestration::AbandonPendingRequest {
            instance_id: instance,
            actor,
        }) {
            Ok(instance) => render_orchestration_instance(&instance, *output),
            Err(error) => orchestration_failure(&error.to_string()),
        },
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

/// The `workflow-templates/` catalog next to `config.ncl`.
fn workflow_templates_root(config_path: &Path) -> PathBuf {
    config_path.parent().unwrap_or_else(|| Path::new(".")).join("workflow-templates")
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
fn run_authority_command(app_config: &config::AppConfig, catalog_root: &Path, args: &AuthorityCommandArgs) -> ExitCode {
    let AuthorityCliCommand::Inspect { workflow_name, input } = &args.command;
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

fn run_runs_command(app_config: &config::AppConfig, args: &RunsCommandArgs) -> ExitCode {
    match &args.command {
        RunsCliCommand::Show { run_id, output } => run_show_command(app_config, *run_id, *output),
        RunsCliCommand::Repair => run_repair_command(app_config),
    }
}

const RUN_DETAILS_TABLE: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("run_details");

fn classify_redacted_error_code(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    if lower.contains("authorityunavailable") || lower.contains("authority-unavailable") {
        "authority_unavailable"
    } else if lower.contains("authoritydenied") || lower.contains("authority-denied") {
        "authority_denied"
    } else if lower.contains("unknownroot") || lower.contains("unknown-root") {
        "unknown_root"
    } else if lower.contains("invalidpath") || lower.contains("invalid-path") {
        "invalid_path"
    } else if lower.contains("adapterrejected") || lower.contains("adapter-rejected") {
        "adapter_rejected"
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "timeout"
    } else if lower.contains("exit") || lower.contains("non-zero") || lower.contains("nonzero") {
        "exit_nonzero"
    } else if lower.contains("validation")
        || lower.contains("invalid")
        || lower.contains("missing")
        || lower.contains("expression")
    {
        "validation_error"
    } else {
        "execution_error"
    }
}

fn load_run_node_error_codes_readonly(
    store_path: &Path,
    run_id: u64,
) -> std::collections::BTreeMap<u64, &'static str> {
    use redb::ReadableDatabase as _;
    let Ok(database) = redb::ReadOnlyDatabase::open(store_path) else {
        return std::collections::BTreeMap::new();
    };
    let Ok(transaction) = database.begin_read() else {
        return std::collections::BTreeMap::new();
    };
    let Ok(table) = transaction.open_table(RUN_DETAILS_TABLE) else {
        return std::collections::BTreeMap::new();
    };
    let Ok(Some(guard)) = table.get(run_id) else {
        return std::collections::BTreeMap::new();
    };
    let Ok(details) = serde_json::from_slice::<lattice::store::RunDetailRecord>(guard.value()) else {
        return std::collections::BTreeMap::new();
    };
    details
        .nodes
        .iter()
        .filter_map(|node| {
            node.error
                .as_deref()
                .map(|err| (node.node_id.0, classify_redacted_error_code(err)))
        })
        .collect()
}

fn enrich_run_inspection_json(
    report: &lattice::run::inspection::Report,
    error_codes: &std::collections::BTreeMap<u64, &'static str>,
) -> Result<String, serde_json::Error> {
    let mut value = serde_json::to_value(report)?;
    if let Some(nodes) = value
        .get_mut("details")
        .and_then(|details| details.get_mut("nodes"))
        .and_then(serde_json::Value::as_array_mut)
    {
        for node in nodes {
            if let Some(node_obj) = node.as_object_mut() {
                let code = node_obj
                    .get("node_id")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|id| error_codes.get(&id).copied());
                node_obj.insert(
                    "error_code".to_string(),
                    match code {
                        Some(code) => serde_json::Value::String(code.to_string()),
                        None => serde_json::Value::Null,
                    },
                );
            }
        }
    }
    serde_json::to_string_pretty(&value).map(|json| format!("{json}\n"))
}

fn enrich_run_inspection_text(
    rendered: String,
    error_codes: &std::collections::BTreeMap<u64, &'static str>,
) -> String {
    if error_codes.is_empty() {
        return rendered;
    }
    let mut output = String::with_capacity(rendered.len() + error_codes.len() * 32);
    for line in rendered.lines() {
        output.push_str(line);
        if let Some(rest) = line.strip_prefix("node ")
            && let Some(node_id_str) = rest.split_whitespace().next()
            && let Ok(node_id) = node_id_str.parse::<u64>()
            && let Some(code) = error_codes.get(&node_id)
        {
            output.push_str(&format!(" error_code={code}"));
        }
        output.push('\n');
    }
    output
}

// r[impl lattice.workflow_execution.safe_run_inspection]
fn run_show_command(app_config: &config::AppConfig, run_id: u64, output: RunOutputFormat) -> ExitCode {
    let store_path = config::store_path(&app_config.data_dir);
    let result = match lattice::run::shell::inspect_path(&store_path, lattice::engine::RunId(run_id)) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("Run inspection failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let error_codes = load_run_node_error_codes_readonly(&store_path, run_id);
    let rendered = match output {
        RunOutputFormat::Text => {
            enrich_run_inspection_text(lattice::run::inspection::render_text(&result), &error_codes)
        }
        RunOutputFormat::Json => match enrich_run_inspection_json(&result, &error_codes) {
            Ok(rendered) => rendered,
            Err(error) => {
                eprintln!("Run inspection failed: JSON render failed: {error}");
                return ExitCode::FAILURE;
            }
        },
    };
    if let Err(error) = write_stdout_and_flush(&rendered) {
        eprintln!("Run inspection failed: output failed: {error}");
        return ExitCode::FAILURE;
    }
    if result.valid {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// r[impl lattice.workflow_execution.run_store_recovery]
fn run_repair_command(app_config: &config::AppConfig) -> ExitCode {
    let store_path = config::store_path(&app_config.data_dir);
    let outcome = match lattice::run::shell::repair_path(&store_path) {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("Run store repair failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let receipt = match outcome {
        lattice::run::shell::RepairOutcome::Repaired => "Run evidence store recovery completed.\n",
        lattice::run::shell::RepairOutcome::AlreadyClean => "Run evidence store is already clean.\n",
    };
    if let Err(error) = write_stdout_and_flush(receipt) {
        eprintln!("Run store repair failed: output failed: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[derive(serde::Serialize)]
struct CliRunSummaryJson<'a> {
    #[serde(flatten)]
    summary: &'a headless::HeadlessRunSummary,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    error_codes: Vec<&'static str>,
}

fn parse_env_overrides(entries: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut parsed = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((key, value)) = entry.split_once('=') else {
            return Err("invalid --env argument: expected KEY=VAL".to_string());
        };
        if key.is_empty() || key.contains('\0') {
            return Err("invalid --env argument: key must be non-empty".to_string());
        }
        parsed.push((key.to_string(), value.to_string()));
    }
    Ok(parsed)
}

fn apply_env_overrides(workflow: &mut lattice::engine::Workflow, overrides: &[(String, String)]) {
    if overrides.is_empty() {
        return;
    }
    let updates: Vec<(lattice::engine::workflow::NodeId, lattice::engine::workflow::NodeConfig)> = workflow
        .graph
        .nodes()
        .filter_map(|node| {
            if let Some(lattice::engine::workflow::NodeConfig::Shell {
                command,
                cwd,
                env,
                timeout_secs,
                pipe_stdin,
            }) = workflow.node_config(node.id)
            {
                let mut merged_env = env.clone();
                for (key, value) in overrides {
                    merged_env.insert(key.clone(), value.clone());
                }
                Some((
                    node.id,
                    lattice::engine::workflow::NodeConfig::Shell {
                        command: command.clone(),
                        cwd: cwd.clone(),
                        env: merged_env,
                        timeout_secs: *timeout_secs,
                        pipe_stdin: *pipe_stdin,
                    },
                ))
            } else {
                None
            }
        })
        .collect();
    for (node_id, config) in updates {
        workflow.set_node_config(node_id, config);
    }
}

fn collect_redacted_run_error_codes(store: &Store, run_id: lattice::engine::RunId) -> Vec<&'static str> {
    let Ok(Some(details)) = store.load_run_details(run_id) else {
        return Vec::new();
    };
    let mut codes = std::collections::BTreeSet::new();
    for node in &details.nodes {
        if let Some(error) = node.error.as_deref() {
            codes.insert(classify_redacted_error_code(error));
        }
    }
    codes.into_iter().collect()
}

/// Admit inputs when any were read, then reserve the run; without inputs, the run path and
/// its records are unchanged. `None` means a failure was already reported.
async fn execute_headless_run(
    store: &Store,
    app_config: &config::AppConfig,
    args: &RunCommandArgs,
    inputs: Option<ReadInputs<'_>>,
    env_overrides: &[(String, String)],
) -> Option<Result<lattice::headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    if let Some(read) = inputs {
        // Every input check runs before a run id is reserved or any record is written.
        let admitted =
            lattice::workflow_template::admit_saved_inputs(store, &args.workflow, read.catalog_root, &read.raw)
                .inspect_err(|error| eprintln!("Run failed: {error}"))
                .ok()?;
        return Some(admitted.run_with_app_config(store, app_config).await);
    }
    let run_id = store.next_run_id().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
    if args.allow_local_effects || !env_overrides.is_empty() {
        let mut workflow = match store.load_workflow(&args.workflow) {
            Ok(Some(workflow)) => workflow,
            Ok(None) => {
                print_headless_run_error(&headless::HeadlessRunError::WorkflowNotFound(args.workflow.clone()));
                return None;
            }
            Err(error) => {
                eprintln!("Run failed: {error}");
                return None;
            }
        };
        apply_env_overrides(&mut workflow, env_overrides);
        let request = headless::SnapshotRunRequest {
            workflow: workflow.clone(),
            run_id,
            owner: lattice::store::RunOwner::Unscoped,
            agent_runtime: app_config.effective_agent_runtime(),
            cancellation: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        if args.allow_local_effects {
            let provider =
                match headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow(&workflow, run_id) {
                Ok(provider) => provider,
                Err(error) => {
                    eprintln!("Run failed: local authority binding failed: {error}");
                    return None;
                }
            };
            return Some(
                headless::run_workflow_snapshot_with_authority_provider_and_cancellation(store, request, &provider)
                    .await
                    .map(|outcome| outcome.summary),
            );
        }
        let provider = lattice::engine::effect::execution::UnavailableRunContextSource;
        return Some(
            headless::run_workflow_snapshot_with_authority_provider_and_cancellation(store, request, &provider)
                .await
                .map(|outcome| outcome.summary),
        );
    }
    Some(headless::run_saved_workflow_with_app_config(store, &args.workflow, run_id, app_config).await)
}

async fn run_headless_command(app_config: &config::AppConfig, catalog_root: &Path, args: &RunCommandArgs) -> ExitCode {
    let env_overrides = match parse_env_overrides(&args.env) {
        Ok(overrides) => overrides,
        Err(error) => {
            eprintln!("Run failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    // Read inputs before opening the store, so a refused input file never holds its lock.
    let inputs = match args.input.read(catalog_root) {
        Ok(inputs) => inputs,
        Err(error) => {
            eprintln!("Run failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Run failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Some(result) = execute_headless_run(&store, app_config, args, inputs, &env_overrides).await else {
        return ExitCode::FAILURE;
    };

    match result {
        Ok(summary) => {
            let error_codes = if summary.failures > 0 {
                collect_redacted_run_error_codes(&store, summary.run_id)
            } else {
                Vec::new()
            };
            match args.output {
                RunOutputFormat::Text => println!("{}", headless::render_run_summary_text(&summary)),
                RunOutputFormat::Json => {
                    let payload = CliRunSummaryJson {
                        summary: &summary,
                        error_codes: error_codes.clone(),
                    };
                    match serde_json::to_string(&payload) {
                        Ok(json) => println!("{json}"),
                        Err(error) => {
                            eprintln!("Run failed: {error}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
            if summary.failures > 0 && !error_codes.is_empty() {
                if error_codes.contains(&"authority_unavailable") {
                    eprintln!(
                        "Run failed (AuthorityUnavailable): effectful nodes require explicit authorization; re-run with --allow-local-effects to authorize local execution (error_codes={})",
                        error_codes.join(","),
                    );
                } else {
                    eprintln!("Run failed: error_codes={}", error_codes.join(","));
                }
            }
            process_result_to_exit_code(headless::process_result_for_summary(&summary))
        }
        Err(error) => {
            print_headless_run_error(&error);
            ExitCode::FAILURE
        }
    }
}

#[derive(serde::Serialize)]
struct WorkflowListEntry {
    name: String,
    workflow_revision: String,
    content_hash: String,
    node_count: usize,
    edge_count: usize,
}

#[derive(serde::Serialize)]
struct WorkflowShowNode {
    id: u64,
    label: String,
    kind: &'static str,
}

#[derive(serde::Serialize)]
struct WorkflowShowEdge {
    from_node: u64,
    from_port: u64,
    to_node: u64,
    to_port: u64,
}

#[derive(serde::Serialize)]
struct WorkflowShowReport {
    name: String,
    workflow_revision: String,
    content_hash: String,
    node_count: usize,
    edge_count: usize,
    nodes: Vec<WorkflowShowNode>,
    edges: Vec<WorkflowShowEdge>,
}

fn node_config_kind_label(config: &lattice::engine::workflow::NodeConfig) -> &'static str {
    match config {
        lattice::engine::workflow::NodeConfig::Shell { .. } => "shell",
        lattice::engine::workflow::NodeConfig::Http { .. } => "http",
        lattice::engine::workflow::NodeConfig::File { .. } => "file",
        lattice::engine::workflow::NodeConfig::ImageInput { .. } => "image_input",
        lattice::engine::workflow::NodeConfig::Agent(_) => "agent",
        lattice::engine::workflow::NodeConfig::Operation(_) => "operation",
        lattice::engine::workflow::NodeConfig::Condition(_) => "condition",
        lattice::engine::workflow::NodeConfig::Merge(_) => "merge",
        lattice::engine::workflow::NodeConfig::Subworkflow(_) => "subworkflow",
        lattice::engine::workflow::NodeConfig::Approval(_) => "approval",
    }
}

async fn run_workflow_command(app_config: &config::AppConfig, args: &WorkflowCommandArgs) -> ExitCode {
    match &args.command {
        WorkflowCliCommand::List { output } => run_workflow_list_command(app_config, *output),
        WorkflowCliCommand::Show { name, output } => run_workflow_show_command(app_config, name, *output),
        WorkflowCliCommand::External(raw_args) => {
            let argv = std::iter::once("workflow".to_string()).chain(raw_args.iter().cloned());
            match WorkflowResumeParser::try_parse_from(argv) {
                Ok(parsed) => lattice::workflow::gate::cli::run_resume(app_config, &parsed.args).await,
                Err(error) => {
                    let _ = error.print();
                    if error.exit_code() == 0 {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
            }
        }
    }
}

fn run_workflow_list_command(app_config: &config::AppConfig, output: RunOutputFormat) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Workflow list failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut names = match store.list_workflows() {
        Ok(names) => names,
        Err(error) => {
            eprintln!("Workflow list failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    names.sort();
    let mut entries = Vec::with_capacity(names.len());
    for name in names {
        let workflow = match store.load_workflow(&name) {
            Ok(Some(workflow)) => workflow,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("Workflow list failed for '{name}': {error}");
                return ExitCode::FAILURE;
            }
        };
        let revision = match orchestration::workflow_revision(&workflow) {
            Ok(revision) => revision,
            Err(error) => {
                eprintln!("Workflow list failed for '{name}': {error}");
                return ExitCode::FAILURE;
            }
        };
        let content_hash = revision.content_hash.to_string();
        entries.push(WorkflowListEntry {
            name: workflow.meta.name,
            workflow_revision: format!("blake3:{content_hash}"),
            content_hash,
            node_count: workflow.graph.node_count(),
            edge_count: workflow.graph.edges().len(),
        });
    }
    match output {
        RunOutputFormat::Text => {
            if entries.is_empty() {
                println!("No saved workflows");
            } else {
                for entry in &entries {
                    println!(
                        "{} | {} | {} nodes | {} edges",
                        entry.name, entry.workflow_revision, entry.node_count, entry.edge_count,
                    );
                }
            }
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(&entries) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Workflow list failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run_workflow_show_command(app_config: &config::AppConfig, name: &str, output: RunOutputFormat) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Workflow show failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let workflow = match store.load_workflow(name) {
        Ok(Some(workflow)) => workflow,
        Ok(None) => {
            eprintln!("Workflow show failed: workflow not found: {name}");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Workflow show failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let revision = match orchestration::workflow_revision(&workflow) {
        Ok(revision) => revision,
        Err(error) => {
            eprintln!("Workflow show failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let content_hash = revision.content_hash.to_string();
    let mut port_owners = std::collections::HashMap::new();
    let mut nodes: Vec<WorkflowShowNode> = workflow
        .graph
        .nodes()
        .map(|node| {
            for port in &node.input_ports {
                port_owners.insert(port.id, node.id.0);
            }
            for port in &node.output_ports {
                port_owners.insert(port.id, node.id.0);
            }
            WorkflowShowNode {
                id: node.id.0,
                label: node.label.clone(),
                kind: workflow
                    .node_config(node.id)
                    .map_or("unknown", node_config_kind_label),
            }
        })
        .collect();
    nodes.sort_by_key(|node| node.id);
    let edges: Vec<WorkflowShowEdge> = workflow
        .graph
        .edges()
        .iter()
        .map(|edge| WorkflowShowEdge {
            from_node: port_owners.get(&edge.source).copied().unwrap_or(0),
            from_port: edge.source.0,
            to_node: port_owners.get(&edge.target).copied().unwrap_or(0),
            to_port: edge.target.0,
        })
        .collect();
    let report = WorkflowShowReport {
        name: workflow.meta.name.clone(),
        workflow_revision: format!("blake3:{content_hash}"),
        content_hash,
        node_count: nodes.len(),
        edge_count: edges.len(),
        nodes,
        edges,
    };
    match output {
        RunOutputFormat::Text => {
            println!("name: {}", report.name);
            println!("workflow_revision: {}", report.workflow_revision);
            println!("content_hash: {}", report.content_hash);
            println!("nodes: {}", report.node_count);
            for node in &report.nodes {
                println!("  node {} | {} | {}", node.id, node.kind, node.label);
            }
            println!("edges: {}", report.edge_count);
            for edge in &report.edges {
                println!(
                    "  edge {}:{} -> {}:{}",
                    edge.from_node, edge.from_port, edge.to_node, edge.to_port,
                );
            }
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(&report) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Workflow show failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn print_headless_run_error(error: &headless::HeadlessRunError) {
    eprintln!("Run failed: {error}");
    if let headless::HeadlessRunError::Validation(diagnostics) = error {
        for diagnostic in diagnostics {
            eprintln!("  {}", workflow_validation::format_diagnostic(diagnostic));
        }
    }
}

// r[impl n8nclone.scheduling.daemon.run_due]
async fn run_scheduler_daemon_once(
    app_config: &config::AppConfig,
    args: &SchedulerDaemonArgs,
) -> Result<ExitCode, lattice::error::Error> {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Scheduler failed: {error}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let schedules = match store.list_schedules() {
        Ok(schedules) => schedules,
        Err(error) => {
            eprintln!("Scheduler failed: {error}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let now_epoch_ms = args.now_epoch_ms.unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let evaluation = scheduler::evaluate_due_runs(&schedules, now_epoch_ms, &std::collections::HashSet::new());

    for skipped in evaluation.skipped_runs {
        if skipped.reason == ScheduleSkipReason::MissedRunSkipped {
            update_schedule_next_run(&store, &skipped.schedule_id, skipped.next_run_epoch_ms);
        }
        let outcome = ScheduleDaemonOutcome::Skipped(skipped);
        println!("{}", scheduler::render_daemon_outcome(&outcome));
    }

    for plan in evaluation.due_runs {
        let resolution = match scheduler::shell::claim_due_occurrence(&store, &plan) {
            Ok(resolution) => resolution,
            Err(scheduler::shell::Error::MissingWorkflow(error)) => {
                update_schedule_next_run(&store, &plan.schedule_id, plan.next_run_epoch_ms);
                let outcome = schedule_error_outcome(&plan, error);
                println!("{}", scheduler::render_daemon_outcome(&outcome));
                continue;
            }
            Err(error) => {
                let outcome = schedule_error_outcome(&plan, error.to_string());
                println!("{}", scheduler::render_daemon_outcome(&outcome));
                continue;
            }
        };
        let occurrence = match resolution {
            scheduler::ScheduleOccurrenceClaimResolution::Inserted(occurrence) => occurrence,
            scheduler::ScheduleOccurrenceClaimResolution::Existing(occurrence) => {
                let outcome = ScheduleDaemonOutcome::Skipped(scheduler::SkippedScheduleRun {
                    schedule_id: plan.schedule_id.clone(),
                    workflow_name: plan.workflow_name.clone(),
                    reason: ScheduleSkipReason::OccurrenceAlreadyClaimed,
                    next_run_epoch_ms: occurrence.next_run_epoch_ms,
                });
                println!("{}", scheduler::render_daemon_outcome(&outcome));
                continue;
            }
            scheduler::ScheduleOccurrenceClaimResolution::StaleSchedule {
                current_next_run_epoch_ms,
            } => {
                let outcome = schedule_error_outcome(
                    &plan,
                    format!("schedule occurrence is stale at {current_next_run_epoch_ms}"),
                );
                println!("{}", scheduler::render_daemon_outcome(&outcome));
                continue;
            }
            scheduler::ScheduleOccurrenceClaimResolution::MissingSchedule => {
                let outcome = schedule_error_outcome(&plan, "schedule disappeared before occurrence claim".to_string());
                println!("{}", scheduler::render_daemon_outcome(&outcome));
                continue;
            }
        };
        let outcome = match scheduler::shell::execute_occurrence_with_app_config(&store, &occurrence, app_config).await
        {
            Ok(summary) => ScheduleDaemonOutcome::Started {
                schedule_id: plan.schedule_id.clone(),
                workflow_name: plan.workflow_name.clone(),
                summary: Box::new(summary),
                next_run_epoch_ms: plan.next_run_epoch_ms,
            },
            Err(error) => schedule_error_outcome(&plan, error.to_string()),
        };
        println!("{}", scheduler::render_daemon_outcome(&outcome));
    }

    Ok(ExitCode::SUCCESS)
}

fn schedule_error_outcome(plan: &scheduler::DueRunPlan, message: String) -> ScheduleDaemonOutcome {
    ScheduleDaemonOutcome::Error {
        schedule_id: plan.schedule_id.clone(),
        workflow_name: plan.workflow_name.clone(),
        message,
        next_run_epoch_ms: plan.next_run_epoch_ms,
    }
}

fn update_schedule_next_run(store: &Store, schedule_id: &str, next_run_epoch_ms: i64) {
    let Ok(Some(mut schedule)) = store.load_schedule(schedule_id) else {
        return;
    };
    schedule.next_run_epoch_ms = next_run_epoch_ms;
    if let Err(error) = store.save_schedule(&schedule) {
        eprintln!("Scheduler failed to update schedule {schedule_id}: {error}");
    }
}

// r[impl lattice.scheduling.scheduler_occurrence_admission]
async fn run_scheduler_occurrences_command(
    app_config: &config::AppConfig,
    args: &SchedulerOccurrencesCommandArgs,
) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => return scheduler_occurrence_failure(&error.to_string()),
    };
    match &args.command {
        SchedulerOccurrenceCliCommand::List { limit, output } => {
            if *limit == 0 || *limit > MAX_SCHEDULE_OCCURRENCE_LIMIT {
                return scheduler_occurrence_failure("occurrence list limit is outside the supported bound");
            }
            match store.list_schedule_occurrences(*limit) {
                Ok(occurrences) => render_schedule_occurrence_list(&occurrences, *output),
                Err(error) => scheduler_occurrence_failure(&error.to_string()),
            }
        }
        SchedulerOccurrenceCliCommand::Show { identity, output } => match store.load_schedule_occurrence(identity) {
            Ok(Some(occurrence)) => render_schedule_occurrence_output(&occurrence, *output),
            Ok(None) => scheduler_occurrence_failure("schedule occurrence does not exist"),
            Err(error) => scheduler_occurrence_failure(&error.to_string()),
        },
        SchedulerOccurrenceCliCommand::Recover { identity, output } => {
            match scheduler::shell::recover_occurrence(&store, identity) {
                Ok(outcome) => render_schedule_occurrence_recovery(&outcome, *output),
                Err(error) => scheduler_occurrence_failure(&error.to_string()),
            }
        }
        SchedulerOccurrenceCliCommand::Retry {
            identity,
            acknowledge_duplicate_risk,
            output,
        } => match scheduler::shell::retry_occurrence_with_app_config(
            &store,
            identity,
            *acknowledge_duplicate_risk,
            app_config,
        )
        .await
        {
            Ok(occurrence) => render_schedule_occurrence_output(&occurrence, *output),
            Err(error) => scheduler_occurrence_failure(&error.to_string()),
        },
        SchedulerOccurrenceCliCommand::Abandon {
            identity,
            acknowledge_unknown_outcome,
            output,
        } => match scheduler::shell::abandon_occurrence(&store, identity, *acknowledge_unknown_outcome) {
            Ok(occurrence) => render_schedule_occurrence_output(&occurrence, *output),
            Err(error) => scheduler_occurrence_failure(&error.to_string()),
        },
    }
}

fn render_schedule_occurrence_list(occurrences: &[scheduler::ScheduleOccurrence], output: RunOutputFormat) -> ExitCode {
    match output {
        RunOutputFormat::Text => {
            if occurrences.is_empty() {
                println!("No schedule occurrences recorded");
            } else {
                for occurrence in occurrences {
                    println!("{}", scheduler::render_schedule_occurrence(occurrence));
                }
            }
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(occurrences) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => scheduler_occurrence_failure(&error.to_string()),
        },
    }
}

fn render_schedule_occurrence_output(occurrence: &scheduler::ScheduleOccurrence, output: RunOutputFormat) -> ExitCode {
    match output {
        RunOutputFormat::Text => {
            println!("{}", scheduler::render_schedule_occurrence(occurrence));
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(occurrence) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => scheduler_occurrence_failure(&error.to_string()),
        },
    }
}

fn render_schedule_occurrence_recovery(
    outcome: &scheduler::shell::ScheduleOccurrenceRecoveryOutcome,
    output: RunOutputFormat,
) -> ExitCode {
    match output {
        RunOutputFormat::Text => {
            let (label, occurrence) = match outcome {
                scheduler::shell::ScheduleOccurrenceRecoveryOutcome::AlreadyTerminal { occurrence } => {
                    ("already_terminal", occurrence.as_ref())
                }
                scheduler::shell::ScheduleOccurrenceRecoveryOutcome::PendingUnobserved { occurrence } => {
                    ("pending_unobserved", occurrence.as_ref())
                }
                scheduler::shell::ScheduleOccurrenceRecoveryOutcome::Reconciled { occurrence } => {
                    ("reconciled", occurrence.as_ref())
                }
            };
            println!("{label} {}", scheduler::render_schedule_occurrence(occurrence));
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(outcome) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => scheduler_occurrence_failure(&error.to_string()),
        },
    }
}

fn scheduler_occurrence_failure(message: &str) -> ExitCode {
    eprintln!("Scheduler occurrences failed: {message}");
    ExitCode::FAILURE
}

// r[impl n8nclone.tui_ux.triggers.manage]
fn run_triggers_command(app_config: &config::AppConfig, args: &TriggersCommandArgs) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Triggers failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    match &args.command {
        TriggerCliCommand::List => match store.list_triggers() {
            Ok(triggers) => {
                print!("{}", render_trigger_list(&triggers));
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Triggers failed: {error}");
                ExitCode::FAILURE
            }
        },
        TriggerCliCommand::History { limit } => match store.list_trigger_runs(*limit) {
            Ok(records) => {
                print!("{}", render_trigger_history(&records));
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Triggers failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn render_trigger_list(triggers: &[TriggerDefinition]) -> String {
    if triggers.is_empty() {
        return "No triggers configured\n".to_string();
    }
    let mut output = String::new();
    for trigger in triggers {
        output.push_str(&format!(
            "{} | {} | {:?} | {}\n",
            trigger.id,
            trigger.workflow_name,
            trigger.kind,
            if trigger.enabled { "enabled" } else { "disabled" },
        ));
    }
    output
}

fn render_trigger_history(records: &[TriggerRunRecord]) -> String {
    if records.is_empty() {
        return "No trigger runs recorded\n".to_string();
    }
    let mut output = String::new();
    for record in records {
        let run_id = record.run_id.map(|run_id| run_id.to_string()).unwrap_or_else(|| "-".to_string());
        let claim_identity = record.claim_identity.as_deref().unwrap_or("-");
        output.push_str(&format!(
            "{} | {} | {} | {:?} | claim={} | {}\n",
            record.trigger_id, record.workflow_name, run_id, record.status, claim_identity, record.message,
        ));
    }
    output
}

// r[impl n8nclone.scheduling.webhook_listener.process]
// r[impl n8nclone.tui_ux.webhook_listener.cli]
async fn run_webhook_listener_command(app_config: &config::AppConfig, args: &WebhookListenArgs) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Webhook listener failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let triggers = match store.list_triggers() {
        Ok(triggers) => triggers,
        Err(error) => {
            eprintln!("Webhook listener failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let provider = match webhook_credential_provider(app_config, &triggers) {
        Ok(provider) => provider,
        Err(error) => {
            eprintln!("Webhook listener failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    if args.dry_run {
        return run_webhook_listener_dry_run(&store, &triggers, &provider, args);
    }

    let listener = match TcpListener::bind(&args.bind).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Webhook listener failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let bind_addr = match listener.local_addr() {
        Ok(addr) => addr.to_string(),
        Err(error) => {
            eprintln!("Webhook listener failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let status = webhooks::render_status(&webhooks::Status::listening(
        &bind_addr,
        count_to_u64(triggers.len()),
        webhooks::enabled_trigger_count(&triggers),
    ));
    if let Err(error) = write_stdout_and_flush(&status) {
        eprintln!("Webhook listener failed: {error}");
        return ExitCode::FAILURE;
    }

    let limits = webhooks::RequestLimits {
        max_body_bytes: args.max_body_bytes,
    };
    let store = std::sync::Arc::new(store);
    let triggers = std::sync::Arc::new(triggers);
    let provider = std::sync::Arc::new(provider);
    let listener_config = std::sync::Arc::new(app_config.clone());
    let mut handlers = tokio::task::JoinSet::new();
    loop {
        while let Some(result) = handlers.try_join_next() {
            observe_webhook_handler(result);
        }
        while handlers.len() >= WEBHOOK_MAX_IN_FLIGHT_CONNECTIONS {
            join_webhook_handler(&mut handlers).await;
        }
        let (mut stream, _peer_addr) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => {
                handlers.shutdown().await;
                eprintln!("Webhook listener failed: {error}");
                return ExitCode::FAILURE;
            }
        };
        let store = std::sync::Arc::clone(&store);
        let triggers = std::sync::Arc::clone(&triggers);
        let provider = std::sync::Arc::clone(&provider);
        let listener_config = std::sync::Arc::clone(&listener_config);
        handlers.spawn(async move {
            let response =
                handle_webhook_connection(&mut stream, &store, &triggers, &provider, limits, &listener_config).await;
            if let Err(error) = stream.write_all(&webhooks::render(&response)).await {
                tracing::warn!(error = %error, "failed to write webhook listener response");
            }
        });
    }
}

async fn join_webhook_handler(handlers: &mut tokio::task::JoinSet<()>) {
    if let Some(result) = handlers.join_next().await {
        observe_webhook_handler(result);
    }
}

fn observe_webhook_handler(result: Result<(), tokio::task::JoinError>) {
    if let Err(error) = result {
        tracing::warn!(error = %error, "webhook listener handler failed");
    }
}

fn run_webhook_listener_dry_run(
    store: &Store,
    triggers: &[TriggerDefinition],
    provider: &CredentialProviderRegistry,
    args: &WebhookListenArgs,
) -> ExitCode {
    let workflow_names = match store.list_workflows() {
        Ok(workflows) => workflows.into_iter().collect::<HashSet<_>>(),
        Err(error) => {
            eprintln!("Webhook listener failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let report = webhooks::dry_run_report(&args.bind, triggers, &workflow_names, provider);
    if let Err(error) = write_stdout_and_flush(&webhooks::render_dry_run_report(&report)) {
        eprintln!("Webhook listener failed: {error}");
        return ExitCode::FAILURE;
    }
    if report.diagnostics.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn handle_webhook_connection(
    stream: &mut TcpStream,
    store: &Store,
    triggers: &[TriggerDefinition],
    provider: &CredentialProviderRegistry,
    limits: webhooks::RequestLimits,
    app_config: &config::AppConfig,
) -> webhooks::Reply {
    let request = match webhooks::read_raw(stream, limits).await {
        Ok(request) => request,
        Err(webhooks::ReadError::Diagnostic(diagnostic)) => {
            return webhooks::for_planning(&diagnostic);
        }
        Err(webhooks::ReadError::Io(error)) => {
            tracing::warn!(error = %error, "failed to read webhook listener request");
            return webhooks::rejected_for_code(webhooks::RejectionCode::InvalidRequest);
        }
    };
    let accepted_epoch_ms = chrono::Utc::now().timestamp_millis();
    let context = webhooks::admission_context(&[], accepted_epoch_ms);

    match webhooks::decide_request(&request, triggers, provider, &context, limits) {
        webhooks::Decision::Admitted(plan) => {
            execute_webhook_plan(store, triggers, plan, accepted_epoch_ms, app_config).await
        }
        webhooks::Decision::Rejected(rejection) => {
            if let Some(record) = webhooks::run_record_for_rejection(&rejection)
                && let Err(error) = store.save_trigger_run(&record)
            {
                tracing::warn!(error = %error, "failed to save rejected webhook trigger run");
            }
            webhooks::rejected(&rejection)
        }
    }
}

async fn execute_webhook_plan(
    store: &Store,
    triggers: &[TriggerDefinition],
    plan: lattice::triggers::TriggerRunPlan,
    accepted_epoch_ms: i64,
    app_config: &config::AppConfig,
) -> webhooks::Reply {
    let Some(trigger) = triggers.iter().find(|trigger| trigger.id == plan.trigger_id) else {
        return webhooks::rejected_for_code(webhooks::RejectionCode::InvalidRequest);
    };
    let claim_plan = match lattice::triggers::plan_webhook_claim(trigger, &plan, accepted_epoch_ms) {
        Ok(claim_plan) => claim_plan,
        Err(error) => {
            tracing::warn!(trigger_id = %plan.trigger_id, error = ?error, "webhook claim planning failed");
            return webhooks::rejected_for_code(webhooks::RejectionCode::InvalidRequest);
        }
    };
    let resolution = match &claim_plan {
        lattice::triggers::WebhookClaimPlan::NotRequired => None,
        lattice::triggers::WebhookClaimPlan::Required(request) => match store.claim_webhook(request) {
            Ok(resolution) => Some(resolution),
            Err(error) => {
                tracing::warn!(trigger_id = %plan.trigger_id, error = %error, "webhook claim transaction failed");
                return webhooks::execution_failed(&plan.trigger_id);
            }
        },
    };
    let decision = match lattice::triggers::decide_webhook_admission(&claim_plan, resolution) {
        Ok(decision) => decision,
        Err(error) => {
            tracing::warn!(trigger_id = %plan.trigger_id, error = ?error, "webhook claim decision failed");
            return webhooks::execution_failed(&plan.trigger_id);
        }
    };
    match decision {
        lattice::triggers::WebhookAdmissionDecision::ExecuteUnclaimed => {
            match headless::run_admitted_trigger_plan_with_app_config(store, &plan, app_config).await {
                Ok(summary) => webhooks::accepted(&plan.trigger_id, summary.run_id),
                Err(error) => {
                    tracing::warn!(trigger_id = %plan.trigger_id, error = %error, "webhook trigger execution failed");
                    webhooks::execution_failed(&plan.trigger_id)
                }
            }
        }
        lattice::triggers::WebhookAdmissionDecision::ExecuteClaimed { run_id } => {
            execute_claimed_webhook_plan(store, &plan, &claim_plan, run_id, app_config).await
        }
        lattice::triggers::WebhookAdmissionDecision::RejectDuplicate { .. } => {
            webhooks::rejected_for_code(webhooks::RejectionCode::DuplicateIdempotencyKey)
        }
    }
}

async fn execute_claimed_webhook_plan(
    store: &Store,
    plan: &lattice::triggers::TriggerRunPlan,
    claim_plan: &lattice::triggers::WebhookClaimPlan,
    run_id: lattice::engine::RunId,
    app_config: &config::AppConfig,
) -> webhooks::Reply {
    let lattice::triggers::WebhookClaimPlan::Required(request) = claim_plan else {
        return webhooks::execution_failed(&plan.trigger_id);
    };
    match headless::run_claimed_trigger_plan_with_app_config(store, plan, run_id, app_config).await {
        Ok(summary) if summary.status == lattice::headless::HeadlessRunStatus::Succeeded => {
            webhooks::accepted(&plan.trigger_id, summary.run_id)
        }
        Ok(_) => {
            persist_failed_webhook_claim(store, request, run_id);
            webhooks::execution_failed(&plan.trigger_id)
        }
        Err(error) => {
            tracing::warn!(trigger_id = %plan.trigger_id, error = %error, "claimed webhook execution failed");
            persist_failed_webhook_claim(store, request, run_id);
            webhooks::execution_failed(&plan.trigger_id)
        }
    }
}

fn persist_failed_webhook_claim(
    store: &Store,
    request: &lattice::triggers::WebhookClaimRequest,
    run_id: lattice::engine::RunId,
) {
    if let Err(error) = store.save_trigger_run(&request.failed_record(run_id)) {
        tracing::warn!(trigger_id = %request.trigger_id, error = %error, "failed to persist webhook claim failure");
    }
}

fn webhook_credential_provider(
    app_config: &config::AppConfig,
    triggers: &[TriggerDefinition],
) -> Result<CredentialProviderRegistry, String> {
    let secret_refs = webhooks::secret_refs(triggers);
    let env_keys = secret_refs
        .iter()
        .filter(|secret_ref| secret_ref.provider == ENV_CREDENTIAL_PROVIDER_ID)
        .map(|secret_ref| secret_ref.key.clone())
        .collect::<Vec<_>>();
    app_config
        .credential_registry(&env_keys, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
        .map_err(|error| error.code().to_string())
}

fn write_stdout_and_flush(output: &str) -> Result<(), std::io::Error> {
    print!("{output}");
    std::io::stdout().flush()
}

// r[impl n8nclone.workflow_format.nickel.export]
fn export_workflow_command(app_config: &config::AppConfig, args: &ExportWorkflowArgs) -> ExitCode {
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

// r[impl n8nclone.workflow_format.nickel.import]
// r[impl lattice.graph_construction.profile.cli]
fn import_workflow_command(app_config: &config::AppConfig, args: &ImportWorkflowArgs) -> ExitCode {
    let loaded = if args.construction {
        (|| {
            let mut program =
                lattice::authoring::shell::capture_file(&args.path, lattice::authoring::ProgramKind::Construction)?;
            let root = args
                .path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            lattice::authoring::shell::capture_members(&mut program, root, &args.member)?;
            // The compiled candidate is durably previewed and replayed at import admission.
            lattice::authoring::shell::compile(&program)
        })()
        .map_err(str::to_owned)
    } else {
        workflow_format::load_workflow_nickel_file(&args.path).map_err(|error| error.to_string())
    };
    let workflow = match loaded {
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
fn import_n8n_workflow_command(app_config: &config::AppConfig, args: &ImportN8nWorkflowArgs) -> ExitCode {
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
fn export_n8n_workflow_command(app_config: &config::AppConfig, args: &ExportN8nWorkflowArgs) -> ExitCode {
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

fn write_n8n_report(path: &PathBuf, report: &n8n_json::N8nMappingReport) -> Result<(), String> {
    write_output_file(path, n8n_json::report_to_pretty_json(report))
}

fn write_output_file(path: &PathBuf, contents: String) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, contents).map_err(|error| error.to_string())
}

fn run_protocol_command(app_config: &config::AppConfig, args: &lattice::protocol_cli::CommandArgs) -> ExitCode {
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
fn run_workflow_exchange_command(app_config: &config::AppConfig, args: &WorkflowExchangeCommandArgs) -> ExitCode {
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

fn open_store(app_config: &config::AppConfig) -> Result<Store, String> {
    Store::new(config::store_path(&app_config.data_dir)).map_err(|error| error.to_string())
}

fn process_result_to_exit_code(result: HeadlessProcessResult) -> ExitCode {
    match result {
        HeadlessProcessResult::Success => ExitCode::SUCCESS,
        HeadlessProcessResult::Failure => ExitCode::FAILURE,
    }
}

fn count_to_u64(count: usize) -> u64 {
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

fn resolve_config_path(requested: Option<&str>, initializes_config: bool) -> PathBuf {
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
fn init_config(config_path: &Path) -> Result<(), lattice::error::Error> {
    lattice::workflow_template::initialize(config_path)
        .map(|report| {
            debug_assert!(!report.created.is_empty());
        })
        .map_err(|error| lattice::error::Error::Config {
            message: error.to_string(),
        })
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn log_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary log directory");
        super::open_log_file(directory.path()).expect("log file opens");
        let mode = std::fs::metadata(directory.path().join(super::LOG_FILE_NAME))
            .expect("log file exists")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, super::PRIVATE_LOG_FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn log_file_open_rejects_symlink() {
        let directory = tempfile::tempdir().expect("temporary log directory");
        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"keep").expect("victim file writes");
        std::os::unix::fs::symlink(&victim, directory.path().join(super::LOG_FILE_NAME)).expect("log symlink creates");

        assert!(super::open_log_file(directory.path()).is_err());
        assert_eq!(std::fs::read(victim).expect("victim file reads"), b"keep");
    }
}
