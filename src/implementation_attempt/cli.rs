//! Operator-owned one-attempt shell over the existing isolated OMP worker.
pub mod animus_implementation;
mod artifacts;
mod binding;
mod cancellation;
mod execution;
mod export;
mod inspect;
mod recovery;
mod refusal;
pub mod repair;
mod session;
#[cfg(test)]
mod tests;
mod vm;

// r[impl lattice.execution_binding.profile_facts.scenario.unsupported]
// r[impl lattice.execution_binding.persistence.scenario.changed_binding]
pub const REQUEST_SCHEMA: &str = "lattice.implementation-attempt-run.v3";
/// Refused before any effect; such requests need explicit readmission as v3.
pub const LEGACY_REQUEST_SCHEMA: &str = "lattice.implementation-attempt-run.v2";
const MAX_REQUEST_BYTES: usize = 2_097_152;
const MAX_OUTPUT_BYTES: usize = 16_777_216;

#[derive(clap::Args, Debug)]
pub struct CommandArgs {
    #[command(subcommand)]
    pub command: Command,
}
#[derive(clap::Subcommand, Debug)]
pub enum Command {
    Run {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        state: std::path::PathBuf,
        /// Agent revision store; without it the attempt is unmanaged.
        #[arg(long)]
        revision_store: Option<std::path::PathBuf>,
        /// Operator check catalog of a repair policy's checks; without it a
        /// repair request is refused as `repair_ports_unavailable`.
        #[arg(long)]
        repair_checks: Option<std::path::PathBuf>,
    },
    Recover {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        state: std::path::PathBuf,
        /// Agent revision store; required for a lifecycle-managed attempt.
        #[arg(long)]
        revision_store: Option<std::path::PathBuf>,
    },
    /// Normalize canonical identities without executing or granting authority.
    Prepare {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        output: std::path::PathBuf,
    },
    /// Request cancellation, without claiming observed process termination.
    Cancel {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        state: std::path::PathBuf,
    },
    /// Export a retained native candidate without executing a worker.
    ExportCandidate {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        state: std::path::PathBuf,
        #[arg(long)]
        output_parent: std::path::PathBuf,
        /// Agent revision store; required for a lifecycle-managed attempt.
        #[arg(long)]
        revision_store: Option<std::path::PathBuf>,
    },
    /// Print separate profile and instance facts without executing anything.
    Inspect {
        #[arg(long)]
        request: std::path::PathBuf,
        #[arg(long)]
        state: std::path::PathBuf,
        /// Agent revision store; without it every revision slot is `unmanaged`.
        #[arg(long)]
        revision_store: Option<std::path::PathBuf>,
    },
}

/// Exported typed configuration, not worker-provided completion assertions.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema: String,
    pub envelope: super::ImplementationAttemptEnvelope,
    pub admitted_envelope: String,
    pub expires_at_ms: u64,
    pub workspace_root: std::path::PathBuf,
    pub read_paths: Vec<String>,
    pub write_paths: Vec<String>,
    pub program: String,
    pub sandbox_program: String,
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub omp: Option<crate::candidate_worker::omp::Profile>,
    /// Separate, explicitly selected native Animus implementation worker.
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub animus_implementation: Option<animus_implementation::Profile>,
    pub output_limit_bytes: usize,
    #[serde(default)]
    pub allow_unchanged: bool,
    /// Compute the worker profile requires; part of the profile revision.
    pub worker_compute: lattice_core::execution_binding::request::ComputeRequirement,
    /// Per-attempt expected compute allocation and model routes.
    pub execution_binding: lattice_core::execution_binding::request::Declaration,
    /// Optional declared definition, task families and tools; part of the
    /// profile revision only when present.
    #[serde(
        default = "lattice_core::execution_binding::capability::absent",
        skip_serializing_if = "Option::is_none"
    )]
    pub worker_capability: Option<lattice_core::execution_binding::capability::Declaration>,
    /// The coordinator's declared workspace network. Only `false` is admitted:
    /// the OMP worker never receives a network device, only its brokered model
    /// route. Absent means the same; it is not part of the profile revision.
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    /// The coordinator's dispatch-plan identity (64 lowercase hex), bound by the
    /// exact request bytes and echoed in every observation when present.
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub dispatch_plan: Option<String>,
    /// Optional admitted bounded same-attempt repair policy. When present it
    /// is part of the profile revision; absent, the request decodes and
    /// behaves exactly as before.
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub repair: Option<super::repair::Policy>,
    /// Optional Kiln #61 budget lineage snapshot of this attempt's account.
    /// Per-attempt: bound by the exact request bytes, not the profile revision.
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub lineage: Option<super::lineage::Binding>,
    /// Optional workflow-agent revision (Lattice #25). When present, the
    /// attempt's session is admitted under this definition and revision
    /// instead of the worker's own, and only when the stored bundle binds
    /// this request's exact worker profile revision. Per-attempt: bound by the
    /// exact request bytes, not the profile revision; absent, the request
    /// decodes and behaves exactly as before.
    // r[impl lattice.agent_revisions.workflow.attempt.scenario.absent]
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub workflow_agent: Option<super::WorkflowAgent>,
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub vm_binding: Option<crate::vm_profile::AttemptBinding>,
    #[serde(default = "absent", skip_serializing_if = "Option::is_none")]
    pub vm_profile: Option<crate::vm_profile::ExecutionProfile>,
}

