//! `lattice doctor` CLI handler and readiness fact collectors.

use std::path::Path;
use std::process::ExitCode;

use lattice::config;
use lattice::credentials::CredentialProvider as _;
use lattice::store::Store;
use lattice::triggers::TriggerDefinition;
use lattice::webhooks;
use lattice::workflow_validation;

use super::ENV_CREDENTIAL_PROVIDER_ID;
use super::args::DoctorCommandArgs;
use super::args::DoctorOutputFormat;
use super::exchange::write_stdout_and_flush;
use crate::doctor;

// r[impl n8nclone.operator_diagnostics.doctor_command]
pub(crate) fn run_doctor_command(
    config_path: &Path,
    data_dir_override: Option<&Path>,
    args: &DoctorCommandArgs,
) -> ExitCode {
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

fn build_doctor_credential_registry(
    app_config: &config::AppConfig,
    checks: &mut Vec<doctor::Fact>,
) -> Option<Option<lattice::credentials::CredentialProviderRegistry>> {
    if app_config.credential_providers.is_empty() {
        return Some(None);
    }
    match app_config.credential_registry(&[], std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))) {
        Ok(registry) => Some(Some(registry)),
        Err(error) => {
            checks.push(
                doctor::Fact::fatal(
                    doctor::CHECK_WORKFLOWS,
                    format!("credential provider setup failed: {}", error.code()),
                )
                .with_remediation("fix credential_providers and credential_hosts configuration"),
            );
            None
        }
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
    let Some(registry) = build_doctor_credential_registry(app_config, checks) else {
        return;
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
            Ok(None) => checks.push(
                doctor::Fact::fatal(
                    doctor::CHECK_WORKFLOWS,
                    format!("workflow disappeared while checking: {workflow_name}"),
                )
                .with_remediation("rerun doctor or inspect the store"),
            ),
            Err(error) => checks.push(
                doctor::Fact::fatal(
                    doctor::CHECK_WORKFLOWS,
                    format!("workflow load failed for {workflow_name}: {error}"),
                )
                .with_remediation("inspect or re-import the workflow"),
            ),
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
