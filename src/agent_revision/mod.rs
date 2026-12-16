//! `lattice agent-revision`: the imperative shell of the agent revision
//! lifecycle (Lattice #25).
//!
//! The pure core is `lattice_core::agent_revision`. This shell resolves a
//! bundle from an exported implementation-attempt request, persists one
//! lifecycle per definition through the store's version-checked rows and
//! calls two injected ports: [`PreparationPort`] (runtime preparation and
//! cleanup, owned by Kiln #49) and [`QualificationPort`] (qualification
//! attachments, owned by Animus #18). The standalone CLI installs
//! [`UnavailablePreparation`] and [`UnavailableQualification`]: preparation
//! then records `unknown`, and promotion and rollback are refused as
//! `qualification_unavailable` with owner `animus#18`. Promotion and rollback
//! that name `--qualification-attachment` files answer through
//! [`AttachmentQualification`] instead.

// r[impl lattice.agent_revisions.shell]
// r[impl lattice.agent_revisions.ports]
// r[impl lattice.agent_revisions.promotion.scenario.unavailable]

pub mod bundle;
mod commands;
pub mod composite;
mod decisions;
pub mod fod_governance;
mod port;
pub mod seam;

pub use commands::Seed;
pub use commands::operator;
pub use commands::transact;
pub use fod_governance::AGENT_REVISION_LIFECYCLE_SCHEMA;
pub use fod_governance::AgentRevisionFodBindingV1;
pub use fod_governance::AnnotationDriftOverride;
pub use fod_governance::ApprovalBypassDecision;
pub use fod_governance::FodGovernanceError;
pub use fod_governance::ReviewClassRoute;
pub use fod_governance::RevocationCascadePlan;
pub use fod_governance::RevocationRemediationItem;
pub use fod_governance::admit_fod_binding;
pub use fod_governance::plan_revocation_cascade;
pub use fod_governance::route_conditional_approval;
pub use fod_governance::verify_durable_approval_resume;

type Ticket = lattice_core::agent_revision::ops::prepare::Ticket;
type Bundle = lattice_core::agent_revision::facts::Bundle;
type Sweep = lattice_core::agent_revision::ops::retention::Sweep;
type Query = lattice_core::agent_revision::ports::Query;

/// Runtime preparation and cleanup by the deployment owner. Observations are
/// facts the owner reports; Lattice performs no preparation itself.
pub trait PreparationPort: Send {
    /// Prepare the bundle for exactly this ticket. Repeating a ticket must
    /// reconcile the same attempt, never start a second one.
    fn prepare(&mut self, ticket: &Ticket, bundle: &Bundle) -> lattice_core::agent_revision::ports::Prepared;
    /// Release exactly the listed artifacts.
    fn cleanup(&mut self, sweep: &Sweep) -> lattice_core::agent_revision::ports::Cleanup;
}

/// The shared qualification-port contract.
pub trait QualificationPort: Send {
    fn answer(&mut self, query: &Query) -> lattice_core::agent_revision::ports::Verdict;
}

/// No preparation owner is installed; every preparation and cleanup is unknown.
#[derive(Debug, Clone, Copy)]
pub struct UnavailablePreparation;

/// No qualification producer is installed.
#[derive(Debug, Clone, Copy)]
pub struct UnavailableQualification;

/// Operator-supplied Animus #18 qualification attachments, answered by
/// `animus_runtime::qualification::qualify` for the exact queried subject.
/// Without attachments the answer stays `unavailable`.
#[derive(Debug, Default)]
pub struct AttachmentQualification {
    attachments: Vec<Vec<u8>>,
}

/// Scripted preparation and cleanup observations for deterministic tests.
#[derive(Debug, Default)]
pub struct FixturePreparation {
    prepared: std::collections::VecDeque<lattice_core::agent_revision::ports::Prepared>,
    cleanups: std::collections::VecDeque<lattice_core::agent_revision::ports::Cleanup>,
    tickets: Vec<Ticket>,
    sweeps: Vec<Sweep>,
}

/// Answers keyed by the exact query; any other subject is `subject_mismatch`.
#[derive(Debug, Default)]
pub struct FixtureQualification {
    answers: Vec<(Query, lattice_core::agent_revision::ports::Verdict)>,
    queries: Vec<Query>,
}

/// The ports of one command.
pub struct Ports<'a> {
    pub preparation: &'a mut dyn PreparationPort,
    pub qualification: &'a mut dyn QualificationPort,
}