/// An absent optional coordinator field.
const fn absent<T>() -> Option<T> {
    None
}

impl Request {
    /// The profile revision: `lattice-worker-profile-revision-v2` over
    /// profile-level configuration and the effective harness template,
    /// spelled as bare lowercase hex. The base snapshot, task prompt, broker
    /// expiry and workspace root are per-attempt values bound by the envelope
    /// and the exact request bytes. A capability declaration is framed in
    /// canonical form only when present; a malformed declaration is refused
    /// here, before any effect.
    // r[impl lattice.worker_inventory.capability.scenario.undeclared]
    // r[impl lattice.worker_inventory.capability.scenario.declared]
    // r[impl lattice.implementation_attempt.consumer.scenario.profile_revision]
    // r[impl lattice.agent_revisions.framing.scenario.harness_template]
    pub fn worker_profile_identity(&self) -> Result<String, String> {
        match (&self.omp, &self.animus_implementation) {
            (Some(_), None) => self.framed_revision(session::profile::EFFECTIVE_TEMPLATE),
            (None, Some(profile)) => animus_implementation::profile_revision(self, profile),
            _ => Err("exactly one implementation worker profile is required".into()),
        }
    }

    /// Whether the envelope names this request's current-framing revision.
    /// Every attempt retained before `lattice-worker-profile-revision-v2` fails.
    fn is_current_profile_revision(&self) -> Result<bool, String> {
        Ok(self.worker_profile_identity()? == self.envelope.worker_profile)
    }

    pub fn validate(&self, now_ms: u64) -> Result<(), String> {
        self.envelope.validate().map_err(|error| error.to_string())?;
        self.validate_binding()?;
        self.validate_execution(now_ms)
    }

    fn validate_binding(&self) -> Result<(), String> {
        if self.schema != REQUEST_SCHEMA || self.admitted_envelope != self.envelope.identity() {
            return Err("implementation request is stale, crossed or unsupported".into());
        }
        if !self.is_current_profile_revision()? {
            return Err(refusal::Reason::ProfileRevisionSuperseded.message().into());
        }
        refusal::validate_coordinator(self)?;
        if self.workflow_agent.as_ref().is_some_and(|pair| !pair.is_well_formed()) {
            return Err("workflow-agent definition or revision is malformed".into());
        }
        repair::validate(self).and_then(|()| vm::validate(self))?;
        if self.animus_implementation.is_some()
            && (!animus_implementation::is_identity(&self.envelope.work_id)
                || !animus_implementation::is_identity(&self.envelope.attempt_id))
        {
            return Err("Animus implementation requires canonical work and attempt identities".into());
        }
        if self.animus_implementation.is_some() && self.repair.is_some() {
            return Err("Animus implementation repair requires a separately reviewed host contract".into());
        }
        binding::validate_request(self)
    }

    fn validate_execution(&self, now_ms: u64) -> Result<(), String> {
        let invalid = "implementation request is stale, crossed or unsupported";
        if self.expires_at_ms <= now_ms || self.output_limit_bytes == 0 || self.output_limit_bytes > MAX_OUTPUT_BYTES {
            return Err(invalid.into());
        }
        self.validate_paths().map_err(|_| invalid.to_string())?;
        match (&self.omp, &self.animus_implementation) {
            (Some(omp), None) => {
                if omp.revision != crate::candidate_worker::omp::OMP_REVISION
                    || omp.model_broker.expires_at_ms <= now_ms
                    || omp.model_broker.expires_at_ms > self.expires_at_ms
                {
                    return Err(invalid.into());
                }
                crate::candidate_worker::broker::admission::validate(&omp.model_broker)?;
            }
            (None, Some(profile)) => profile.validate(now_ms, self.expires_at_ms)?,
            _ => return Err(invalid.into()),
        }
        Ok(())
    }

