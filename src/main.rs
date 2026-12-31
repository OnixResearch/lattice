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

    /// Override data directory (store and logs); also written into config.ncl with --init
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<PathBuf>,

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
    /// Manage durable Continue-As-New generation lineage
    Lineage(LineageCommandArgs),
    /// Manage capability-tagged multi-host fleet task queues and lease heartbeats
    Queue(QueueCommandArgs),
    /// Statically lint a Nickel workflow for deadlocks, broken template refs, shell-injection,
    /// budgets, and typed edge contracts
    Lint(lattice::shift_left_cli::LintCommandArgs),
    /// Validate and strictly lint staged Nickel workflows in git pre-commit hooks (or install the
    /// hook via --install)
    PreCommit(lattice::pre_commit::PreCommitCommandArgs),
    /// Explain a workflow's topological execution waves, critical path, and required authorities
    Plan(lattice::shift_left_cli::PlanCommandArgs),
    /// Deterministically simulate all reachable workflow branches or inject node failures without
    /// executing subprocesses
    Sim(lattice::shift_left_cli::SimCommandArgs),
    /// Run the strictly read-only JSON-RPC 2.0 MCP server over stdio
    Mcp(lattice::shift_left_cli::McpCommandArgs),
    /// Evaluate Valence proof-cache short-circuits, emit signed receipts/lineage, or run Noble
    /// .nssa/.npkg gates
    ValenceGate(lattice::shift_left_cli::ValenceGateCommandArgs),
}

#[derive(clap::Args, Debug)]
struct RunCommandArgs {
    /// Saved workflow name to run
    workflow: String,

    /// Output format for the run summary
    #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
    output: RunOutputFormat,

    /// Stream live per-node progress events on stderr (keeps stdout pure)
    #[arg(long, value_enum, default_value_t = RunProgressFormat::None)]
    progress: RunProgressFormat,

    #[command(flatten)]
    input: InputArgs,

    /// Explicitly authorize local effectful node execution (shell, file, network) for this workflow
    /// revision and run
    #[arg(long)]
    allow_local_effects: bool,

    /// Explicit runtime environment variable overrides (KEY=VAL), repeatable
    #[arg(long = "env", value_name = "KEY=VAL")]
    env: Vec<String>,

    /// Explicit named filesystem capability root bindings (NAME=PATH), repeatable (requires
    /// --allow-local-effects)
    #[arg(long = "root", value_name = "NAME=PATH")]
    root: Vec<String>,

    /// Record completed node outputs into <DIR>/cassette.json after the run completes
    #[arg(long, value_name = "DIR")]
    record_cassette: Option<PathBuf>,

    /// Cryptographically verify and replay <DIR>/cassette.json with zero live side effects
    #[arg(long, value_name = "DIR")]
    replay_cassette: Option<PathBuf>,

    /// Typed indexed search attributes (KEY=VAL: bool, int, or string), repeatable
    #[arg(long = "attr", value_name = "KEY=VAL")]
    attr: Vec<String>,

    /// Resume from a prior run in this store (`<run_id>` or `latest`), replaying completed node
    /// outputs as cache hits
    #[arg(long, value_name = "RUN_ID|latest")]
    resume: Option<String>,

    /// Shared BLAKE3 CAS action proof directory (also honors `LATTICE_CAS_DIR`)
    #[arg(long, env = lattice::execution_binding::LATTICE_CAS_DIR_ENV, value_name = "DIR")]
    cas_dir: Option<PathBuf>,

