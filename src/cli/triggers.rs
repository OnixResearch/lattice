//! Scheduler daemon, scheduler occurrences, trigger inspection, and webhook listener CLI handlers.

use std::collections::HashSet;
use std::process::ExitCode;
use std::sync::Arc;

use lattice::config;
use lattice::credentials::CredentialProviderRegistry;
use lattice::headless;
use lattice::scheduler;
use lattice::scheduler::ScheduleDaemonOutcome;
use lattice::scheduler::ScheduleSkipReason;
use lattice::store::Store;
use lattice::triggers::TriggerDefinition;
use lattice::triggers::TriggerRunRecord;
use lattice::webhooks;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;

use super::ENV_CREDENTIAL_PROVIDER_ID;
use super::args::RunOutputFormat;
use super::args::SchedulerDaemonArgs;
use super::args::SchedulerOccurrenceCliCommand;
use super::args::SchedulerOccurrencesCommandArgs;
use super::args::TriggerCliCommand;
use super::args::TriggersCommandArgs;
use super::args::WebhookListenArgs;
use super::exchange::count_to_u64;
use super::exchange::finish_cli_result;
use super::exchange::open_store;
use super::exchange::write_stdout_and_flush;

const WEBHOOK_MAX_IN_FLIGHT_CONNECTIONS: usize = 32;
const MAX_SCHEDULE_OCCURRENCE_LIMIT: u64 = 100;

// r[impl n8nclone.scheduling.daemon.run_due]
pub(crate) async fn run_scheduler_daemon_once(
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
    let evaluation = scheduler::evaluate_due_runs(&schedules, now_epoch_ms, &HashSet::new());

    for skipped in evaluation.skipped_runs {
        if skipped.reason == ScheduleSkipReason::MissedRunSkipped {
            update_schedule_next_run(&store, &skipped.schedule_id, skipped.next_run_epoch_ms);
        }
        let outcome = ScheduleDaemonOutcome::Skipped(skipped);
        println!("{}", scheduler::render_daemon_outcome(&outcome));
    }

    for plan in evaluation.due_runs {
        let outcome = execute_due_schedule_plan(&store, app_config, &plan).await;
        println!("{}", scheduler::render_daemon_outcome(&outcome));
    }

    Ok(ExitCode::SUCCESS)
}

async fn execute_due_schedule_plan(
    store: &Store,
    app_config: &config::AppConfig,
    plan: &scheduler::DueRunPlan,
) -> ScheduleDaemonOutcome {
    let resolution = match scheduler::shell::claim_due_occurrence(store, plan) {
        Ok(resolution) => resolution,
        Err(scheduler::shell::Error::MissingWorkflow(error)) => {
            update_schedule_next_run(store, &plan.schedule_id, plan.next_run_epoch_ms);
            return schedule_error_outcome(plan, error);
        }
        Err(error) => return schedule_error_outcome(plan, error.to_string()),
    };
    let occurrence = match resolution {
        scheduler::ScheduleOccurrenceClaimResolution::Inserted(occurrence) => occurrence,
        scheduler::ScheduleOccurrenceClaimResolution::Existing(occurrence) => {
            return ScheduleDaemonOutcome::Skipped(scheduler::SkippedScheduleRun {
                schedule_id: plan.schedule_id.clone(),
                workflow_name: plan.workflow_name.clone(),
                reason: ScheduleSkipReason::OccurrenceAlreadyClaimed,
                next_run_epoch_ms: occurrence.next_run_epoch_ms,
            });
        }
        scheduler::ScheduleOccurrenceClaimResolution::StaleSchedule {
            current_next_run_epoch_ms,
        } => {
            return schedule_error_outcome(
                plan,
                format!("schedule occurrence is stale at {current_next_run_epoch_ms}"),
            );
        }
        scheduler::ScheduleOccurrenceClaimResolution::MissingSchedule => {
            return schedule_error_outcome(plan, "schedule disappeared before occurrence claim".to_string());
        }
    };
    match scheduler::shell::execute_occurrence_with_app_config(store, &occurrence, app_config).await {
        Ok(summary) => ScheduleDaemonOutcome::Started {
            schedule_id: plan.schedule_id.clone(),
            workflow_name: plan.workflow_name.clone(),
            summary: Box::new(summary),
            next_run_epoch_ms: plan.next_run_epoch_ms,
        },
        Err(error) => schedule_error_outcome(plan, error.to_string()),
    }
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
pub(crate) async fn run_scheduler_occurrences_command(
    app_config: &config::AppConfig,
    args: &SchedulerOccurrencesCommandArgs,
) -> ExitCode {
    let store = match open_store(app_config) {
        Ok(store) => store,
        Err(error) => return scheduler_occurrence_failure(&error),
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
pub(crate) fn run_triggers_command(app_config: &config::AppConfig, args: &TriggersCommandArgs) -> ExitCode {
    finish_cli_result(
        "Triggers",
        (|| -> Result<ExitCode, String> {
            let store = open_store(app_config)?;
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

struct WebhookListenerState {
    store: Arc<Store>,
    triggers: Arc<Vec<TriggerDefinition>>,
    provider: Arc<CredentialProviderRegistry>,
    app_config: Arc<config::AppConfig>,
    limits: webhooks::RequestLimits,
}

// r[impl n8nclone.scheduling.webhook_listener.process]
// r[impl n8nclone.tui_ux.webhook_listener.cli]
pub(crate) async fn run_webhook_listener_command(app_config: &config::AppConfig, args: &WebhookListenArgs) -> ExitCode {
    let (store, triggers, provider) = match load_webhook_listener_inputs(app_config) {
        Ok(inputs) => inputs,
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

    let state = WebhookListenerState {
        store: Arc::new(store),
        triggers: Arc::new(triggers),
        provider: Arc::new(provider),
        app_config: Arc::new(app_config.clone()),
        limits: webhooks::RequestLimits {
            max_body_bytes: args.max_body_bytes,
        },
    };
    serve_webhook_listener(listener, state).await
}

fn load_webhook_listener_inputs(
    app_config: &config::AppConfig,
) -> Result<(Store, Vec<TriggerDefinition>, CredentialProviderRegistry), String> {
    let store = open_store(app_config)?;
    let triggers = store.list_triggers().map_err(|error| error.to_string())?;
    let provider = webhook_credential_provider(app_config, &triggers)?;
    Ok((store, triggers, provider))
}

async fn serve_webhook_listener(listener: TcpListener, state: WebhookListenerState) -> ExitCode {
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
        let store = Arc::clone(&state.store);
        let triggers = Arc::clone(&state.triggers);
        let provider = Arc::clone(&state.provider);
        let listener_config = Arc::clone(&state.app_config);
        let limits = state.limits;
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
        .credential_registry(&env_keys, Arc::new(std::sync::atomic::AtomicBool::new(false)))
        .map_err(|error| error.code().to_string())
}