#[derive(clap::Args, Debug)]
pub struct CommandArgs {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Print the inert bundle an exported implementation-attempt request resolves to.
    Resolve {
        #[arg(long)]
        request: std::path::PathBuf,
    },
    /// Record the request's revision as the definition's desired revision.
    Desire {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        store: std::path::PathBuf,
    },
    /// Prepare the desired revision through the preparation port.
    Prepare {
        #[arg(long)]
        store: std::path::PathBuf,
        #[arg(long)]
        definition: String,
        #[arg(long)]
        revision: String,
    },
    /// Select a prepared, qualified revision for new sessions.
    Promote(SelectArgs),
    /// Select an earlier selected, usable revision for new sessions.
    Rollback(SelectArgs),
    /// Revoke a revision, a qualification attachment or a session.
    Revoke(RevokeArgs),
    /// Pin a session to the revision selected for new sessions. A request's
    /// own attempt session (its envelope identity) is refused: only
    /// `implementation-attempt run` admits it.
    AdmitSession {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        store: std::path::PathBuf,
        #[arg(long)]
        session: String,
    },
    /// Release unretained artifacts through the preparation port.
    Cleanup {
        #[arg(long)]
        store: std::path::PathBuf,
        #[arg(long)]
        definition: String,
    },
    /// Print the stored lifecycle and its slots without changing anything.
    Inspect {
        #[arg(long)]
        store: std::path::PathBuf,
        #[arg(long)]
        definition: String,
    },
    /// Print the inert workflow-agent bundle that pairs a compiled workflow
    /// intent with a request's worker revision.
    ResolveWorkflow(WorkflowArgs),
    /// Record a workflow-agent bundle as its definition's desired revision.
    DesireWorkflow {
        #[command(flatten)]
        workflow: WorkflowArgs,
        #[arg(long)]
        store: std::path::PathBuf,
    },
}

/// One workflow-agent pairing: an exported implementation-attempt request
/// for the worker and a typed workflow intent naming this compiler.
#[derive(clap::Args, Debug)]
pub struct WorkflowArgs {
    #[arg(long)]
    pub request: std::path::PathBuf,
    /// A `lattice.workflow-intent.v1` compile request whose compiler artifact
    /// is this executable.
    #[arg(long)]
    pub intent: std::path::PathBuf,
    /// The pairing's name; with the worker definition it names the
    /// workflow-agent definition.
    #[arg(long)]
    pub name: String,
}

#[derive(clap::Args, Debug)]
pub struct SelectArgs {
    #[arg(long)]
    pub store: std::path::PathBuf,
    #[arg(long)]
    pub definition: String,
    #[arg(long)]
    pub revision: String,
    #[arg(long)]
    pub qualification_ref: String,
    #[arg(long)]
    pub task_family: String,
    /// `declared_support`, `contract_conformance`, `task_family_evaluation` or
    /// `deployment_admission`.
    #[arg(long)]
    pub required_class: String,
    #[arg(long)]
    pub expected_generation: u64,
    #[arg(long)]
    pub request_id: String,
    /// An Animus #18 qualification attachment file; repeatable. Without one
    /// the command's injected qualification port answers.
    #[arg(long = "qualification-attachment")]
    pub qualification_attachments: Vec<std::path::PathBuf>,
}

#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("target").required(true).args(["revision", "qualification_ref", "session"])))]
pub struct RevokeArgs {
    #[arg(long)]
    pub store: std::path::PathBuf,
    #[arg(long)]
    pub definition: String,
    #[arg(long)]
    pub revision: Option<String>,
    #[arg(long)]
    pub qualification_ref: Option<String>,
    #[arg(long)]
    pub session: Option<String>,
}

/// Run with the standalone CLI's unavailable ports.
pub fn run_command(args: &CommandArgs) -> Result<(), String> {
    let ports = Ports {
        preparation: &mut UnavailablePreparation,
        qualification: &mut UnavailableQualification,
    };
    run_command_with_ports(args, ports)
}

/// Run with embedder-supplied ports and print one JSON document.
pub fn run_command_with_ports(args: &CommandArgs, ports: Ports<'_>) -> Result<(), String> {
    let document = commands::execute(&args.command, ports)?;
    println!("{document}");
    match document.get("refusal") {
        Some(refusal) => Err(format!("agent revision command refused: {refusal}")),
        None => Ok(()),
    }
}