    /// Path to a JSON Aspen-Iroh remote executor spec (`lattice.aspen-iroh-executor-spec.v1`)
    #[arg(long, env = "LATTICE_ASPEN_IROH_SPEC", value_name = "PATH")]
    aspen_iroh_spec: Option<PathBuf>,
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
    /// List indexed runs, optionally filtered by --where KEY=VAL search attributes
    List {
        /// Filter runs by indexed search attribute (KEY=VAL), repeatable
        #[arg(long = "where", value_name = "KEY=VAL")]
        where_filters: Vec<String>,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
        output: RunOutputFormat,
    },
    /// Persist an ordered live signal for a run (fail-closed without --allow-local-effects)
    Signal {
        run_id: u64,
        signal_name: String,
        /// JSON payload for the signal
        #[arg(long, value_name = "JSON")]
        payload: String,
        /// Explicitly authorize mutating local signal state
        #[arg(long)]
        allow_local_effects: bool,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Execute a pure read-only query against a run (status, pending_signals, latest_heartbeat,
    /// full)
    Query {
        run_id: u64,
        query_name: String,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Explicitly repair an existing redb store after an unclean writer exit
    Repair,
    /// Export a failed persisted run as a `mneme` executable guard incident + `lattice sim`
    /// regression fixture
    ExportIncident(lattice::shift_left_cli::ExportIncidentArgs),
}

#[derive(clap::Args, Debug)]
struct LineageCommandArgs {
    #[command(subcommand)]
    command: LineageCliCommand,
}

#[derive(Subcommand, Debug)]
enum LineageCliCommand {
    /// Atomically admit a Continue-As-New generation handoff
    Admit {
        #[arg(long)]
        parent_run_id: u64,
        #[arg(long)]
        workflow: String,
        #[arg(long)]
        generation: u32,
        /// Optional legacy cap hint (authoritative limit is always taken from the workflow's pinned
        /// continue_as_new policy)
        #[arg(long)]
        max_generations: Option<u32>,
        #[arg(long)]
        remaining_budget: u64,
        /// JSON payload of next-generation inputs
        #[arg(long, value_name = "JSON")]
        inputs: Option<String>,
        /// Explicit operator approval flag
        #[arg(long)]
        approved: bool,
        /// Require explicit operator approval under the Continue-As-New policy
        #[arg(long)]
        require_approval: bool,
        /// Optional explicit workflow revision override
        #[arg(long)]
        workflow_revision: Option<String>,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Show the ordered Continue-As-New generation chain starting at ROOT_RUN_ID
    Show {
        root_run_id: u64,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
}

#[derive(clap::Args, Debug)]
struct QueueCommandArgs {
    #[command(subcommand)]
    command: QueueCliCommand,
}

#[derive(Subcommand, Debug)]
enum QueueCliCommand {
    /// Enqueue a capability-tagged work item on a fleet task queue
    Enqueue {
        #[arg(long)]
        queue: String,
        #[arg(long)]
        item_id: String,
        #[arg(long)]
        workflow: String,
        #[arg(long)]
        run_id: u64,
        #[arg(long)]
        node_id: u64,
        /// Required worker capability tag (repeatable)
        #[arg(long = "cap", value_name = "CAP")]
        cap: Vec<String>,
        /// Optional explicit workflow revision override
        #[arg(long)]
        workflow_revision: Option<String>,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Lease the next eligible work item matching worker capabilities
    Lease {
        #[arg(long)]
        queue: String,
        #[arg(long)]
        worker_id: String,
        /// Worker capability tag (repeatable)
        #[arg(long = "cap", value_name = "CAP")]
        cap: Vec<String>,
        #[arg(long, default_value_t = 1)]
        max_concurrent: u32,
        #[arg(long, default_value_t = 30_000)]
        lease_timeout_ms: u64,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Extend an active lease and optionally record structured worker progress
    Heartbeat {
        #[arg(long)]
        item_id: String,
        #[arg(long)]
        lease_token: String,
        #[arg(long, default_value_t = 30_000)]
        extend_ms: u64,
        /// Structured JSON progress payload
        #[arg(long, value_name = "JSON")]
        progress: Option<String>,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Complete an active lease with its output digest
    Complete {
        #[arg(long)]
        item_id: String,
        #[arg(long)]
        lease_token: String,
        #[arg(long)]
        output_digest: String,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
    /// Reclaim expired leases on a queue so healthy workers can fail over cleanly
    Reclaim {
        #[arg(long)]
        queue: String,
        #[arg(long, value_enum, default_value_t = RunOutputFormat::Json)]
        output: RunOutputFormat,
    },
}

#[derive(clap::Args, Debug)]
struct AuthorityCommandArgs {
    #[command(subcommand)]
    command: AuthorityCliCommand,
}

#[derive(clap::Args, Debug)]
struct AuthorityGrantArgs {
    /// Saved workflow name to authorize
    workflow_name: String,

    /// Explicit named filesystem capability root bindings (NAME=ABS_PATH), repeatable
    #[arg(long = "root", value_name = "NAME=ABS_PATH")]
    root: Vec<String>,

    /// Grant lifetime (e.g. 30m, 24h, 30d, or integer seconds; default 24h)
    #[arg(
        long = "ttl",
        value_name = "DURATION",
        default_value = lattice::engine::effect::standalone::grant::DEFAULT_TTL
    )]
    ttl: String,

    /// Write authority profile to PATH (.ncl emits Nickel record; otherwise JSON; omitted prints
    /// JSON to stdout)
    #[arg(long = "output", short = 'o', value_name = "PATH")]
    output: Option<PathBuf>,

    /// Emit a ready-to-use Lattice config.ncl pointing data_dir at the active data dir and
    /// effect_authority at --output
    #[arg(long = "write-config", value_name = "PATH")]
    write_config: Option<PathBuf>,

    #[command(flatten)]
    input: InputArgs,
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
    /// Generate a standalone effect authority profile for a saved workflow
    Grant(AuthorityGrantArgs),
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
    /// Validate and lower the workflow without persisting it to the store.
    #[arg(long)]
    check: bool,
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
enum RunProgressFormat {
    None,
    Text,
    Jsonl,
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

fn install_post_quantum_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none()
        && let Err(_already_installed) = rustls::crypto::aws_lc_rs::default_provider().install_default()
    {
        // Another thread initialized the process-wide TLS crypto provider concurrently.
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    install_post_quantum_tls_provider();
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
        init_config(&config_path, args.data_dir.as_deref())?;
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
        return Ok(run_doctor_command(&config_path, args.data_dir.as_deref(), doctor_args));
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
    if let Some(CliCommand::Lint(lint_args)) = &args.command {
        return Ok(lattice::shift_left_cli::run_lint(lint_args));
    }
    if let Some(CliCommand::PreCommit(pre_commit_args)) = &args.command {
        return Ok(lattice::pre_commit::run_pre_commit(pre_commit_args).await);
    }
    if let Some(CliCommand::Plan(plan_args)) = &args.command {
        return Ok(lattice::shift_left_cli::run_plan(plan_args));
    }
    if let Some(CliCommand::Sim(sim_args)) = &args.command {
        return Ok(lattice::shift_left_cli::run_sim(sim_args));
    }
    if let Some(CliCommand::Mcp(mcp_args)) = &args.command {
        return Ok(lattice::shift_left_cli::run_mcp(mcp_args));
    }
    if let Some(CliCommand::ValenceGate(gate_args)) = &args.command {
        return Ok(lattice::shift_left_cli::run_valence_gate(gate_args));
    }

    let mut app_config = config::load_app_config(&config_path)?;
    if let Some(cli_data_dir) = &args.data_dir {
        app_config.data_dir = config::normalize_data_dir(cli_data_dir.clone(), &config_path);
    }

    if let Some(CliCommand::Runs(runs_args)) = &args.command {
        let log_dir = match &runs_args.command {
            RunsCliCommand::Show { .. }
            | RunsCliCommand::List { .. }
            | RunsCliCommand::Query { .. }
            | RunsCliCommand::ExportIncident(_) => None,
            RunsCliCommand::Signal { .. } | RunsCliCommand::Repair => Some(app_config.data_dir.as_path()),
        };
        setup_logging(args.verbose, log_dir);
        return Ok(run_runs_command(&app_config, runs_args));
    }
    if let Some(CliCommand::Run(run_args)) = &args.command
        && run_args.replay_cassette.is_some()
    {
        setup_logging(args.verbose, None);
        return Ok(run_cassette_replay_command(&app_config, &workflow_templates_root(&config_path), run_args));
    }
    if let Some(CliCommand::Lineage(lineage_args)) = &args.command
        && matches!(&lineage_args.command, LineageCliCommand::Show { .. })
    {
        setup_logging(args.verbose, None);
        return Ok(run_lineage_show_read_only(&app_config, &lineage_args.command));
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
        Some(
            CliCommand::Lint(_)
            | CliCommand::PreCommit(_)
            | CliCommand::Plan(_)
            | CliCommand::Sim(_)
            | CliCommand::Mcp(_)
            | CliCommand::ValenceGate(_),
        ) => unreachable!("shift-left command returns before app config side effects"),
        Some(CliCommand::Lineage(lineage_args)) => Ok(run_lineage_command(&app_config, &lineage_args)),
        Some(CliCommand::Queue(queue_args)) => Ok(run_queue_command(&app_config, &queue_args)),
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
fn run_doctor_command(config_path: &Path, data_dir_override: Option<&Path>, args: &DoctorCommandArgs) -> ExitCode {
    let facts = collect_doctor_facts(config_path, data_dir_override, args);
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
fn collect_doctor_facts(
    config_path: &Path,
    data_dir_override: Option<&Path>,
    args: &DoctorCommandArgs,
) -> doctor::Facts {
    let mut checks = Vec::new();
    let mut app_config = match load_app_config_checked_for_doctor(config_path) {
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
    if let Some(cli_data_dir) = data_dir_override {
        app_config.data_dir = config::normalize_data_dir(cli_data_dir.to_path_buf(), config_path);
    }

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

fn run_runs_command(app_config: &config::AppConfig, args: &RunsCommandArgs) -> ExitCode {
    match &args.command {
        RunsCliCommand::Show { run_id, output } => run_show_command(app_config, *run_id, *output),
        RunsCliCommand::List { where_filters, output } => run_runs_list_command(app_config, where_filters, *output),
        RunsCliCommand::Signal {
            run_id,
            signal_name,
            payload,
            allow_local_effects,
            output,
        } => run_runs_signal_command(app_config, *run_id, signal_name, payload, *allow_local_effects, *output),
        RunsCliCommand::Query {
            run_id,
            query_name,
            output,
        } => run_runs_query_command(app_config, *run_id, query_name, *output),
        RunsCliCommand::Repair => run_repair_command(app_config),
        RunsCliCommand::ExportIncident(export_args) => {
            lattice::shift_left_cli::run_export_incident(&config::store_path(&app_config.data_dir), export_args)
        }
    }
}

const RUN_DETAILS_TABLE: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("run_details");

const REDACTED_ERROR_CODE_RULES: &[(&[&str], &str)] = &[
    (&["authorityunavailable", "authority-unavailable"], "authority_unavailable"),
    (&["authoritydenied", "authority-denied"], "authority_denied"),
    (&["unknownroot", "unknown-root"], "unknown_root"),
    (&["invalidpath", "invalid-path"], "invalid_path"),
    (&["adapterrejected", "adapter-rejected"], "adapter_rejected"),
    (&["timed out", "timeout"], "timeout"),
    (&["exit", "non-zero", "nonzero"], "exit_nonzero"),
    (&["validation", "invalid", "missing", "expression"], "validation_error"),
];

fn classify_redacted_error_code(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    REDACTED_ERROR_CODE_RULES
        .iter()
        .find_map(|(patterns, code)| patterns.iter().any(|pattern| lower.contains(pattern)).then_some(*code))
        .unwrap_or("execution_error")
}

fn load_run_node_error_codes_readonly(store_path: &Path, run_id: u64) -> std::collections::BTreeMap<u64, &'static str> {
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
        .filter_map(|node| node.error.as_deref().map(|err| (node.node_id.0, classify_redacted_error_code(err))))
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
                node_obj.insert("error_code".to_string(), match code {
                    Some(code) => serde_json::Value::String(code.to_string()),
                    None => serde_json::Value::Null,
                });
            }
        }
    }
    serde_json::to_string_pretty(&value).map(|json| format!("{json}\n"))
}

fn enrich_run_inspection_text(rendered: String, error_codes: &std::collections::BTreeMap<u64, &'static str>) -> String {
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
        if key.starts_with(lattice::workflow_template::params::PARAM_ENV_PREFIX) {
            return Err(format!(
                "--env cannot override reserved template parameter `{key}`; pass it via --input or --input-file"
            ));
        }
        parsed.push((key.to_string(), value.to_string()));
    }
    Ok(parsed)
}

fn parse_root_bindings(entries: &[String]) -> Result<std::collections::BTreeMap<String, PathBuf>, String> {
    let mut bindings = std::collections::BTreeMap::new();
    for entry in entries {
        let Some((name, raw_path)) = entry.split_once('=') else {
            return Err("invalid --root argument: expected NAME=PATH".to_string());
        };
        if name.is_empty() || name.contains('\0') || name.contains('/') || name.contains('\\') {
            return Err(format!("invalid --root name `{name}`: must be a non-empty root identifier"));
        }
        if raw_path.is_empty() || raw_path.contains('\0') {
            return Err(format!("invalid --root path for `{name}`: path must be non-empty"));
        }
        let path = PathBuf::from(raw_path);
        if !path.is_absolute()
            || path.components().any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(format!(
                "invalid --root path `{raw_path}` for `{name}`: must be an absolute path without `..`"
            ));
        }
        if bindings.insert(name.to_string(), path).is_some() {
            return Err(format!("duplicate --root binding for `{name}`"));
        }
    }
    Ok(bindings)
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
                Some((node.id, lattice::engine::workflow::NodeConfig::Shell {
                    command: command.clone(),
                    cwd: cwd.clone(),
                    env: merged_env,
                    timeout_secs: *timeout_secs,
                    pipe_stdin: *pipe_stdin,
                }))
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

fn collect_workflow_env_credential_keys(workflow: &lattice::engine::Workflow) -> Vec<String> {
    let mut keys = std::collections::BTreeSet::new();
    for refs in workflow.credentials.values() {
        for reference in refs.env.values() {
            if reference.provider == ENV_CREDENTIAL_PROVIDER_ID {
                keys.insert(reference.key.clone());
            }
        }
    }
    for trigger in &workflow.triggers {
        if let lattice::triggers::TriggerKind::Webhook(webhook) = &trigger.kind {
            match &webhook.auth_policy {
                lattice::triggers::WebhookAuthPolicy::NoAuthLocalOnly => {}
                lattice::triggers::WebhookAuthPolicy::Bearer { secret_ref }
                | lattice::triggers::WebhookAuthPolicy::Blake3Signature { secret_ref, .. } => {
                    if secret_ref.provider == ENV_CREDENTIAL_PROVIDER_ID {
                        keys.insert(secret_ref.key.clone());
                    }
                }
            }
        }
    }
    keys.into_iter().collect()
}

#[derive(Debug, Default)]
struct CliCasExecutionOptions {
    cas_dir: Option<PathBuf>,
    aspen_iroh_spec: Option<lattice::execution_binding::AspenIrohExecutorSpec>,
}

impl CliCasExecutionOptions {
    fn from_run_args(args: &RunCommandArgs) -> Result<Self, headless::HeadlessRunError> {
        let cas_dir = args.cas_dir.as_ref().filter(|path| !path.as_os_str().is_empty()).cloned();
        let aspen_iroh_spec = match args.aspen_iroh_spec.as_deref() {
            Some(path) if !path.as_os_str().is_empty() => {
                let raw = std::fs::read_to_string(path).map_err(|error| {
                    headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                        code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                        severity: workflow_validation::DiagnosticSeverity::Fatal,
                        node_id: None,
                        port_id: None,
                        message: format!("failed to read Aspen-Iroh spec `{}`: {error}", path.display()),
                    }])
                })?;
                let spec: lattice::execution_binding::AspenIrohExecutorSpec =
                    serde_json::from_str(&raw).map_err(|error| {
                        headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                            code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                            severity: workflow_validation::DiagnosticSeverity::Fatal,
                            node_id: None,
                            port_id: None,
                            message: format!("invalid Aspen-Iroh spec JSON `{}`: {error}", path.display()),
                        }])
                    })?;
                spec.validate().map_err(|error| {
                    headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                        code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                        severity: workflow_validation::DiagnosticSeverity::Fatal,
                        node_id: None,
                        port_id: None,
                        message: format!("invalid Aspen-Iroh spec `{}`: {error}", path.display()),
                    }])
                })?;
                Some(spec)
            }
            Some(_) | None => None,
        };
        Ok(Self {
            cas_dir,
            aspen_iroh_spec,
        })
    }