    pub fn model_broker(&self) -> Result<&crate::candidate_worker::broker::Profile, String> {
        match (&self.omp, &self.animus_implementation) {
            (Some(omp), None) => Ok(&omp.model_broker),
            (None, Some(profile)) => Ok(&profile.model_broker),
            _ => Err("exactly one implementation worker profile is required".into()),
        }
    }

    pub fn base_identity(&self) -> Result<&str, String> {
        match (&self.omp, &self.animus_implementation) {
            (Some(omp), None) => Ok(&omp.base_identity),
            (None, Some(profile)) => Ok(&profile.base_identity),
            _ => Err("exactly one implementation worker profile is required".into()),
        }
    }

    fn validate_paths(&self) -> Result<(), String> {
        if !self.workspace_root.is_absolute()
            || (self.omp.is_some()
                && (!std::path::Path::new(&self.program).is_absolute()
                    || !std::path::Path::new(&self.sandbox_program).is_absolute()))
        {
            return Err("worker paths must be absolute".into());
        }
        Ok(())
    }
}

/// `clock`'s current epoch milliseconds.
pub(crate) fn epoch_ms(clock: &dyn crate::operation::shell::Clock) -> Result<u64, String> {
    u64::try_from(clock.observe_epoch_millis()).map_err(|error| error.to_string())
}

// r[impl lattice.implementation_attempt.consumer]
// r[impl lattice.execution_binding.port_boundary.scenario.unavailable]
// r[impl lattice.serving_binding.port_boundary.scenario.unavailable]
/// The standalone CLI. A `run` of a request with a repair policy uses the
/// operator ports (`repair::operator`): the pinned OMP worker and the
/// `--repair-checks` catalog, only while the `effect_authority` profile of
/// the application configuration at `config` grants their exact effects.
pub async fn run_command(args: &CommandArgs, config: &std::path::Path) -> Result<(), String> {
    let ports = Ports {
        compute: &mut crate::execution_binding::UnavailableComputePort,
        serving: Box::new(crate::execution_binding::serving::UnavailableOwner),
        repair: None,
    };
    let Command::Run {
        request,
        state,
        revision_store,
        repair_checks,
    } = &args.command
    else {
        return run_command_with_ports(args, ports).await;
    };
    let operator = repair::operator::Standalone::pinned(config, repair_checks.as_deref());
    let revisions = session::revision::Store(revision_store.as_deref());
    execution::run_with(request, state, Some(ports), Some(operator), revisions, None).await
}

/// Embedder-supplied read-only ports of one run.
pub struct Ports<'a> {
    pub compute: &'a mut dyn crate::execution_binding::ComputeAllocationPort,
    pub serving: Box<dyn crate::execution_binding::serving::OwnerPort>,
    /// Worker, check and clock ports of a repair-policy request. Without
    /// them the standalone CLI uses its operator ports instead
    /// (`repair::operator`), and an embedder's request is refused.
    pub repair: Option<repair::Ports<'a>>,
}

/// Run with embedder-supplied compute and serving-owner ports. `inspect`
/// reads only the serving port's latest snapshots; it never admits a request.
/// `--revision-store` names the agent revision lifecycle store, opened only
/// around each session-admission seam call.
pub async fn run_command_with_ports(args: &CommandArgs, mut ports: Ports<'_>) -> Result<(), String> {
    match &args.command {
        Command::Cancel { request, state } => cancellation::request(request, state),
        Command::Prepare { request, output } => artifacts::prepare(request, output),
        Command::Run {
            request,
            state,
            revision_store,
            ..
        } => execution::run(request, state, Some(ports), session::revision::Store(revision_store.as_deref())).await,
        Command::Recover {
            request,
            state,
            revision_store,
        } => execution::run(request, state, None, session::revision::Store(revision_store.as_deref())).await,
        Command::Inspect {
            request,
            state,
            revision_store,
        } => inspect::run(request, state, ports.serving.as_mut(), session::revision::Store(revision_store.as_deref())),
        Command::ExportCandidate {
            request,
            state,
            output_parent,
            revision_store,
        } => export::run(request, state, output_parent, session::revision::Store(revision_store.as_deref())),
    }
}

/// Run with an explicitly injected native Animus host. The standalone entry
/// refuses an opt-in profile without this port before its first intent.
pub async fn run_command_with_animus_host(
    args: &CommandArgs,
    ports: Ports<'_>,
    host: Box<dyn animus_implementation::Host>,
) -> Result<(), String> {
    match &args.command {
        Command::Run {
            request,
            state,
            revision_store,
            ..
        } => {
            execution::run_with(
                request,
                state,
                Some(ports),
                None,
                session::revision::Store(revision_store.as_deref()),
                Some(host),
            )
            .await
        }
        _ => run_command_with_ports(args, ports).await,
    }
}
