//! Headless run, cassette record/replay, and `lattice workflow` CLI handlers.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use lattice::config;
use lattice::headless;
use lattice::orchestration;
use lattice::store::Store;
use lattice::workflow_validation;
use tracing::info;

use super::ENV_CREDENTIAL_PROVIDER_ID;
use super::args::ReadInputs;
use super::args::RunCommandArgs;
use super::args::RunOutputFormat;
use super::args::RunProgressFormat;
use super::args::WorkflowCliCommand;
use super::args::WorkflowCommandArgs;
use super::args::WorkflowResumeParser;
use super::exchange::finish_cli_result;
use super::exchange::now_epoch_ms_u64;
use super::exchange::open_store;
use super::exchange::print_json_pretty;
use super::exchange::process_result_to_exit_code;
use super::runs::collect_redacted_run_error_codes;
use super::runs::index_run_search_record;
use super::runs::parse_search_attributes;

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

pub(crate) fn parse_root_bindings(entries: &[String]) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut bindings = BTreeMap::new();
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

fn collect_workflow_env_credential_keys(workflow: &lattice::engine::Workflow) -> Vec<String> {
    let mut keys = BTreeSet::new();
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

fn runtime_failure_error(message: String) -> headless::HeadlessRunError {
    headless::HeadlessRunError::Validation(vec![workflow_validation::WorkflowDiagnostic {
        code: workflow_validation::WorkflowDiagnosticCode::RunnerRuntimeFailure,
        severity: workflow_validation::DiagnosticSeverity::Fatal,
        node_id: None,
        port_id: None,
        message,
    }])
}

#[derive(Debug, Default)]
pub(crate) struct CliCasExecutionOptions {
    pub(crate) cas_dir: Option<PathBuf>,
    pub(crate) aspen_iroh_spec: Option<lattice::execution_binding::AspenIrohExecutorSpec>,
}

impl CliCasExecutionOptions {
    pub(crate) fn from_run_args(args: &RunCommandArgs) -> Result<Self, headless::HeadlessRunError> {
        let cas_dir = args.cas_dir.as_ref().filter(|path| !path.as_os_str().is_empty()).cloned();
        let aspen_iroh_spec = match args.aspen_iroh_spec.as_deref() {
            Some(path) if !path.as_os_str().is_empty() => {
                let raw = std::fs::read_to_string(path).map_err(|error| {
                    runtime_failure_error(format!("failed to read Aspen-Iroh spec `{}`: {error}", path.display()))
                })?;
                let spec: lattice::execution_binding::AspenIrohExecutorSpec =
                    serde_json::from_str(&raw).map_err(|error| {
                        runtime_failure_error(format!("invalid Aspen-Iroh spec JSON `{}`: {error}", path.display()))
                    })?;
                spec.validate().map_err(|error| {
                    runtime_failure_error(format!("invalid Aspen-Iroh spec `{}`: {error}", path.display()))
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

    pub(crate) fn apply_to_executor(
        &self,
        mut executor: lattice::engine::Executor,
    ) -> Result<lattice::engine::Executor, headless::HeadlessRunError> {
        if let Some(cas_dir) = self.cas_dir.as_ref() {
            executor = executor.with_cas_proof_dir(cas_dir).map_err(|error| {
                runtime_failure_error(format!("invalid CAS proof directory `{}`: {error}", cas_dir.display()))
            })?;
        }
        if let Some(spec) = self.aspen_iroh_spec.clone() {
            executor = executor.with_aspen_iroh_executor(spec).map_err(|error| {
                runtime_failure_error(format!("invalid Aspen-Iroh executor configuration: {error}"))
            })?;
        }
        Ok(executor)
    }
}

fn build_headless_snapshot_executor(
    app_config: &config::AppConfig,
    workflow: &lattice::engine::Workflow,
    cancellation: Arc<std::sync::atomic::AtomicBool>,
    cas_options: &CliCasExecutionOptions,
) -> Result<lattice::engine::Executor, headless::HeadlessRunError> {
    let agent_runtime = app_config.effective_agent_runtime();
    let frontier_policy = app_config.frontier_capacity_policy().unwrap_or_else(|error| {
        tracing::error!(?error, "invalid frontier policy, preserving serial execution");
        lattice::engine::frontier::serial_capacity_policy()
    });
    let env_keys = collect_workflow_env_credential_keys(workflow);
    let registry = app_config
        .credential_registry(&env_keys, Arc::clone(&cancellation))
        .map_err(|error| runtime_failure_error(error.code().to_string()))?;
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
    local_effect_roots: Option<&'a BTreeMap<String, PathBuf>>,
    env_overrides: &'a [(String, String)],
    resume_checkpoint: &'a [lattice::engine::executor::StepResult],
    progress: Option<lattice::engine::executor::progress::Sender>,
    cas_options: &'a CliCasExecutionOptions,
}

fn build_subworkflow_shell(
    store: &Store,
    app_config: &config::AppConfig,
    local_effect_roots: Option<&BTreeMap<String, PathBuf>>,
    env_overrides: &[(String, String)],
) -> Result<
    lattice::engine::RepositorySubworkflowRunnerShell<lattice::engine::WorkflowCatalogRepository>,
    headless::HeadlessRunError,
> {
    let workflow_catalog = Arc::new(lattice::engine::WorkflowCatalogRepository::from_repository(store)?);
    let mut shell = lattice::engine::RepositorySubworkflowRunnerShell::product(workflow_catalog)
        .with_env_overrides(env_overrides.to_vec())
        .with_required_shell_success()
        .with_operation_pack_app_config(app_config.clone())
        .with_operation_pack_store(store.clone());
    if let Some(roots) = local_effect_roots {
        shell = shell.with_local_effect_authority(store.clone(), roots.clone());
    } else if let Some(profile_path) = app_config.effect_authority.as_deref()
        && let Some(profile_roots) = lattice::engine::effect::standalone::load_profile_roots(profile_path)
    {
        shell = shell.with_root_bindings(profile_roots);
    }
    Ok(shell)
}

fn persist_completed_snapshot_run(
    store: &Store,
    workflow: &lattice::engine::Workflow,
    run_id: lattice::engine::RunId,
    started_epoch_ms: i64,
    results: &[lattice::engine::executor::StepResult],
    observed_completion_order: Vec<lattice::engine::workflow::NodeId>,
    policy_decisions: Vec<lattice::workflow::decision::ledger::NodeRecord>,
) -> Result<headless::HeadlessRunSummary, headless::HeadlessRunError> {
    let summary = headless::summarize_run(run_id, workflow, results);
    let finished_epoch_ms = chrono::Utc::now().timestamp_millis();
    let record = headless::run_record_from_summary(&summary, started_epoch_ms, Some(finished_epoch_ms));
    let mut details = lattice::run::history::detail_record_from_results_with_completion_order(
        run_id,
        workflow,
        results,
        observed_completion_order,
    );
    lattice::workflow::decision::ledger::attach(&mut details, policy_decisions);
    store.save_run(&record)?;
    store.save_run_details(&details)?;
    let replay_events = lattice::replay::replay_events_from_results(
        run_id,
        workflow,
        results,
        started_epoch_ms,
        Some(finished_epoch_ms),
    );
    store.save_run_replay_events(run_id, &replay_events)?;
    Ok(summary)
}

async fn run_headless_snapshot_with_app_config(
    request: SnapshotRunRequest<'_>,
) -> Result<headless::HeadlessRunSummary, headless::HeadlessRunError> {
    let diagnostics = workflow_validation::validate_workflow(&request.workflow);
    if workflow_validation::has_fatal_diagnostics(&diagnostics) {
        return Err(headless::HeadlessRunError::Validation(workflow_validation::fatal_diagnostics(&diagnostics)));
    }
    let cancellation = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started_epoch_ms = chrono::Utc::now().timestamp_millis();
    let subworkflow_shell =
        build_subworkflow_shell(request.store, request.app_config, request.local_effect_roots, request.env_overrides)?;
    let executor =
        build_headless_snapshot_executor(request.app_config, &request.workflow, cancellation, request.cas_options)?
            .with_subworkflow_runner_shell(Box::new(subworkflow_shell))
            .with_operation_pack_store(request.store.clone());
    let mut executor = match request.progress {
        Some(sender) => executor.with_progress_sender(sender),
        None => executor,
    };
    let authority = request
        .authority_provider
        .load(request.run_id, Some(request.store.clone()))
        .map_err(|error| runtime_failure_error(error.to_string()))?;
    let cache = std::collections::HashMap::new();
    let outcome = if request.resume_checkpoint.is_empty() {
        executor.run_authorized_until_approval(&request.workflow, &cache, &authority).await
    } else {
        executor
            .run_authorized_from_checkpoint(&request.workflow, &cache, &authority, request.resume_checkpoint)
            .await
    };
    let observed_completion_order = executor.observed_completion_order().to_vec();
    for step in &outcome.results {
        if let lattice::engine::executor::NodeStatus::Completed { outputs, cached, .. } = &step.status
            && !cached
            && let Err(error) = request.store.put_cache(&step.input_hash, outputs)
        {
            tracing::warn!(error = %error, "failed to persist node result cache entry");
        }
    }
    if let Some(suspension) = outcome.suspension {
        let (summary, _request) =
            lattice::workflow::gate::shell::persist_suspension(lattice::workflow::gate::shell::SuspensionCommitInput {
                store: request.store,
                workflow: &request.workflow,
                run_id: request.run_id,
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
    persist_completed_snapshot_run(
        request.store,
        &request.workflow,
        request.run_id,
        started_epoch_ms,
        &outcome.results,
        observed_completion_order,
        executor.take_policy_decisions(),
    )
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

struct SnapshotOverrideRequest<'a> {
    store: &'a Store,
    app_config: &'a config::AppConfig,
    args: &'a RunCommandArgs,
    workflow: lattice::engine::Workflow,
    run_id: lattice::engine::RunId,
    env_overrides: &'a [(String, String)],
    root_bindings: &'a BTreeMap<String, PathBuf>,
    resume_checkpoint: &'a [lattice::engine::executor::StepResult],
}

async fn execute_headless_snapshot_with_overrides(
    req: SnapshotOverrideRequest<'_>,
) -> Option<Result<headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    let cas_options = match CliCasExecutionOptions::from_run_args(req.args) {
        Ok(options) => options,
        Err(error) => return Some(Err(error)),
    };
    if req.args.allow_local_effects {
        let provider = match headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(
            &req.workflow,
            req.run_id,
            req.root_bindings.clone(),
        ) {
            Ok(provider) => provider,
            Err(error) => {
                eprintln!("Run failed: local authority binding failed: {error}");
                return None;
            }
        };
        let (sender, handle) = spawn_progress_stream(&req.workflow, req.args.progress);
        let result = run_headless_snapshot_with_app_config(SnapshotRunRequest {
            store: req.store,
            app_config: req.app_config,
            workflow: req.workflow,
            run_id: req.run_id,
            authority_provider: &provider,
            local_effect_roots: Some(req.root_bindings),
            env_overrides: req.env_overrides,
            resume_checkpoint: req.resume_checkpoint,
            progress: sender,
            cas_options: &cas_options,
        })
        .await;
        finish_progress_stream(handle).await;
        return Some(result);
    }
    let provider = req.app_config.effect_authority_provider();
    let (sender, handle) = spawn_progress_stream(&req.workflow, req.args.progress);
    let result = run_headless_snapshot_with_app_config(SnapshotRunRequest {
        store: req.store,
        app_config: req.app_config,
        workflow: req.workflow,
        run_id: req.run_id,
        authority_provider: provider.as_ref(),
        local_effect_roots: None,
        env_overrides: req.env_overrides,
        resume_checkpoint: req.resume_checkpoint,
        progress: sender,
        cas_options: &cas_options,
    })
    .await;
    finish_progress_stream(handle).await;
    Some(result)
}

fn workflow_requires_effect_authority(store: &Store, workflow: &lattice::engine::Workflow) -> bool {
    fn visit(store: &Store, workflow: &lattice::engine::Workflow, visiting: &mut BTreeSet<String>) -> bool {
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
            Some(
                lattice::engine::workflow::NodeConfig::ImageInput { .. }
                | lattice::engine::workflow::NodeConfig::Condition(_)
                | lattice::engine::workflow::NodeConfig::Merge(_)
                | lattice::engine::workflow::NodeConfig::Approval(_),
            )
            | None => false,
        });
        visiting.remove(&workflow.meta.name);
        requires
    }
    let mut visiting = BTreeSet::new();
    visit(store, workflow, &mut visiting)
}

fn preflight_headless_snapshot_run(
    store: &Store,
    app_config: &config::AppConfig,
    args: &RunCommandArgs,
    workflow: &lattice::engine::Workflow,
    root_bindings: &BTreeMap<String, PathBuf>,
    require_effect_authority: bool,
) -> Result<(), headless::HeadlessRunError> {
    let diagnostics = workflow_validation::validate_workflow(workflow);
    if workflow_validation::has_fatal_diagnostics(&diagnostics) {
        return Err(headless::HeadlessRunError::Validation(workflow_validation::fatal_diagnostics(&diagnostics)));
    }
    let _ = lattice::engine::WorkflowCatalogRepository::from_repository(store)?;
    let cancellation = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cas_options = CliCasExecutionOptions::from_run_args(args)?;
    let _ = build_headless_snapshot_executor(app_config, workflow, cancellation, &cas_options)?;
    if args.allow_local_effects {
        headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(
            workflow,
            lattice::engine::RunId(0),
            root_bindings.clone(),
        )
        .map_err(|error| runtime_failure_error(format!("local authority binding failed: {error}")))?;
    } else if app_config.effect_authority.is_some() {
        app_config
            .effect_authority_provider()
            .load(lattice::engine::RunId(0), None)
            .map_err(|error| runtime_failure_error(error.to_string()))?;
    } else if require_effect_authority && workflow_requires_effect_authority(store, workflow) {
        return Err(runtime_failure_error(
            "effectful workflow requires --allow-local-effects or a configured effect_authority profile".to_string(),
        ));
    }
    Ok(())
}

fn effective_resume_root_bindings(
    args: &RunCommandArgs,
    app_config: &config::AppConfig,
    root_bindings: &BTreeMap<String, PathBuf>,
) -> BTreeMap<String, PathBuf> {
    if args.allow_local_effects {
        return root_bindings.clone();
    }
    if let Some(profile_path) = app_config.effect_authority.as_deref()
        && let Some(profile_roots) = lattice::engine::effect::standalone::load_profile_roots(profile_path)
    {
        return profile_roots;
    }
    BTreeMap::new()
}

struct HeadlessExecContext<'a> {
    store: &'a Store,
    app_config: &'a config::AppConfig,
    args: &'a RunCommandArgs,
    env_overrides: &'a [(String, String)],
    root_bindings: &'a BTreeMap<String, PathBuf>,
}

fn load_resume_checkpoint(
    ctx: &HeadlessExecContext<'_>,
    workflow: &lattice::engine::Workflow,
    identity: Option<&lattice::workflow_template::inputs::InputIdentity>,
    resume_target: Option<headless::resume::ResumeTarget>,
) -> Option<Vec<lattice::engine::executor::StepResult>> {
    let Some(target) = resume_target else {
        return Some(Vec::new());
    };
    let effective_roots = effective_resume_root_bindings(ctx.args, ctx.app_config, ctx.root_bindings);
    let resume_context = headless::resume::ResumeVerificationContext {
        env_overrides: ctx.env_overrides,
        root_bindings: &effective_roots,
    };
    match headless::resume::load_resume_checkpoint_for_inputs_with_context(
        ctx.store,
        workflow,
        target,
        identity,
        &resume_context,
    ) {
        Ok((prior_run_id, checkpoint)) => {
            info!(
                workflow = %workflow.meta.name,
                prior_run_id = prior_run_id.0,
                restored_nodes = checkpoint.len(),
                "loaded durable resume checkpoint"
            );
            Some(checkpoint)
        }
        Err(error) => {
            eprintln!("Run failed: {error}");
            None
        }
    }
}

async fn execute_headless_with_inputs(
    ctx: &HeadlessExecContext<'_>,
    read: ReadInputs<'_>,
    resume_target: Option<headless::resume::ResumeTarget>,
    has_execution_overrides: bool,
) -> Option<Result<headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    debug_assert!(
        ctx.env_overrides.is_empty(),
        "--env overrides must be rejected alongside --input in prepare_headless_run"
    );
    let admitted =
        lattice::workflow_template::admit_saved_inputs(ctx.store, &ctx.args.workflow, read.catalog_root, &read.raw)
            .inspect_err(|error| eprintln!("Run failed: {error}"))
            .ok()?;
    if !has_execution_overrides {
        if let Err(error) = preflight_headless_snapshot_run(
            ctx.store,
            ctx.app_config,
            ctx.args,
            admitted.bundle().workflow(),
            ctx.root_bindings,
            true,
        ) {
            return Some(Err(error));
        }
        let (sender, handle) = spawn_progress_stream(admitted.bundle().workflow(), ctx.args.progress);
        let result = admitted.run_with_app_config_and_progress(ctx.store, ctx.app_config, sender).await;
        finish_progress_stream(handle).await;
        return Some(result);
    }
    let (workflow, identity) =
        admitted.into_verified_run_parts().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
    let resume_checkpoint = load_resume_checkpoint(ctx, &workflow, Some(&identity), resume_target)?;
    if let Err(error) =
        preflight_headless_snapshot_run(ctx.store, ctx.app_config, ctx.args, &workflow, ctx.root_bindings, true)
    {
        return Some(Err(error));
    }
    let run_id = ctx
        .store
        .reserve_run_with_inputs(&identity)
        .inspect_err(|error| eprintln!("Run failed: {error}"))
        .ok()?;
    execute_headless_snapshot_with_overrides(SnapshotOverrideRequest {
        store: ctx.store,
        app_config: ctx.app_config,
        args: ctx.args,
        workflow,
        run_id,
        env_overrides: ctx.env_overrides,
        root_bindings: ctx.root_bindings,
        resume_checkpoint: &resume_checkpoint,
    })
    .await
}

async fn execute_headless_with_overrides(
    ctx: &HeadlessExecContext<'_>,
    resume_target: Option<headless::resume::ResumeTarget>,
) -> Option<Result<headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    let mut workflow = match ctx.store.load_workflow(&ctx.args.workflow) {
        Ok(Some(workflow)) => workflow,
        Ok(None) => {
            print_headless_run_error(&headless::HeadlessRunError::WorkflowNotFound(ctx.args.workflow.clone()));
            return None;
        }
        Err(error) => {
            eprintln!("Run failed: {error}");
            return None;
        }
    };
    apply_env_overrides(&mut workflow, ctx.env_overrides);
    let resume_checkpoint = load_resume_checkpoint(ctx, &workflow, None, resume_target)?;
    if let Err(error) =
        preflight_headless_snapshot_run(ctx.store, ctx.app_config, ctx.args, &workflow, ctx.root_bindings, false)
    {
        return Some(Err(error));
    }
    let run_id = ctx.store.next_run_id().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
    execute_headless_snapshot_with_overrides(SnapshotOverrideRequest {
        store: ctx.store,
        app_config: ctx.app_config,
        args: ctx.args,
        workflow,
        run_id,
        env_overrides: ctx.env_overrides,
        root_bindings: ctx.root_bindings,
        resume_checkpoint: &resume_checkpoint,
    })
    .await
}

/// Admit inputs when any were read, then reserve the run; without inputs, the run path and
/// its records are unchanged. `None` means a failure was already reported.
async fn execute_headless_run(
    ctx: &HeadlessExecContext<'_>,
    inputs: Option<ReadInputs<'_>>,
    resume_target: Option<headless::resume::ResumeTarget>,
) -> Option<Result<headless::HeadlessRunSummary, headless::HeadlessRunError>> {
    let has_cas_override = ctx.args.cas_dir.as_ref().is_some_and(|path| !path.as_os_str().is_empty())
        || ctx.args.aspen_iroh_spec.as_ref().is_some_and(|path| !path.as_os_str().is_empty());
    let has_execution_overrides = ctx.args.allow_local_effects
        || !ctx.env_overrides.is_empty()
        || !ctx.root_bindings.is_empty()
        || resume_target.is_some()
        || has_cas_override;
    if let Some(read) = inputs {
        return execute_headless_with_inputs(ctx, read, resume_target, has_execution_overrides).await;
    }
    if has_execution_overrides {
        return execute_headless_with_overrides(ctx, resume_target).await;
    }
    let run_id = ctx.store.next_run_id().inspect_err(|error| eprintln!("Run failed: {error}")).ok()?;
    if ctx.args.progress == RunProgressFormat::None {
        return Some(
            headless::run_saved_workflow_with_app_config(ctx.store, &ctx.args.workflow, run_id, ctx.app_config).await,
        );
    }
    let (sender, handle) = match ctx.store.load_workflow(&ctx.args.workflow) {
        Ok(Some(workflow)) => spawn_progress_stream(&workflow, ctx.args.progress),
        Ok(None) | Err(_) => (None, None),
    };
    let result = headless::run_saved_workflow_with_app_config_and_progress(
        ctx.store,
        &ctx.args.workflow,
        run_id,
        ctx.app_config,
        sender,
    )
    .await;
    finish_progress_stream(handle).await;
    Some(result)
}

struct PreparedHeadlessRun<'a> {
    env_overrides: Vec<(String, String)>,
    root_bindings: BTreeMap<String, PathBuf>,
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
    let store = open_store(app_config)?;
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

fn emit_headless_run_summary(
    store: &Store,
    args: &RunCommandArgs,
    summary: &headless::HeadlessRunSummary,
    auxiliary_warnings: &[String],
) -> ExitCode {
    let error_codes = if summary.failures > 0 {
        collect_redacted_run_error_codes(store, summary.run_id)
    } else {
        Vec::new()
    };
    match args.output {
        RunOutputFormat::Text => println!("{}", headless::render_run_summary_text(summary)),
        RunOutputFormat::Json => {
            let payload = CliRunSummaryJson {
                summary,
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
    for warning in auxiliary_warnings {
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
    process_result_to_exit_code(headless::process_result_for_summary(summary))
}

pub(crate) async fn run_headless_command(
    app_config: &config::AppConfig,
    catalog_root: &Path,
    args: &RunCommandArgs,
) -> ExitCode {
    let prepared = match prepare_headless_run(app_config, catalog_root, args) {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("Run failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let exec_ctx = HeadlessExecContext {
        store: &prepared.store,
        app_config,
        args,
        env_overrides: &prepared.env_overrides,
        root_bindings: &prepared.root_bindings,
    };
    let Some(result) = execute_headless_run(&exec_ctx, prepared.inputs, prepared.resume_target).await else {
        return ExitCode::FAILURE;
    };

    match result {
        Ok(summary) => {
            let mut auxiliary_warnings = Vec::new();
            if let Err(error) = index_run_search_record(&app_config.data_dir, &summary, &prepared.search_attributes) {
                auxiliary_warnings.push(format!("search attribute indexing failed: {error}"));
            }
            if let Some(cassette_dir) = &args.record_cassette
                && let Err(error) = record_run_cassette(
                    &prepared.store,
                    &app_config.data_dir,
                    &summary,
                    &prepared.workflow_inputs_blake3,
                    cassette_dir,
                )
            {
                auxiliary_warnings.push(format!("cassette recording failed: {error}"));
            }
            emit_headless_run_summary(&prepared.store, args, &summary, &auxiliary_warnings)
        }
        Err(error) => {
            print_headless_run_error(&error);
            ExitCode::FAILURE
        }
    }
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
    let mut canonical_env = BTreeMap::new();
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

fn pin_cassette_manifest_receipt(
    data_dir: &Path,
    manifest: &lattice::temporal_runtime::CassetteManifest,
) -> Result<(), String> {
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
}

fn record_cassette_node(
    recorder: &mut lattice::temporal_runtime::CassetteRecorder,
    node: &lattice::store::RunNodeDetail,
    node_artifacts: BTreeMap<String, String>,
) -> Result<(), String> {
    let input_hash = node
        .input_hash
        .clone()
        .ok_or_else(|| format!("missing executor-produced StepResult.input_hash for node {}", node.node_id.0))?;
    let mut ports = BTreeMap::new();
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
        .map(|_| ())
        .map_err(|error| error.to_string())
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

    let mut artifacts_by_node: BTreeMap<u64, BTreeMap<String, String>> = BTreeMap::new();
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
        let node_artifacts = artifacts_by_node.remove(&node.node_id.0).unwrap_or_default();
        record_cassette_node(&mut recorder, node, node_artifacts)?;
    }
    let (path, manifest) = recorder.write_to_dir(cassette_dir).map_err(|error| error.to_string())?;
    if let Err(err) = pin_cassette_manifest_receipt(data_dir, &manifest) {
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

fn load_verified_cassette_adapter(
    app_config: &config::AppConfig,
    cassette_dir: &Path,
    workflow: &lattice::engine::Workflow,
    expected_revision: &str,
    expected_inputs_blake3: &str,
) -> Result<lattice::temporal_runtime::CassetteReplayAdapter, String> {
    let adapter = lattice::temporal_runtime::CassetteReplayAdapter::load_from_dir(cassette_dir, expected_revision)
        .map_err(|error| error.to_string())?;
    let ro_db = lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "trusted control receipt database not found; refusing unauthenticated cassette".to_string())?;
    let pinned_receipt =
        lattice::temporal_control::SignalQueryStore::load_cassette_receipt_read_only(&ro_db, adapter.manifest().run_id)
            .map_err(|error| format!("could not read cassette receipt: {error}"))?
            .ok_or_else(|| {
                format!(
                    "no trusted cassette receipt pinned for run {}; refusing unauthenticated cassette",
                    adapter.manifest().run_id
                )
            })?;
    if pinned_receipt.workflow_name != workflow.meta.name || pinned_receipt.workflow_revision != expected_revision {
        return Err(format!(
            "trusted receipt binding mismatch (expected {}@{}, receipt {}@{})",
            workflow.meta.name, expected_revision, pinned_receipt.workflow_name, pinned_receipt.workflow_revision
        ));
    }
    adapter
        .verify_binding(&workflow.meta.name, Some(expected_inputs_blake3), Some(&pinned_receipt.manifest_blake3))
        .map_err(|error| error.to_string())?;
    Ok(adapter)
}

fn replay_cassette_nodes(
    workflow: &lattice::engine::Workflow,
    adapter: &lattice::temporal_runtime::CassetteReplayAdapter,
) -> Result<(Vec<lattice::temporal_runtime::CassetteEntry>, bool), String> {
    let mut node_ids: Vec<u64> = workflow.graph.nodes().map(|node| node.id.0).collect();
    node_ids.sort_unstable();
    let mut replayed_entries = Vec::with_capacity(node_ids.len());
    let mut any_node_failed = false;
    for node_id in node_ids {
        let recorded = adapter
            .manifest()
            .entries
            .iter()
            .find(|entry| entry.node_id == node_id)
            .ok_or_else(|| format!("cassette missing recorded entry for node {node_id}"))?;
        let entry = adapter.replay_node(node_id, &recorded.input_hash).map_err(|error| error.to_string())?;
        if entry.exit_code != 0 || entry.node_status == "failed" {
            any_node_failed = true;
        }
        replayed_entries.push(entry.clone());
    }
    Ok((replayed_entries, any_node_failed))
}

fn emit_cassette_replay_summary(
    summary: &CassetteReplaySummaryJson,
    output: RunOutputFormat,
    succeeded: bool,
) -> Result<ExitCode, String> {
    let exit_code = if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    match output {
        RunOutputFormat::Text => {
            println!(
                "Replayed workflow '{}' (run_id={}, nodes_replayed={}, status={})",
                summary.workflow_name, summary.run_id, summary.nodes_replayed, summary.status,
            );
            Ok(exit_code)
        }
        RunOutputFormat::Json => {
            let rendered = serde_json::to_string_pretty(summary).map_err(|error| error.to_string())?;
            println!("{rendered}");
            Ok(exit_code)
        }
    }
}

pub(crate) fn run_cassette_replay_command(
    app_config: &config::AppConfig,
    catalog_root: &Path,
    args: &RunCommandArgs,
) -> ExitCode {
    finish_cli_result(
        "Replay",
        (|| -> Result<ExitCode, String> {
            if args.record_cassette.is_some() {
                return Err("--record-cassette and --replay-cassette cannot be used together".to_string());
            }
            if args.resume.is_some() {
                return Err("--resume and --replay-cassette cannot be used together".to_string());
            }
            let cassette_dir =
                args.replay_cassette.as_deref().ok_or_else(|| "missing --replay-cassette directory".to_string())?;
            let env_overrides = parse_env_overrides(&args.env)?;
            let inputs = args.input.read(catalog_root).map_err(|error| error.to_string())?;
            if inputs.is_some() && !env_overrides.is_empty() {
                return Err(
                    "--env cannot be combined with --input or --input-file: mutating shell environment after template admission causes bound workflow revision drift"
                        .to_string(),
                );
            }
            let expected_inputs_blake3 = compute_workflow_inputs_blake3(inputs.as_ref(), &env_overrides);
            let store_path = config::store_path(&app_config.data_dir);
            let workflow = Store::load_workflow_read_only(&store_path, &args.workflow)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("workflow not found: {}", args.workflow))?;
            let revision = orchestration::workflow_revision(&workflow).map_err(|error| error.to_string())?;
            let expected_revision = format!("blake3:{}", revision.content_hash);
            let adapter = load_verified_cassette_adapter(
                app_config,
                cassette_dir,
                &workflow,
                &expected_revision,
                &expected_inputs_blake3,
            )?;
            let (replayed_entries, any_node_failed) = replay_cassette_nodes(&workflow, &adapter)?;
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
            emit_cassette_replay_summary(&summary, args.output, succeeded)
        })(),
    )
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

pub(crate) async fn run_workflow_command(app_config: &config::AppConfig, args: &WorkflowCommandArgs) -> ExitCode {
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
            let store = open_store(app_config)?;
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
            let store = open_store(app_config)?;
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
                        println!("  edge {}:{} -> {}:{}", edge.from_node, edge.from_port, edge.to_node, edge.to_port);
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