    fn apply_to_executor(
        &self,
        mut executor: lattice::engine::Executor,
    ) -> Result<lattice::engine::Executor, headless::HeadlessRunError> {
        if let Some(cas_dir) = self.cas_dir.as_ref() {
            executor = executor.with_cas_proof_dir(cas_dir).map_err(|error| {
                headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                    code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                    severity: workflow_validation::DiagnosticSeverity::Fatal,
                    node_id: None,
                    port_id: None,
                    message: format!("invalid CAS proof directory `{}`: {error}", cas_dir.display()),
                }])
            })?;
        }
        if let Some(spec) = self.aspen_iroh_spec.clone() {
            executor = executor.with_aspen_iroh_executor(spec).map_err(|error| {
                headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                    code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                    severity: workflow_validation::DiagnosticSeverity::Fatal,
                    node_id: None,
                    port_id: None,
                    message: format!("invalid Aspen-Iroh executor configuration: {error}"),
                }])
            })?;
        }
        Ok(executor)
    }
}

fn build_headless_snapshot_executor(
    app_config: &config::AppConfig,
    workflow: &lattice::engine::Workflow,
    cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cas_options: &CliCasExecutionOptions,
) -> Result<lattice::engine::Executor, headless::HeadlessRunError> {
    let agent_runtime = app_config.effective_agent_runtime();
    let frontier_policy = app_config.frontier_capacity_policy().unwrap_or_else(|error| {
        tracing::error!(?error, "invalid frontier policy, preserving serial execution");
        lattice::engine::frontier::serial_capacity_policy()
    });
    let env_keys = collect_workflow_env_credential_keys(workflow);
    let registry =
        app_config.credential_registry(&env_keys, std::sync::Arc::clone(&cancellation)).map_err(|error| {
            headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                severity: workflow_validation::DiagnosticSeverity::Fatal,
                node_id: None,
                port_id: None,
                message: error.code().to_string(),
            }])
        })?;
    if !app_config.credential_providers.is_empty() {
        let diagnostics = workflow_validation::validate_workflow_with_credential_registry(workflow, &registry);
        if workflow_validation::has_fatal_diagnostics(&diagnostics) {
            return Err(headless::HeadlessRunError::Validation(workflow_validation::fatal_diagnostics(&diagnostics)));
        }
    }
    let fallback_runtime = agent_runtime.clone();
    let executor = match lattice::engine::Executor::new_with_agent_runtime_config(agent_runtime)
        .with_frontier_policy(frontier_policy)
    {
        Ok(executor) => executor,
        Err(error) => {
            tracing::error!(?error, "validated frontier policy was rejected, preserving serial execution");
            lattice::engine::Executor::new_with_agent_runtime_config(fallback_runtime)
        }
    };
    let executor = executor
        .with_credential_provider(Box::new(registry))
        .with_required_shell_success()
        .with_operation_pack_app_config(app_config.clone())
        .with_cancellation(cancellation);
    cas_options.apply_to_executor(executor)
}

struct SnapshotRunRequest<'a> {
    store: &'a Store,
    app_config: &'a config::AppConfig,
    workflow: lattice::engine::Workflow,
    run_id: lattice::engine::RunId,
    authority_provider: &'a dyn lattice::engine::effect::execution::RunContextProvider,
    local_effect_roots: Option<&'a std::collections::BTreeMap<String, PathBuf>>,
    env_overrides: &'a [(String, String)],
    resume_checkpoint: &'a [lattice::engine::executor::StepResult],
    progress: Option<lattice::engine::executor::progress::Sender>,
    cas_options: &'a CliCasExecutionOptions,
}

async fn run_headless_snapshot_with_app_config(
    request: SnapshotRunRequest<'_>,
) -> Result<headless::HeadlessRunSummary, headless::HeadlessRunError> {
    let SnapshotRunRequest {
        store,
        app_config,
        workflow,
        run_id,
        authority_provider,
        local_effect_roots,
        env_overrides,
        resume_checkpoint,
        progress,
        cas_options,
    } = request;
    let diagnostics = workflow_validation::validate_workflow(&workflow);
    if workflow_validation::has_fatal_diagnostics(&diagnostics) {
        return Err(headless::HeadlessRunError::Validation(workflow_validation::fatal_diagnostics(&diagnostics)));
    }
    let cancellation = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started_epoch_ms = chrono::Utc::now().timestamp_millis();
    let workflow_catalog = std::sync::Arc::new(lattice::engine::WorkflowCatalogRepository::from_repository(store)?);
    let mut subworkflow_shell = lattice::engine::RepositorySubworkflowRunnerShell::product(workflow_catalog)
        .with_env_overrides(env_overrides.to_vec())
        .with_required_shell_success()
        .with_operation_pack_app_config(app_config.clone())
        .with_operation_pack_store(store.clone());
    if let Some(roots) = local_effect_roots {
        subworkflow_shell = subworkflow_shell.with_local_effect_authority(store.clone(), roots.clone());
    } else if let Some(profile_path) = app_config.effect_authority.as_deref()
        && let Some(profile_roots) = lattice::engine::effect::standalone::load_profile_roots(profile_path)
    {
        subworkflow_shell = subworkflow_shell.with_root_bindings(profile_roots);
    }
    let executor = build_headless_snapshot_executor(app_config, &workflow, cancellation, cas_options)?
        .with_subworkflow_runner_shell(Box::new(subworkflow_shell))
        .with_operation_pack_store(store.clone());
    let mut executor = match progress {
        Some(sender) => executor.with_progress_sender(sender),
        None => executor,
    };
    let authority = authority_provider.load(run_id, Some(store.clone())).map_err(|error| {
        headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
            code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
            severity: workflow_validation::DiagnosticSeverity::Fatal,
            node_id: None,
            port_id: None,
            message: error.to_string(),
        }])
    })?;
    let cache = std::collections::HashMap::new();
    let outcome = if resume_checkpoint.is_empty() {
        executor.run_authorized_until_approval(&workflow, &cache, &authority).await
    } else {
        executor.run_authorized_from_checkpoint(&workflow, &cache, &authority, resume_checkpoint).await
    };
    let observed_completion_order = executor.observed_completion_order().to_vec();
    for step in &outcome.results {
        if let lattice::engine::executor::NodeStatus::Completed { outputs, cached, .. } = &step.status
            && !cached
            && let Err(error) = store.put_cache(&step.input_hash, outputs)
        {
            tracing::warn!(error = %error, "failed to persist node result cache entry");
        }
    }
    if let Some(suspension) = outcome.suspension {
        let (summary, _request) =
            lattice::workflow::gate::shell::persist_suspension(lattice::workflow::gate::shell::SuspensionCommitInput {
                store,
                workflow: &workflow,
                run_id,
                owner: lattice::store::RunOwner::Unscoped,
                started_epoch_millis: started_epoch_ms,
                observed_epoch_millis: chrono::Utc::now().timestamp_millis(),
                results: &outcome.results,
                suspension,
                policy_decisions: executor.take_policy_decisions(),
            })
            .map_err(|error| headless::HeadlessRunError::Store(error.to_string()))?;
        return Ok(summary);
    }
    let results = outcome.results;
    let summary = headless::summarize_run(run_id, &workflow, &results);
    let finished_epoch_ms = chrono::Utc::now().timestamp_millis();
    let record = headless::run_record_from_summary(&summary, started_epoch_ms, Some(finished_epoch_ms));
    let mut details = lattice::run::history::detail_record_from_results_with_completion_order(
        run_id,
        &workflow,
        &results,
        observed_completion_order,
    );
    lattice::workflow::decision::ledger::attach(&mut details, executor.take_policy_decisions());
    store.save_run(&record)?;
    store.save_run_details(&details)?;
    let replay_events = lattice::replay::replay_events_from_results(
        run_id,
        &workflow,
        &results,
        started_epoch_ms,
        Some(finished_epoch_ms),
    );
    store.save_run_replay_events(run_id, &replay_events)?;
    Ok(summary)
}

fn spawn_progress_stream(
    workflow: &lattice::engine::workflow::Workflow,
    format: RunProgressFormat,
) -> (Option<lattice::engine::executor::progress::Sender>, Option<tokio::task::JoinHandle<()>>) {
    let stream_format = match format {
        RunProgressFormat::None => return (None, None),
        RunProgressFormat::Text => headless::progress::StreamFormat::Text,
        RunProgressFormat::Jsonl => headless::progress::StreamFormat::Jsonl,
    };
    let labels = headless::progress::node_labels(workflow);
    let (sender, mut receiver) = match lattice::engine::executor::progress::channel(workflow) {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("Warning: live progress stream unavailable: {error}");
            return (None, None);
        }
    };
    let handle = tokio::spawn(async move {
        let mut stderr = std::io::stderr();
        while let Some(event) = receiver.recv().await {
            let ts_ms = now_epoch_ms_u64();
            let line = headless::progress::format_line(stream_format, &event, &labels, ts_ms);
            let _ = writeln!(stderr, "{line}");
            let _ = stderr.flush();
        }
    });
    (Some(sender), Some(handle))
}

async fn finish_progress_stream(handle: Option<tokio::task::JoinHandle<()>>) {
    if let Some(handle) = handle {
        let _ = handle.await;
    }
}

async fn execute_headless_snapshot_with_overrides(
    store: &Store,
    app_config: &config::AppConfig,
    args: &RunCommandArgs,
    workflow: lattice::engine::Workflow,
    run_id: lattice::engine::RunId,
    env_overrides: &[(String, String)],
    root_bindings: &std::collections::BTreeMap<String, PathBuf>,
    resume_checkpoint: &[lattice::engine::executor::StepResult],
) -> Option<Result<lattice::headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    let cas_options = match CliCasExecutionOptions::from_run_args(args) {
        Ok(options) => options,
        Err(error) => return Some(Err(error)),
    };
    if args.allow_local_effects {
        let provider = match headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(
            &workflow,
            run_id,
            root_bindings.clone(),
        ) {
            Ok(provider) => provider,
            Err(error) => {
                eprintln!("Run failed: local authority binding failed: {error}");
                return None;
            }
        };
        let (sender, handle) = spawn_progress_stream(&workflow, args.progress);
        let result = run_headless_snapshot_with_app_config(SnapshotRunRequest {
            store,
            app_config,
            workflow,
            run_id,
            authority_provider: &provider,
            local_effect_roots: Some(root_bindings),
            env_overrides,
            resume_checkpoint,
            progress: sender,
            cas_options: &cas_options,
        })
        .await;
        finish_progress_stream(handle).await;
        return Some(result);
    }
    let provider = app_config.effect_authority_provider();
    let (sender, handle) = spawn_progress_stream(&workflow, args.progress);
    let result = run_headless_snapshot_with_app_config(SnapshotRunRequest {
        store,
        app_config,
        workflow,
        run_id,
        authority_provider: provider.as_ref(),
        local_effect_roots: None,
        env_overrides,
        resume_checkpoint,
        progress: sender,
        cas_options: &cas_options,
    })
    .await;
    finish_progress_stream(handle).await;
    Some(result)
}

