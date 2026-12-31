//! Clap CLI argument definitions and output format enums for the `lattice` binary.

use std::path::Path;
use std::path::PathBuf;

use clap::Parser;
use clap::Subcommand;
use clap::ValueEnum;
use lattice::webhooks;

pub(crate) const DEFAULT_TRIGGER_HISTORY_LIMIT: usize = 20;
pub(crate) const DEFAULT_SCHEDULE_OCCURRENCE_LIMIT: u64 = 20;

// r[impl lattice.project_identity.canonical]
#[derive(Parser, Debug)]
#[command(
    name = "lattice",
    version,
    about = "Graph-native workflow automation in your terminal"
)]
pub(crate) struct Args {
    /// Enable verbose logging
    #[arg(short, long)]
    pub(crate) verbose: bool,

    /// Config file path (Nickel .ncl)
    #[arg(short, long)]
    pub(crate) config: Option<String>,

    /// Override data directory (store and logs); also written into config.ncl with --init
    #[arg(long, global = true, value_name = "PATH")]
    pub(crate) data_dir: Option<PathBuf>,

    /// Initialize config directory with defaults
    #[arg(long)]
    pub(crate) init: bool,

    #[command(subcommand)]
    pub(crate) command: Option<CliCommand>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum CliCommand {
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
pub(crate) struct RunCommandArgs {
    /// Saved workflow name to run
    pub(crate) workflow: String,

    /// Output format for the run summary
    #[arg(long, value_enum, default_value_t = RunOutputFormat::Text)]
    pub(crate) output: RunOutputFormat,

    /// Stream live per-node progress events on stderr (keeps stdout pure)
    #[arg(long, value_enum, default_value_t = RunProgressFormat::None)]
    pub(crate) progress: RunProgressFormat,

    #[command(flatten)]
    pub(crate) input: InputArgs,

    /// Explicitly authorize local effectful node execution (shell, file, network) for this workflow
    /// revision and run
    #[arg(long)]
    pub(crate) allow_local_effects: bool,

    /// Explicit runtime environment variable overrides (KEY=VAL), repeatable
    #[arg(long = "env", value_name = "KEY=VAL")]
    pub(crate) env: Vec<String>,

    /// Explicit named filesystem capability root bindings (NAME=PATH), repeatable (requires
    /// --allow-local-effects)
    #[arg(long = "root", value_name = "NAME=PATH")]
    pub(crate) root: Vec<String>,

    /// Record completed node outputs into <DIR>/cassette.json after the run completes
    #[arg(long, value_name = "DIR")]
    pub(crate) record_cassette: Option<PathBuf>,

    /// Cryptographically verify and replay <DIR>/cassette.json with zero live side effects
    #[arg(long, value_name = "DIR")]
    pub(crate) replay_cassette: Option<PathBuf>,

    /// Typed indexed search attributes (KEY=VAL: bool, int, or string), repeatable
    #[arg(long = "attr", value_name = "KEY=VAL")]
    pub(crate) attr: Vec<String>,

    /// Resume from a prior run in this store (`<run_id>` or `latest`), replaying completed node
    /// outputs as cache hits
    #[arg(long, value_name = "RUN_ID|latest")]
    pub(crate) resume: Option<String>,

    /// Shared BLAKE3 CAS action proof directory (also honors `LATTICE_CAS_DIR`)
    #[arg(long, env = lattice::execution_binding::LATTICE_CAS_DIR_ENV, value_name = "DIR")]
    pub(crate) cas_dir: Option<PathBuf>,

    /// Path to a JSON Aspen-Iroh remote executor spec (`lattice.aspen-iroh-executor-spec.v1`)
    #[arg(long, env = "LATTICE_ASPEN_IROH_SPEC", value_name = "PATH")]
    pub(crate) aspen_iroh_spec: Option<PathBuf>,
}

/// Typed inputs for a saved workflow retained from a parameterized workflow-template bundle.
#[derive(clap::Args, Debug)]
pub(crate) struct InputArgs {
    /// Typed input NAME=VALUE for a declared parameter; repeatable
    #[arg(long = "input", value_name = "NAME=VALUE")]
    pub(crate) inputs: Vec<String>,

    /// JSON object of typed inputs; a name may appear only once across both sources
    #[arg(long, value_name = "PATH")]
    pub(crate) input_file: Option<PathBuf>,
}

/// Raw inputs read before any store is opened, and the catalog to bind them through.
pub(crate) struct ReadInputs<'a> {
    pub(crate) catalog_root: &'a Path,
    pub(crate) raw: std::collections::BTreeMap<String, lattice::workflow_template::inputs::RawInput>,
}

impl InputArgs {
    /// Read the inputs, or `None` when no input flag was given.
    pub(crate) fn read<'a>(
        &self,
        catalog_root: &'a Path,
    ) -> Result<Option<ReadInputs<'a>>, lattice::workflow_template::Error> {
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
pub(crate) struct WorkflowCommandArgs {
    #[command(subcommand)]
    pub(crate) command: WorkflowCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum WorkflowCliCommand {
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
pub(crate) struct WorkflowResumeParser {
    #[command(flatten)]
    pub(crate) args: lattice::workflow::gate::cli::ResumeGroupArgs,
}

#[derive(clap::Args, Debug)]
pub(crate) struct RunsCommandArgs {
    #[command(subcommand)]
    pub(crate) command: RunsCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum RunsCliCommand {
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
pub(crate) struct LineageCommandArgs {
    #[command(subcommand)]
    pub(crate) command: LineageCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum LineageCliCommand {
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
pub(crate) struct QueueCommandArgs {
    #[command(subcommand)]
    pub(crate) command: QueueCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum QueueCliCommand {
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
pub(crate) struct AuthorityCommandArgs {
    #[command(subcommand)]
    pub(crate) command: AuthorityCliCommand,
}

#[derive(clap::Args, Debug)]
pub(crate) struct AuthorityGrantArgs {
    /// Saved workflow name to authorize
    pub(crate) workflow_name: String,

    /// Explicit named filesystem capability root bindings (NAME=ABS_PATH), repeatable
    #[arg(long = "root", value_name = "NAME=ABS_PATH")]
    pub(crate) root: Vec<String>,

    /// Grant lifetime (e.g. 30m, 24h, 30d, or integer seconds; default 24h)
    #[arg(
        long = "ttl",
        value_name = "DURATION",
        default_value = lattice::engine::effect::standalone::grant::DEFAULT_TTL
    )]
    pub(crate) ttl: String,

    /// Write authority profile to PATH (.ncl emits Nickel record; otherwise JSON; omitted prints
    /// JSON to stdout)
    #[arg(long = "output", short = 'o', value_name = "PATH")]
    pub(crate) output: Option<PathBuf>,

    /// Emit a ready-to-use Lattice config.ncl pointing data_dir at the active data dir and
    /// effect_authority at --output
    #[arg(long = "write-config", value_name = "PATH")]
    pub(crate) write_config: Option<PathBuf>,

    #[command(flatten)]
    pub(crate) input: InputArgs,
}

#[derive(Subcommand, Debug)]
pub(crate) enum AuthorityCliCommand {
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
pub(crate) struct WorkflowExchangeCommandArgs {
    #[command(subcommand)]
    pub(crate) command: WorkflowExchangeCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum WorkflowExchangeCliCommand {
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
pub(crate) struct ExportWorkflowArgs {
    /// Saved workflow name to export
    pub(crate) workflow: String,

    /// Author-source archive, or a Nickel file with --expanded
    pub(crate) output: PathBuf,

    /// Export the expanded materialized workflow instead of retained author source
    #[arg(long)]
    pub(crate) expanded: bool,
}

#[derive(clap::Args, Debug)]
pub(crate) struct ImportWorkflowArgs {
    /// Nickel workflow file to import
    pub(crate) path: PathBuf,
    /// Validate and lower the workflow without persisting it to the store.
    #[arg(long)]
    pub(crate) check: bool,
    /// Compile captured modules with the selected native graph-construction target.
    #[arg(long)]
    pub(crate) construction: bool,
    /// Additional explicitly captured relative modules (no ambient import resolution).
    #[arg(long, requires = "construction")]
    pub(crate) member: Vec<String>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct ImportN8nWorkflowArgs {
    /// n8n workflow JSON file to import
    pub(crate) path: PathBuf,

    /// Mapping report JSON file to write
    #[arg(long)]
    pub(crate) report: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct ExportN8nWorkflowArgs {
    /// Saved workflow name to export
    pub(crate) workflow: String,

    /// n8n workflow JSON file to write
    pub(crate) output: PathBuf,

    /// Mapping report JSON file to write
    #[arg(long)]
    pub(crate) report: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct SchedulerDaemonArgs {
    /// Explicit current time for deterministic daemon evaluation
    #[arg(long)]
    pub(crate) now_epoch_ms: Option<i64>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct SchedulerOccurrencesCommandArgs {
    #[command(subcommand)]
    pub(crate) command: SchedulerOccurrenceCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum SchedulerOccurrenceCliCommand {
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
pub(crate) struct TriggersCommandArgs {
    #[command(subcommand)]
    pub(crate) command: TriggerCliCommand,
}

#[derive(clap::Args, Debug)]
pub(crate) struct WebhookListenArgs {
    /// Bind address for the webhook HTTP listener
    #[arg(long, default_value = webhooks::DEFAULT_BIND_ADDR)]
    pub(crate) bind: String,

    /// Validate listener inputs and exit without binding a socket
    #[arg(long)]
    pub(crate) dry_run: bool,

    /// Maximum accepted request body size in bytes
    #[arg(long, default_value_t = webhooks::DEFAULT_MAX_BODY_BYTES)]
    pub(crate) max_body_bytes: usize,
}

#[derive(clap::Args, Debug)]
pub(crate) struct OrchestrationCommandArgs {
    #[command(subcommand)]
    pub(crate) command: OrchestrationCliCommand,
}

#[derive(Subcommand, Debug)]
pub(crate) enum OrchestrationCliCommand {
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
pub(crate) struct DoctorCommandArgs {
    /// Output format for the doctor report
    #[arg(long, value_enum, default_value_t = DoctorOutputFormat::Text)]
    pub(crate) output: DoctorOutputFormat,
    /// Optional typed operation catalog to check
    #[arg(long)]
    pub(crate) operation_catalog: Option<PathBuf>,
    /// Optional data-only operation instances to check
    #[arg(long)]
    pub(crate) operation_instances: Option<PathBuf>,
    /// Optional exact Cairn pilot executor to check
    #[arg(long)]
    pub(crate) operation_executable: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum TriggerCliCommand {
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
pub(crate) enum RunOutputFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum RunProgressFormat {
    None,
    Text,
    Jsonl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum DoctorOutputFormat {
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum OrchestrationOutputFormat {
    Text,
    Json,
}