fn workflow_requires_effect_authority(store: &Store, workflow: &lattice::engine::Workflow) -> bool {
    fn visit(
        store: &Store,
        workflow: &lattice::engine::Workflow,
        visiting: &mut std::collections::BTreeSet<String>,
    ) -> bool {
        if !visiting.insert(workflow.meta.name.clone()) {
            return false;
        }
        let requires = workflow.graph.nodes().any(|node| match workflow.node_config(node.id) {
            Some(
                lattice::engine::workflow::NodeConfig::Shell { .. }
                | lattice::engine::workflow::NodeConfig::Http { .. }
                | lattice::engine::workflow::NodeConfig::File { .. }
                | lattice::engine::workflow::NodeConfig::Operation(_)
                | lattice::engine::workflow::NodeConfig::OperationPack(_)
                | lattice::engine::workflow::NodeConfig::Agent(_),
            ) => true,
            Some(lattice::engine::workflow::NodeConfig::Subworkflow(config)) => store
                .load_workflow(&config.workflow_name)
                .ok()
                .flatten()
                .is_some_and(|child| visit(store, &child, visiting)),
            _ => false,
        });
        visiting.remove(&workflow.meta.name);
        requires
    }
    let mut visiting = std::collections::BTreeSet::new();
    visit(store, workflow, &mut visiting)
}

fn preflight_headless_snapshot_run(
    store: &Store,
    app_config: &config::AppConfig,
    args: &RunCommandArgs,
    workflow: &lattice::engine::Workflow,
    root_bindings: &std::collections::BTreeMap<String, PathBuf>,
    require_effect_authority: bool,
) -> Result<(), headless::HeadlessRunError> {
    let diagnostics = workflow_validation::validate_workflow(workflow);
    if workflow_validation::has_fatal_diagnostics(&diagnostics) {
        return Err(headless::HeadlessRunError::Validation(workflow_validation::fatal_diagnostics(&diagnostics)));
    }
    let _ = lattice::engine::WorkflowCatalogRepository::from_repository(store)?;
    let cancellation = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cas_options = CliCasExecutionOptions::from_run_args(args)?;
    let _ = build_headless_snapshot_executor(app_config, workflow, cancellation, &cas_options)?;
    if args.allow_local_effects {
        headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(
            workflow,
            lattice::engine::RunId(0),
            root_bindings.clone(),
        )
        .map_err(|error| {
            headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                severity: workflow_validation::DiagnosticSeverity::Fatal,
                node_id: None,
                port_id: None,
                message: format!("local authority binding failed: {error}"),
            }])
        })?;
    } else if app_config.effect_authority.is_some() {
        app_config.effect_authority_provider().load(lattice::engine::RunId(0), None).map_err(|error| {
            headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
                code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
                severity: workflow_validation::DiagnosticSeverity::Fatal,
                node_id: None,
                port_id: None,
                message: error.to_string(),
            }])
        })?;
    } else if require_effect_authority && workflow_requires_effect_authority(store, workflow) {
        return Err(headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
            code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
            severity: workflow_validation::DiagnosticSeverity::Fatal,
            node_id: None,
            port_id: None,
            message: "effectful workflow requires --allow-local-effects or a configured effect_authority profile"
                .to_string(),
        }]));
    }
    Ok(())
}

fn effective_resume_root_bindings(
    args: &RunCommandArgs,
    app_config: &config::AppConfig,
    root_bindings: &std::collections::BTreeMap<String, PathBuf>,
) -> std::collections::BTreeMap<String, PathBuf> {
    if args.allow_local_effects {
        return root_bindings.clone();
    }
    if let Some(profile_path) = app_config.effect_authority.as_deref()
        && let Some(profile_roots) = lattice::engine::effect::standalone::load_profile_roots(profile_path)
    {
        return profile_roots;
    }
    std::collections::BTreeMap::new()
}

/// Admit inputs when any were read, then reserve the run; without inputs, the run path and
/// its records are unchanged. `None` means a failure was already reported.
async fn execute_headless_run(
    store: &Store,
    app_config: &config::AppConfig,
    args: &RunCommandArgs,
    inputs: Option<ReadInputs<'_>>,
    env_overrides: &[(String, String)],
    root_bindings: &std::collections::BTreeMap<String, PathBuf>,
    resume_target: Option<headless::resume::ResumeTarget>,
) -> Option<Result<lattice::headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    let has_cas_override = args.cas_dir.as_ref().is_some_and(|path| !path.as_os_str().is_empty())
        || args.aspen_iroh_spec.as_ref().is_some_and(|path| !path.as_os_str().is_empty());
    let has_execution_overrides = args.allow_local_effects
        || !env_overrides.is_empty()
        || !root_bindings.is_empty()
        || resume_target.is_some()
        || has_cas_override;
    if let Some(read) = inputs {
        debug_assert!(
            env_overrides.is_empty(),
            "--env overrides must be rejected alongside --input in prepare_headless_run"
        );
        // Every input check runs before a run id is reserved or any record is written.
        let admitted =
            lattice::workflow_template::admit_saved_inputs(store, &args.workflow, read.catalog_root, &read.raw)
                .inspect_err(|error| eprintln!("Run failed: {error}"))
                .ok()?;
        if !has_execution_overrides {
            if let Err(error) = preflight_headless_snapshot_run(
                store,
                app_config,
                args,
                admitted.bundle().workflow(),
                root_bindings,
                true,
            ) {
                return Some(Err(error));
            }
            let (sender, handle) = spawn_progress_stream(admitted.bundle().workflow(), args.progress);
            let result = admitted.run_with_app_config_and_progress(store, app_config, sender).await;
            finish_progress_stream(handle).await;
            return Some(result);
        }
        let (workflow, identity) =
            admitted.into_verified_run_parts().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
        let effective_roots = effective_resume_root_bindings(args, app_config, root_bindings);
        let resume_context = headless::resume::ResumeVerificationContext {
            env_overrides,
            root_bindings: &effective_roots,
        };
        let resume_checkpoint = match resume_target {
            Some(target) => {
                match headless::resume::load_resume_checkpoint_for_inputs_with_context(
                    store,
                    &workflow,
                    target,
                    Some(&identity),
                    &resume_context,
                ) {
                    Ok((prior_run_id, checkpoint)) => {
                        info!(
                            workflow = %workflow.meta.name,
                            prior_run_id = prior_run_id.0,
                            restored_nodes = checkpoint.len(),
                            "loaded durable resume checkpoint for bound inputs"
                        );
                        checkpoint
                    }
                    Err(error) => {
                        eprintln!("Run failed: {error}");
                        return None;
                    }
                }
            }
            None => Vec::new(),
        };
        if let Err(error) = preflight_headless_snapshot_run(store, app_config, args, &workflow, root_bindings, true) {
            return Some(Err(error));
        }
        let run_id = store
            .reserve_run_with_inputs(&identity)
            .inspect_err(|error| eprintln!("Run failed: {error}"))
            .ok()?;
        return execute_headless_snapshot_with_overrides(
            store,
            app_config,
            args,
            workflow,
            run_id,
            env_overrides,
            root_bindings,
            &resume_checkpoint,
        )
        .await;
    }
    if has_execution_overrides {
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
        let effective_roots = effective_resume_root_bindings(args, app_config, root_bindings);
        let resume_context = headless::resume::ResumeVerificationContext {
            env_overrides,
            root_bindings: &effective_roots,
        };
        let resume_checkpoint = match resume_target {
            Some(target) => match headless::resume::load_resume_checkpoint_for_inputs_with_context(
                store,
                &workflow,
                target,
                None,
                &resume_context,
            ) {
                Ok((prior_run_id, checkpoint)) => {
                    info!(
                        workflow = %workflow.meta.name,
                        prior_run_id = prior_run_id.0,
                        restored_nodes = checkpoint.len(),
                        "loaded durable resume checkpoint"
                    );
                    checkpoint
                }
                Err(error) => {
                    eprintln!("Run failed: {error}");
                    return None;
                }
            },
            None => Vec::new(),
        };
        if let Err(error) = preflight_headless_snapshot_run(store, app_config, args, &workflow, root_bindings, false) {
            return Some(Err(error));
        }
        let run_id = store.next_run_id().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
        return execute_headless_snapshot_with_overrides(
            store,
            app_config,
            args,
            workflow,
            run_id,
            env_overrides,
            root_bindings,
            &resume_checkpoint,
        )
        .await;
    }
    let run_id = store.next_run_id().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
    if args.progress == RunProgressFormat::None {
        return Some(headless::run_saved_workflow_with_app_config(store, &args.workflow, run_id, app_config).await);
    }
    let (sender, handle) = match store.load_workflow(&args.workflow) {
        Ok(Some(workflow)) => spawn_progress_stream(&workflow, args.progress),
        Ok(None) | Err(_) => (None, None),
    };
    let result =
        headless::run_saved_workflow_with_app_config_and_progress(store, &args.workflow, run_id, app_config, sender)
            .await;
    finish_progress_stream(handle).await;
    Some(result)
}

fn print_json_pretty<T: serde::Serialize>(label: &str, value: &T) -> ExitCode {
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

fn finish_cli_result(label: &str, result: Result<ExitCode, String>) -> ExitCode {
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{label} failed: {error}");
            ExitCode::FAILURE
        }
    }
}

struct PreparedHeadlessRun<'a> {
    env_overrides: Vec<(String, String)>,
    root_bindings: std::collections::BTreeMap<String, PathBuf>,
    search_attributes: lattice_core::SearchAttributes,
    inputs: Option<ReadInputs<'a>>,
    resume_target: Option<headless::resume::ResumeTarget>,
    workflow_inputs_blake3: String,
    store: Store,
}

fn prepare_headless_run<'a>(
    app_config: &config::AppConfig,
    catalog_root: &'a Path,
    args: &RunCommandArgs,
) -> Result<PreparedHeadlessRun<'a>, String> {
    if args.record_cassette.is_some() && args.replay_cassette.is_some() {
        return Err("--record-cassette and --replay-cassette cannot be used together".to_string());
    }
    if args.resume.is_some() && args.replay_cassette.is_some() {
        return Err("--resume and --replay-cassette cannot be used together".to_string());
    }
    let resume_target = args
        .resume
        .as_deref()
        .map(headless::resume::ResumeTarget::parse)
        .transpose()
        .map_err(|error| error.to_string())?;
    let env_overrides = parse_env_overrides(&args.env)?;
    let root_bindings = parse_root_bindings(&args.root)?;
    if !root_bindings.is_empty() && !args.allow_local_effects {
        return Err("--root requires --allow-local-effects".to_string());
    }
    let search_attributes = parse_search_attributes(&args.attr)?;
    // Read inputs before opening the store, so a refused input file never holds its lock.
    let inputs = args.input.read(catalog_root).map_err(|error| error.to_string())?;
    if inputs.is_some() && !env_overrides.is_empty() {
        return Err(
            "--env cannot be combined with --input or --input-file: mutating shell environment after template admission causes bound workflow revision drift; declare workflow parameters in the template manifest instead"
                .to_string(),
        );
    }
    let workflow_inputs_blake3 = compute_workflow_inputs_blake3(inputs.as_ref(), &env_overrides);
    let store = open_store(app_config).map_err(|error| error.to_string())?;
    Ok(PreparedHeadlessRun {
        env_overrides,
        root_bindings,
        search_attributes,
        inputs,
        resume_target,
        workflow_inputs_blake3,
        store,
    })
}

async fn run_headless_command(app_config: &config::AppConfig, catalog_root: &Path, args: &RunCommandArgs) -> ExitCode {
    let PreparedHeadlessRun {
        env_overrides,
        root_bindings,
        search_attributes,
        inputs,
        resume_target,
        workflow_inputs_blake3,
        store,
    } = match prepare_headless_run(app_config, catalog_root, args) {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("Run failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Some(result) =
        execute_headless_run(&store, app_config, args, inputs, &env_overrides, &root_bindings, resume_target).await
    else {
        return ExitCode::FAILURE;
    };

    match result {
        Ok(summary) => {
            // Post-commit auxiliary indexing & cassette export must never suppress the
            // committed run_id or misreport committed work as a run failure.
            let mut auxiliary_warnings = Vec::new();
            if let Err(error) = index_run_search_record(&app_config.data_dir, &summary, &search_attributes) {
                auxiliary_warnings.push(format!("search attribute indexing failed: {error}"));
            }
            if let Some(cassette_dir) = &args.record_cassette
                && let Err(error) =
                    record_run_cassette(&store, &app_config.data_dir, &summary, &workflow_inputs_blake3, cassette_dir)
            {
                auxiliary_warnings.push(format!("cassette recording failed: {error}"));
            }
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
            for warning in &auxiliary_warnings {
                eprintln!(
                    "Warning: run {} committed ({:?}), auxiliary step failed: {warning}",
                    summary.run_id.0, summary.status
                );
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
        lattice::engine::workflow::NodeConfig::OperationPack(_) => "operation_pack",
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
    finish_cli_result(
        "Workflow list",
        (|| -> Result<ExitCode, String> {
            let store = open_store(app_config).map_err(|error| error.to_string())?;
            let mut names = store.list_workflows().map_err(|error| error.to_string())?;
            names.sort();
            let mut entries = Vec::with_capacity(names.len());
            for name in names {
                let Some(workflow) = store.load_workflow(&name).map_err(|error| format!("for '{name}': {error}"))?
                else {
                    continue;
                };
                let revision =
                    orchestration::workflow_revision(&workflow).map_err(|error| format!("for '{name}': {error}"))?;
                let content_hash = revision.content_hash.to_string();
                entries.push(WorkflowListEntry {
                    name: workflow.meta.name,
                    workflow_revision: format!("blake3:{content_hash}"),
                    content_hash,
                    node_count: workflow.graph.node_count(),
                    edge_count: workflow.graph.edges().len(),
                });
            }
            Ok(match output {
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
                RunOutputFormat::Json => print_json_pretty("Workflow list", &entries),
            })
        })(),
    )
}

fn run_workflow_show_command(app_config: &config::AppConfig, name: &str, output: RunOutputFormat) -> ExitCode {
    finish_cli_result(
        "Workflow show",
        (|| -> Result<ExitCode, String> {
            let store = open_store(app_config).map_err(|error| error.to_string())?;
            let workflow = store
                .load_workflow(name)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("workflow not found: {name}"))?;
            let revision = orchestration::workflow_revision(&workflow).map_err(|error| error.to_string())?;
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
                        kind: workflow.node_config(node.id).map_or("unknown", node_config_kind_label),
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
            Ok(match output {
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
                        println!("  edge {}:{} -> {}:{}", edge.from_node, edge.from_port, edge.to_node, edge.to_port,);
                    }
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Workflow show", &report),
            })
        })(),
    )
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
    finish_cli_result(
        "Triggers",
        (|| -> Result<ExitCode, String> {
            let store = open_store(app_config).map_err(|error| error.to_string())?;
            let rendered = match &args.command {
                TriggerCliCommand::List => {
                    render_trigger_list(&store.list_triggers().map_err(|error| error.to_string())?)
                }
                TriggerCliCommand::History { limit } => {
                    render_trigger_history(&store.list_trigger_runs(*limit).map_err(|error| error.to_string())?)
                }
            };
            print!("{rendered}");
            Ok(ExitCode::SUCCESS)
        })(),
    )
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

    if args.check {
        let revision = match lattice::orchestration::workflow_revision(&workflow) {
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
fn init_config(config_path: &Path, data_dir_override: Option<&Path>) -> Result<(), lattice::error::Error> {
    lattice::workflow_template::initialize_with_data_dir(config_path, data_dir_override)
        .map(|report| {
            debug_assert!(!report.created.is_empty());
        })
        .map_err(|error| lattice::error::Error::Config {
            message: error.to_string(),
        })
}

fn now_epoch_ms_u64() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)
}

fn parse_typed_search_attr_value(raw: &str) -> lattice_core::temporal::SearchAttributeValue {
    match raw {
        "true" => lattice_core::temporal::SearchAttributeValue::Bool(true),
        "false" => lattice_core::temporal::SearchAttributeValue::Bool(false),
        other => match other.parse::<i64>() {
            Ok(int_val) => lattice_core::temporal::SearchAttributeValue::Int(int_val),
            Err(_) => lattice_core::temporal::SearchAttributeValue::String(other.to_string()),
        },
    }
}

fn search_attr_value_to_json(value: &lattice_core::temporal::SearchAttributeValue) -> serde_json::Value {
    match value {
        lattice_core::temporal::SearchAttributeValue::String(s) => serde_json::Value::String(s.clone()),
        lattice_core::temporal::SearchAttributeValue::Int(i) => serde_json::Value::Number((*i).into()),
        lattice_core::temporal::SearchAttributeValue::Bool(b) => serde_json::Value::Bool(*b),
    }
}

fn parse_search_attributes(entries: &[String]) -> Result<lattice_core::temporal::SearchAttributes, String> {
    let mut attrs = lattice_core::temporal::SearchAttributes::new();
    for entry in entries {
        let Some((key, raw_val)) = entry.split_once('=') else {
            return Err("invalid --attr argument: expected KEY=VAL".to_string());
        };
        let value = parse_typed_search_attr_value(raw_val);
        attrs.insert(key.to_string(), value).map_err(|error| format!("invalid --attr `{key}`: {error}"))?;
    }
    attrs.validate().map_err(|error| error.to_string())?;
    Ok(attrs)
}

fn parse_where_filters(entries: &[String]) -> Result<Vec<(String, serde_json::Value)>, String> {
    let mut filters = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((key, raw_val)) = entry.split_once('=') else {
            return Err("invalid --where argument: expected KEY=VAL".to_string());
        };
        let typed = parse_typed_search_attr_value(raw_val);
        filters.push((key.to_string(), search_attr_value_to_json(&typed)));
    }
    Ok(filters)
}

fn resolve_workflow_revision_strict(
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

fn compute_workflow_inputs_blake3(inputs: Option<&ReadInputs<'_>>, env_overrides: &[(String, String)]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.cassette.workflow-inputs.v1\0");
    if let Some(read_inputs) = inputs {
        hasher.update(&(read_inputs.raw.len() as u64).to_le_bytes());
        for (name, raw_val) in &read_inputs.raw {
            hasher.update(&(name.len() as u64).to_le_bytes());
            hasher.update(name.as_bytes());
            let debug_val = format!("{raw_val:?}");
            hasher.update(&(debug_val.len() as u64).to_le_bytes());
            hasher.update(debug_val.as_bytes());
        }
    } else {
        hasher.update(&0u64.to_le_bytes());
    }
    let mut canonical_env = std::collections::BTreeMap::new();
    for (key, value) in env_overrides {
        canonical_env.insert(key.as_str(), value.as_str());
    }
    hasher.update(&(canonical_env.len() as u64).to_le_bytes());
    for (key, value) in canonical_env {
        hasher.update(&(key.len() as u64).to_le_bytes());
        hasher.update(key.as_bytes());
        hasher.update(&(value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn record_run_cassette(
    store: &Store,
    data_dir: &Path,
    summary: &headless::HeadlessRunSummary,
    workflow_inputs_blake3: &str,
    cassette_dir: &Path,
) -> Result<PathBuf, String> {
    let workflow = store
        .load_workflow(&summary.workflow_name)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("workflow not found: {}", summary.workflow_name))?;
    let revision = orchestration::workflow_revision(&workflow).map_err(|error| error.to_string())?;
    let workflow_revision = format!("blake3:{}", revision.content_hash);
    let details = store
        .load_run_details(summary.run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("run details not found for run {}", summary.run_id.0))?;
    let replay_events =
        store.load_run_replay_events(summary.run_id).map_err(|error| error.to_string())?.unwrap_or_default();

    let mut artifacts_by_node: std::collections::BTreeMap<u64, std::collections::BTreeMap<String, String>> =
        std::collections::BTreeMap::new();
    for event in &replay_events {
        if let (Some(node_id), Some(artifact)) = (event.node_id, &event.artifact) {
            artifacts_by_node
                .entry(node_id)
                .or_default()
                .insert(artifact.backend_ref.clone(), artifact.content_hash.clone());
        }
    }

    let run_status = serde_json::to_value(summary.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{:?}", summary.status).to_ascii_lowercase());

    let mut recorder =
        lattice::temporal_runtime::CassetteRecorder::new(&summary.workflow_name, &workflow_revision, summary.run_id.0)
            .with_workflow_inputs_blake3(workflow_inputs_blake3)
            .with_run_status(run_status);

    let mut nodes = details.nodes;
    nodes.sort_by_key(|node| node.node_id.0);
    for node in &nodes {
        let input_hash = node
            .input_hash
            .clone()
            .ok_or_else(|| format!("missing executor-produced StepResult.input_hash for node {}", node.node_id.0))?;
        let mut ports = std::collections::BTreeMap::new();
        for output in &node.outputs {
            ports.insert(format!("{}:{}", output.port_id.0, output.port_label), output.text.clone());
        }
        let stdout = node.outputs.iter().map(|output| output.text.as_str()).collect::<Vec<_>>().join("\n");
        let stderr = node.error.as_deref().unwrap_or("");
        let (node_status, exit_code) = match node.status {
            lattice::store::RunNodeDetailStatus::Completed => ("completed", 0),
            lattice::store::RunNodeDetailStatus::Failed => ("failed", 1),
            lattice::store::RunNodeDetailStatus::Skipped => ("skipped", 0),
            lattice::store::RunNodeDetailStatus::Pending => ("pending", 1),
            lattice::store::RunNodeDetailStatus::Running => ("running", 1),
        };
        let node_artifacts = artifacts_by_node.remove(&node.node_id.0).unwrap_or_default();
        recorder
            .record_node_detailed(
                node.node_id.0,
                &node.node_label,
                input_hash,
                node_status,
                &stdout,
                stderr,
                exit_code,
                ports,
                node_artifacts,
            )
            .map_err(|error| error.to_string())?;
    }
    let (path, manifest) = recorder.write_to_dir(cassette_dir).map_err(|error| error.to_string())?;

    // Pin the manifest digest in the trusted control DB; remove the cassette if pinning fails
    // so an unauthenticated cassette is never published.
    let pin_result = (|| -> Result<(), String> {
        let db = lattice::temporal_control::open_shared_database(data_dir)?;
        let signal_store =
            lattice::temporal_control::SignalQueryStore::from_database(db).map_err(|error| error.to_string())?;
        signal_store
            .save_cassette_receipt(&lattice::temporal_control::CassetteReceipt {
                run_id: manifest.run_id,
                workflow_name: manifest.workflow_name.clone(),
                workflow_revision: manifest.workflow_revision.clone(),
                manifest_blake3: manifest.manifest_blake3.clone(),
            })
            .map_err(|error| error.to_string())
    })();
    if let Err(err) = pin_result {
        let _ = std::fs::remove_file(&path);
        return Err(err);
    }

    Ok(path)
}

#[derive(serde::Serialize)]
struct CassetteReplaySummaryJson {
    replay: bool,
    workflow_name: String,
    workflow_revision: String,
    workflow_inputs_blake3: String,
    run_id: u64,
    nodes_replayed: usize,
    status: String,
    entries: Vec<lattice::temporal_runtime::CassetteEntry>,
}

fn run_cassette_replay_command(app_config: &config::AppConfig, catalog_root: &Path, args: &RunCommandArgs) -> ExitCode {
    if args.record_cassette.is_some() {
        eprintln!("Replay failed: --record-cassette and --replay-cassette cannot be used together");
        return ExitCode::FAILURE;
    }
    if args.resume.is_some() {
        eprintln!("Replay failed: --resume and --replay-cassette cannot be used together");
        return ExitCode::FAILURE;
    }
    let Some(cassette_dir) = args.replay_cassette.as_deref() else {
        return ExitCode::FAILURE;
    };
    let env_overrides = match parse_env_overrides(&args.env) {
        Ok(overrides) => overrides,
        Err(error) => {
            eprintln!("Replay failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let inputs = match args.input.read(catalog_root) {
        Ok(inputs) => inputs,
        Err(error) => {
            eprintln!("Replay failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if inputs.is_some() && !env_overrides.is_empty() {
        eprintln!(
            "Replay failed: --env cannot be combined with --input or --input-file: mutating shell environment after template admission causes bound workflow revision drift"
        );
        return ExitCode::FAILURE;
    }
    let expected_inputs_blake3 = compute_workflow_inputs_blake3(inputs.as_ref(), &env_overrides);

    // Strictly read-only workflow load: never opens a writer, creates tables, or calls fence_pending.
    let store_path = config::store_path(&app_config.data_dir);
    let workflow = match Store::load_workflow_read_only(&store_path, &args.workflow) {
        Ok(Some(workflow)) => workflow,
        Ok(None) => {
            eprintln!("Replay failed: workflow not found: {}", args.workflow);
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Replay failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let revision = match orchestration::workflow_revision(&workflow) {
        Ok(revision) => revision,
        Err(error) => {
            eprintln!("Replay failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let expected_revision = format!("blake3:{}", revision.content_hash);

    // Load cassette first to read its run_id, then check for a trusted pinned receipt read-only.
    let adapter =
        match lattice::temporal_runtime::CassetteReplayAdapter::load_from_dir(cassette_dir, &expected_revision) {
            Ok(adapter) => adapter,
            Err(error) => {
                eprintln!("Replay failed: {error}");
                return ExitCode::FAILURE;
            }
        };

    // Require a matching trusted cassette receipt in the read-only control DB (never accept an unpinned
    // cassette).
    let pinned_receipt = match lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir) {
        Ok(Some(ro_db)) => {
            match lattice::temporal_control::SignalQueryStore::load_cassette_receipt_read_only(
                &ro_db,
                adapter.manifest().run_id,
            ) {
                Ok(Some(receipt)) => receipt,
                Ok(None) => {
                    eprintln!(
                        "Replay failed: no trusted cassette receipt pinned for run {}; refusing unauthenticated cassette",
                        adapter.manifest().run_id
                    );
                    return ExitCode::FAILURE;
                }
                Err(error) => {
                    eprintln!("Replay failed: could not read cassette receipt: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Ok(None) => {
            eprintln!("Replay failed: trusted control receipt database not found; refusing unauthenticated cassette");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Replay failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if pinned_receipt.workflow_name != workflow.meta.name || pinned_receipt.workflow_revision != expected_revision {
        eprintln!(
            "Replay failed: trusted receipt binding mismatch (expected {}@{}, receipt {}@{})",
            workflow.meta.name, expected_revision, pinned_receipt.workflow_name, pinned_receipt.workflow_revision
        );
        return ExitCode::FAILURE;
    }

    if let Err(error) = adapter.verify_binding(
        &workflow.meta.name,
        Some(&expected_inputs_blake3),
        Some(&pinned_receipt.manifest_blake3),
    ) {
        eprintln!("Replay failed: {error}");
        return ExitCode::FAILURE;
    }

    let mut node_ids: Vec<u64> = workflow.graph.nodes().map(|node| node.id.0).collect();
    node_ids.sort_unstable();
    let mut replayed_entries = Vec::with_capacity(node_ids.len());
    let mut any_node_failed = false;
    for node_id in node_ids {
        let Some(recorded) = adapter.manifest().entries.iter().find(|e| e.node_id == node_id) else {
            eprintln!("Replay failed: cassette missing recorded entry for node {node_id}");
            return ExitCode::FAILURE;
        };
        match adapter.replay_node(node_id, &recorded.input_hash) {
            Ok(entry) => {
                if entry.exit_code != 0 || entry.node_status == "failed" {
                    any_node_failed = true;
                }
                replayed_entries.push(entry.clone());
            }
            Err(error) => {
                eprintln!("Replay failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    }

    let recorded_status = adapter.manifest().run_status.clone();
    let succeeded = matches!(recorded_status.as_str(), "succeeded" | "completed") && !any_node_failed;
    let summary = CassetteReplaySummaryJson {
        replay: true,
        workflow_name: workflow.meta.name.clone(),
        workflow_revision: expected_revision,
        workflow_inputs_blake3: expected_inputs_blake3,
        run_id: adapter.manifest().run_id,
        nodes_replayed: replayed_entries.len(),
        status: recorded_status,
        entries: replayed_entries,
    };
    let exit_code = if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    match args.output {
        RunOutputFormat::Text => {
            println!(
                "Replayed workflow '{}' (run_id={}, nodes_replayed={}, status={})",
                summary.workflow_name, summary.run_id, summary.nodes_replayed, summary.status,
            );
            exit_code
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(&summary) {
            Ok(rendered) => {
                println!("{rendered}");
                exit_code
            }
            Err(error) => {
                eprintln!("Replay failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn index_run_search_record(
    data_dir: &Path,
    summary: &headless::HeadlessRunSummary,
    attrs: &lattice_core::temporal::SearchAttributes,
) -> Result<(), String> {
    let db = lattice::temporal_control::open_shared_database(data_dir)?;
    let store = lattice::temporal_control::SignalQueryStore::from_database(db).map_err(|error| error.to_string())?;
    let mut search_attributes = std::collections::BTreeMap::new();
    for (key, value) in attrs.iter() {
        search_attributes.insert(key.clone(), search_attr_value_to_json(value));
    }
    let status = serde_json::to_value(summary.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{:?}", summary.status).to_ascii_lowercase());
    let record = lattice::temporal_control::RunSearchRecord {
        run_id: summary.run_id.0,
        workflow_name: summary.workflow_name.clone(),
        status,
        search_attributes,
        latest_heartbeat: None,
    };
    store.upsert_run_record(record).map_err(|error| error.to_string())
}

fn run_runs_list_command(
    app_config: &config::AppConfig,
    where_filters: &[String],
    output: RunOutputFormat,
) -> ExitCode {
    finish_cli_result(
        "Runs list",
        (|| -> Result<ExitCode, String> {
            let filters = parse_where_filters(where_filters)?;
            let records = match lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir)
                .map_err(|error| error.to_string())?
            {
                None => Vec::new(),
                Some(ro_db) => {
                    lattice::temporal_control::SignalQueryStore::query_runs_where_clauses_read_only(&ro_db, &filters)
                        .map_err(|error| error.to_string())?
                }
            };
            Ok(match output {
                RunOutputFormat::Text => {
                    if records.is_empty() {
                        println!("No matching runs");
                    } else {
                        for record in &records {
                            println!(
                                "run {} | {} | {} | attrs={}",
                                record.run_id,
                                record.workflow_name,
                                record.status,
                                serde_json::to_string(&record.search_attributes).unwrap_or_else(|_| "{}".to_string()),
                            );
                        }
                    }
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Runs list", &records),
            })
        })(),
    )
}

fn run_runs_signal_command(
    app_config: &config::AppConfig,
    run_id: u64,
    signal_name: &str,
    payload_raw: &str,
    allow_local_effects: bool,
    output: RunOutputFormat,
) -> ExitCode {
    if !allow_local_effects {
        eprintln!(
            "Signal failed: unauthorized signal '{signal_name}' for run {run_id}; pass --allow-local-effects to authorize mutating local signal state"
        );
        return ExitCode::FAILURE;
    }
    let payload: serde_json::Value = match serde_json::from_str(payload_raw) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Signal failed: invalid JSON payload: {error}");
            return ExitCode::FAILURE;
        }
    };

    // Resolve authoritative active run and pinned workflow signal declaration before mutating state.
    let store_path = config::store_path(&app_config.data_dir);
    let run_record = match Store::load_run_read_only(&store_path, lattice::engine::RunId(run_id)) {
        Ok(Some(record)) => record,
        Ok(None) => {
            eprintln!("Signal failed: run {run_id} not found in authoritative store");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Signal failed: could not load run {run_id}: {error}");
            return ExitCode::FAILURE;
        }
    };
    if run_record.finished_epoch_ms.is_some() {
        eprintln!("Signal failed: run {run_id} is already terminal and cannot accept signals");
        return ExitCode::FAILURE;
    }
    let workflow = match Store::load_workflow_read_only(&store_path, &run_record.workflow_name) {
        Ok(Some(workflow)) => workflow,
        Ok(None) => {
            eprintln!("Signal failed: workflow '{}' for run {run_id} not found", run_record.workflow_name);
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Signal failed: could not load workflow: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Some(spec) = workflow.signals.iter().find(|s| s.name == signal_name) else {
        eprintln!("Signal failed: signal '{signal_name}' is not declared on workflow '{}'", workflow.meta.name);
        return ExitCode::FAILURE;
    };

    let db = match lattice::temporal_control::open_shared_database(&app_config.data_dir) {
        Ok(db) => db,
        Err(error) => {
            eprintln!("Signal failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let store = match lattice::temporal_control::SignalQueryStore::from_database(db) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Signal failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let event = match store.send_signal(run_id, spec, payload, now_epoch_ms_u64(), allow_local_effects) {
        Ok(event) => event,
        Err(error) => {
            eprintln!("Signal failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    match output {
        RunOutputFormat::Text => {
            println!(
                "signal seq={} run={} name={} blake3={}",
                event.seq, event.run_id, event.signal_name, event.event_blake3,
            );
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(&event) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Signal failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run_runs_query_command(
    app_config: &config::AppConfig,
    run_id: u64,
    query_name: &str,
    output: RunOutputFormat,
) -> ExitCode {
    let ro_db = match lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir) {
        Ok(Some(db)) => db,
        Ok(None) => {
            eprintln!("Query failed: run {run_id} not found");
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("Query failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = match lattice::temporal_control::SignalQueryStore::query_run_read_only(&ro_db, run_id, query_name) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Query failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    match output {
        RunOutputFormat::Text => {
            println!("{result}");
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(&result) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Query failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run_lineage_show_read_only(app_config: &config::AppConfig, command: &LineageCliCommand) -> ExitCode {
    let LineageCliCommand::Show { root_run_id, output } = command else {
        unreachable!("run_lineage_show_read_only handles only LineageCliCommand::Show");
    };
    let chain = match lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir) {
        Ok(None) => Vec::new(),
        Ok(Some(ro_db)) => {
            match lattice::temporal_control::ContinueAsNewLedger::lineage_read_only(&ro_db, *root_run_id) {
                Ok(chain) => chain,
                Err(error) => {
                    eprintln!("Lineage show failed: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Err(error) => {
            eprintln!("Lineage show failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    render_lineage_chain(*root_run_id, &chain, *output)
}

fn render_lineage_chain(
    root_run_id: u64,
    chain: &[lattice::temporal_control::GenerationEdge],
    output: RunOutputFormat,
) -> ExitCode {
    match output {
        RunOutputFormat::Text => {
            if chain.is_empty() {
                println!("No lineage edges for root run {root_run_id}");
            } else {
                for edge in chain {
                    println!(
                        "G{} | {} -> {} | {} | budget={} | blake3={}",
                        edge.generation_index,
                        edge.parent_run_id,
                        edge.child_run_id,
                        edge.workflow_name,
                        edge.remaining_budget_units,
                        edge.handoff_blake3,
                    );
                }
            }
            ExitCode::SUCCESS
        }
        RunOutputFormat::Json => match serde_json::to_string_pretty(chain) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Lineage show failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run_lineage_command(app_config: &config::AppConfig, args: &LineageCommandArgs) -> ExitCode {
    match &args.command {
        LineageCliCommand::Show { .. } => run_lineage_show_read_only(app_config, &args.command),
        LineageCliCommand::Admit {
            parent_run_id,
            workflow,
            generation,
            max_generations: _caller_max_generations,
            remaining_budget,
            inputs,
            approved,
            require_approval: _caller_require_approval,
            workflow_revision,
            output,
        } => {
            let next_inputs = match inputs.as_deref() {
                Some(raw) => match serde_json::from_str::<serde_json::Value>(raw) {
                    Ok(value) => value,
                    Err(error) => {
                        eprintln!("Lineage admit failed: invalid --inputs JSON: {error}");
                        return ExitCode::FAILURE;
                    }
                },
                None => serde_json::json!({}),
            };

            // Verify authoritative terminal parent run and pinned ContinueAsNewPolicy.
            let store_path = config::store_path(&app_config.data_dir);
            let parent_record = match Store::load_run_read_only(&store_path, lattice::engine::RunId(*parent_run_id)) {
                Ok(Some(record)) => record,
                Ok(None) => {
                    eprintln!("Lineage admit failed: parent run {parent_run_id} not found in authoritative store");
                    return ExitCode::FAILURE;
                }
                Err(error) => {
                    eprintln!("Lineage admit failed: could not load parent run {parent_run_id}: {error}");
                    return ExitCode::FAILURE;
                }
            };
            if parent_record.finished_epoch_ms.is_none() {
                eprintln!(
                    "Lineage admit failed: parent run {parent_run_id} is not terminal and cannot continue-as-new"
                );
                return ExitCode::FAILURE;
            }
            if parent_record.workflow_name != *workflow {
                eprintln!(
                    "Lineage admit failed: parent run {parent_run_id} belongs to workflow '{}', not '{workflow}'",
                    parent_record.workflow_name
                );
                return ExitCode::FAILURE;
            }
            let saved_workflow = match Store::load_workflow_read_only(&store_path, workflow) {
                Ok(Some(wf)) => wf,
                Ok(None) => {
                    eprintln!("Lineage admit failed: workflow '{workflow}' not found");
                    return ExitCode::FAILURE;
                }
                Err(error) => {
                    eprintln!("Lineage admit failed: could not load workflow '{workflow}': {error}");
                    return ExitCode::FAILURE;
                }
            };
            let Some(pinned_policy) = saved_workflow.continue_as_new.as_ref() else {
                eprintln!(
                    "Lineage admit failed: workflow '{workflow}' does not declare a pinned continue_as_new policy"
                );
                return ExitCode::FAILURE;
            };
            let resolved_revision =
                match resolve_workflow_revision_strict(app_config, workflow, workflow_revision.as_deref()) {
                    Ok(rev) => rev,
                    Err(error) => {
                        eprintln!("Lineage admit failed: {error}");
                        return ExitCode::FAILURE;
                    }
                };

            let db = match lattice::temporal_control::open_shared_database(&app_config.data_dir) {
                Ok(db) => db,
                Err(error) => {
                    eprintln!("Lineage admit failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let ledger = match lattice::temporal_control::ContinueAsNewLedger::from_database(db) {
                Ok(ledger) => ledger,
                Err(error) => {
                    eprintln!("Lineage admit failed: {error}");
                    return ExitCode::FAILURE;
                }
            };

            let handoff = lattice::temporal_control::ContinueAsNewHandoff {
                parent_run_id: *parent_run_id,
                workflow_name: workflow.clone(),
                workflow_revision: resolved_revision,
                generation_index: *generation,
                remaining_budget_units: *remaining_budget,
                next_inputs,
                operator_approved: *approved,
            };
            let edge = match ledger.admit_next_generation(handoff, pinned_policy) {
                Ok(edge) => edge,
                Err(error) => {
                    eprintln!("Lineage admit failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match output {
                RunOutputFormat::Text => {
                    println!(
                        "admitted G{}: parent={} -> child={} workflow={} budget={}",
                        edge.generation_index,
                        edge.parent_run_id,
                        edge.child_run_id,
                        edge.workflow_name,
                        edge.remaining_budget_units,
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => match serde_json::to_string_pretty(&edge) {
                    Ok(rendered) => {
                        println!("{rendered}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("Lineage admit failed: {error}");
                        ExitCode::FAILURE
                    }
                },
            }
        }
    }
}

fn compute_queue_payload_blake3(
    queue_name: &str,
    item_id: &str,
    workflow_name: &str,
    run_id: u64,
    node_id: u64,
    caps: &[String],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.fleet_task_queue.item_payload.v1\0");
    hasher.update(queue_name.as_bytes());
    hasher.update(&[0]);
    hasher.update(item_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(workflow_name.as_bytes());
    hasher.update(&run_id.to_le_bytes());
    hasher.update(&node_id.to_le_bytes());
    for cap in caps {
        hasher.update(cap.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

fn run_queue_command(app_config: &config::AppConfig, args: &QueueCommandArgs) -> ExitCode {
    let db = match lattice::temporal_control::open_shared_database(&app_config.data_dir) {
        Ok(db) => db,
        Err(error) => {
            eprintln!("Queue failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let task_queue = match lattice::temporal_control::FleetTaskQueue::from_database(db) {
        Ok(queue) => queue,
        Err(error) => {
            eprintln!("Queue failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    match &args.command {
        QueueCliCommand::Enqueue {
            queue,
            item_id,
            workflow,
            run_id,
            node_id,
            cap,
            workflow_revision,
            output,
        } => {
            let resolved_revision =
                match resolve_workflow_revision_strict(app_config, workflow, workflow_revision.as_deref()) {
                    Ok(rev) => rev,
                    Err(error) => {
                        eprintln!("Queue enqueue failed: {error}");
                        return ExitCode::FAILURE;
                    }
                };
            let item = lattice::temporal_control::QueuedWorkItem {
                item_id: item_id.clone(),
                queue_name: queue.clone(),
                workflow_name: workflow.clone(),
                workflow_revision: resolved_revision,
                run_id: *run_id,
                node_id: *node_id,
                required_capabilities: cap.clone(),
                payload_blake3: compute_queue_payload_blake3(queue, item_id, workflow, *run_id, *node_id, cap),
            };
            let record = match task_queue.enqueue(item, now_epoch_ms_u64()) {
                Ok(record) => record,
                Err(error) => {
                    eprintln!("Queue enqueue failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match output {
                RunOutputFormat::Text => {
                    println!(
                        "enqueued item={} queue={} seq={} state={:?}",
                        record.item.item_id, record.item.queue_name, record.enqueue_seq, record.state,
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => match serde_json::to_string_pretty(&record) {
                    Ok(rendered) => {
                        println!("{rendered}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("Queue enqueue failed: {error}");
                        ExitCode::FAILURE
                    }
                },
            }
        }
        QueueCliCommand::Lease {
            queue,
            worker_id,
            cap,
            max_concurrent,
            lease_timeout_ms,
            output,
        } => {
            let queue_config = lattice::temporal_control::TaskQueueConfig {
                queue_name: queue.clone(),
                max_concurrent: *max_concurrent,
                lease_timeout_ms: *lease_timeout_ms,
            };
            let lease = match task_queue.lease_next(worker_id, cap, &queue_config, now_epoch_ms_u64()) {
                Ok(lease) => lease,
                Err(error) => {
                    eprintln!("Queue lease failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match output {
                RunOutputFormat::Text => {
                    match &lease {
                        Some(lease) => println!(
                            "leased item={} worker={} token={} expires_at_ms={}",
                            lease.item_id, lease.worker_id, lease.lease_token, lease.expires_at_ms,
                        ),
                        None => println!("No eligible work items on queue '{queue}'"),
                    }
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => match serde_json::to_string_pretty(&lease) {
                    Ok(rendered) => {
                        println!("{rendered}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("Queue lease failed: {error}");
                        ExitCode::FAILURE
                    }
                },
            }
        }
        QueueCliCommand::Heartbeat {
            item_id,
            lease_token,
            extend_ms,
            progress,
            output,
        } => {
            let progress_json = match progress.as_deref() {
                Some(raw) => match serde_json::from_str::<serde_json::Value>(raw) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        eprintln!("Queue heartbeat failed: invalid --progress JSON: {error}");
                        return ExitCode::FAILURE;
                    }
                },
                None => None,
            };
            let lease =
                match task_queue.heartbeat_lease(item_id, lease_token, now_epoch_ms_u64(), *extend_ms, progress_json) {
                    Ok(lease) => lease,
                    Err(error) => {
                        eprintln!("Queue heartbeat failed: {error}");
                        return ExitCode::FAILURE;
                    }
                };
            match output {
                RunOutputFormat::Text => {
                    println!(
                        "heartbeat item={} worker={} expires_at_ms={}",
                        lease.item_id, lease.worker_id, lease.expires_at_ms,
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => match serde_json::to_string_pretty(&lease) {
                    Ok(rendered) => {
                        println!("{rendered}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("Queue heartbeat failed: {error}");
                        ExitCode::FAILURE
                    }
                },
            }
        }
        QueueCliCommand::Complete {
            item_id,
            lease_token,
            output_digest,
            output,
        } => {
            let record = match task_queue.complete_lease(item_id, lease_token, output_digest, now_epoch_ms_u64()) {
                Ok(record) => record,
                Err(error) => {
                    eprintln!("Queue complete failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match output {
                RunOutputFormat::Text => {
                    println!(
                        "completed item={} state={:?} output_digest={}",
                        record.item.item_id,
                        record.state,
                        record.output_digest.as_deref().unwrap_or(""),
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => match serde_json::to_string_pretty(&record) {
                    Ok(rendered) => {
                        println!("{rendered}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("Queue complete failed: {error}");
                        ExitCode::FAILURE
                    }
                },
            }
        }
        QueueCliCommand::Reclaim { queue, output } => {
            let reclaimed = match task_queue.reclaim_expired_leases_for_queue(queue, now_epoch_ms_u64()) {
                Ok(ids) => ids,
                Err(error) => {
                    eprintln!("Queue reclaim failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let report = serde_json::json!({
                "queue": queue,
                "reclaimed_item_ids": reclaimed,
            });
            match output {
                RunOutputFormat::Text => {
                    println!("reclaimed {} expired leases for queue '{}'", reclaimed.len(), queue);
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => match serde_json::to_string_pretty(&report) {
                    Ok(rendered) => {
                        println!("{rendered}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("Queue reclaim failed: {error}");
                        ExitCode::FAILURE
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn log_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary log directory");
        let log_path = directory.path().join(super::LOG_FILE_NAME);
        super::open_log_file(&log_path).expect("log file opens");
        let mode = std::fs::metadata(&log_path).expect("log file exists").permissions().mode();
        assert_eq!(mode & 0o777, super::PRIVATE_LOG_FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn log_file_open_rejects_symlink() {
        let directory = tempfile::tempdir().expect("temporary log directory");
        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"keep").expect("victim file writes");
        let log_path = directory.path().join(super::LOG_FILE_NAME);
        std::os::unix::fs::symlink(&victim, &log_path).expect("log symlink creates");

        assert!(super::open_log_file(&log_path).is_err());
        assert_eq!(std::fs::read(victim).expect("victim file reads"), b"keep");
    }

    #[test]
    fn parse_root_bindings_accepts_valid_and_rejects_malformed_or_traversal() {
        let ok = super::parse_root_bindings(&[
            "audit=/tmp/kiln-ui-full-audit".to_string(),
            "artifacts=/var/tmp/lattice-artifacts".to_string(),
        ])
        .expect("valid root bindings parse");
        assert_eq!(ok.get("audit"), Some(&std::path::PathBuf::from("/tmp/kiln-ui-full-audit")));
        assert_eq!(ok.get("artifacts"), Some(&std::path::PathBuf::from("/var/tmp/lattice-artifacts")));

        assert!(super::parse_root_bindings(&["missing-eq".to_string()]).is_err());
        assert!(super::parse_root_bindings(&["=empty-name".to_string()]).is_err());
        assert!(super::parse_root_bindings(&["bad/name=/tmp".to_string()]).is_err());
        assert!(super::parse_root_bindings(&["rel=relative/path".to_string()]).is_err());
        assert!(super::parse_root_bindings(&["esc=/tmp/../etc".to_string()]).is_err());
        assert!(super::parse_root_bindings(&["dup=/tmp/a".to_string(), "dup=/tmp/b".to_string()]).is_err());
    }

    #[test]
    fn cli_cas_and_aspen_iroh_options_parse_and_fail_closed() {
        use clap::Parser;

        let dir = tempfile::tempdir().expect("tempdir");
        let valid_spec_path = dir.path().join("aspen-valid.json");
        let valid_spec = lattice::execution_binding::AspenIrohExecutorSpec {
            target_host: "aspen3".to_owned(),
            iroh_peer: Some("a".repeat(64)),
            compute_view: "rust-build".to_owned(),
            ram_mib: 4096,
            ttl_secs: 300,
            workspace_cas_root: dir.path().display().to_string(),
            fallback_local: false,
        };
        std::fs::write(&valid_spec_path, serde_json::to_vec(&valid_spec).expect("serialize spec")).expect("write spec");

        let parsed = super::Args::try_parse_from([
            "lattice",
            "run",
            "demo",
            "--cas-dir",
            &dir.path().display().to_string(),
            "--aspen-iroh-spec",
            &valid_spec_path.display().to_string(),
        ])
        .expect("valid cli args parse");
        let Some(super::CliCommand::Run(run_args)) = parsed.command else {
            panic!("expected Run subcommand");
        };
        let options = super::CliCasExecutionOptions::from_run_args(&run_args).expect("valid options");
        assert_eq!(options.cas_dir, Some(dir.path().to_path_buf()));
        assert_eq!(options.aspen_iroh_spec, Some(valid_spec));
        let _executor = options.apply_to_executor(lattice::engine::Executor::new()).expect("wire onto executor");

        // Invalid spec fails closed.
        let invalid_spec_path = dir.path().join("aspen-invalid.json");
        let invalid_spec = lattice::execution_binding::AspenIrohExecutorSpec {
            target_host: "aspen3; rm -rf /".to_owned(),
            iroh_peer: None,
            compute_view: "rust-build".to_owned(),
            ram_mib: 4096,
            ttl_secs: 300,
            workspace_cas_root: "/var/lib/kiln2/cas".to_owned(),
            fallback_local: false,
        };
        std::fs::write(&invalid_spec_path, serde_json::to_vec(&invalid_spec).expect("serialize"))
            .expect("write invalid spec");
        let parsed_invalid = super::Args::try_parse_from([
            "lattice",
            "run",
            "demo",
            "--aspen-iroh-spec",
            &invalid_spec_path.display().to_string(),
        ])
        .expect("cli args parse");
        let Some(super::CliCommand::Run(invalid_run_args)) = parsed_invalid.command else {
            panic!("expected Run subcommand");
        };
        assert!(super::CliCasExecutionOptions::from_run_args(&invalid_run_args).is_err());

        // Path-traversal CAS dir fails closed when applied to executor.
        let parsed_bad_cas =
            super::Args::try_parse_from(["lattice", "run", "demo", "--cas-dir", "/tmp/../etc"]).expect("parse");
        let Some(super::CliCommand::Run(bad_cas_args)) = parsed_bad_cas.command else {
            panic!("expected Run subcommand");
        };
        let bad_cas_opts = super::CliCasExecutionOptions::from_run_args(&bad_cas_args).expect("parse opts");
        assert!(bad_cas_opts.apply_to_executor(lattice::engine::Executor::new()).is_err());
    }

    #[test]
    fn post_quantum_tls_provider_prefers_x25519_mlkem768_and_installs_default() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let first_kx = provider.kx_groups.first().expect("aws-lc-rs provider exposes kx groups");
        assert_eq!(first_kx.name(), rustls::NamedGroup::X25519MLKEM768);

        super::install_post_quantum_tls_provider();
        let installed = rustls::crypto::CryptoProvider::get_default().expect("default provider installed");
        let installed_first_kx = installed.kx_groups.first().expect("installed provider exposes kx groups");
        assert_eq!(installed_first_kx.name(), rustls::NamedGroup::X25519MLKEM768);
    }
}
