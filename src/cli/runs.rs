//! `lattice runs` CLI handlers and search-attribute / error-code helpers.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::ExitCode;

use lattice::config;
use lattice::headless;
use lattice::store::Store;

use super::args::RunOutputFormat;
use super::args::RunsCliCommand;
use super::args::RunsCommandArgs;
use super::exchange::finish_cli_result;
use super::exchange::now_epoch_ms_u64;
use super::exchange::print_json_pretty;
use super::exchange::write_stdout_and_flush;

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

pub(crate) fn run_runs_command(app_config: &config::AppConfig, args: &RunsCommandArgs) -> ExitCode {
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

pub(crate) fn classify_redacted_error_code(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    REDACTED_ERROR_CODE_RULES
        .iter()
        .find_map(|(patterns, code)| patterns.iter().any(|pattern| lower.contains(pattern)).then_some(*code))
        .unwrap_or("execution_error")
}

pub(crate) fn collect_redacted_run_error_codes(store: &Store, run_id: lattice::engine::RunId) -> Vec<&'static str> {
    let Ok(Some(details)) = store.load_run_details(run_id) else {
        return Vec::new();
    };
    let mut codes = BTreeSet::new();
    for node in &details.nodes {
        if let Some(error) = node.error.as_deref() {
            codes.insert(classify_redacted_error_code(error));
        }
    }
    codes.into_iter().collect()
}

fn load_run_node_error_codes_readonly(store_path: &Path, run_id: u64) -> BTreeMap<u64, &'static str> {
    use redb::ReadableDatabase as _;
    let Ok(database) = redb::ReadOnlyDatabase::open(store_path) else {
        return BTreeMap::new();
    };
    let Ok(transaction) = database.begin_read() else {
        return BTreeMap::new();
    };
    let Ok(table) = transaction.open_table(RUN_DETAILS_TABLE) else {
        return BTreeMap::new();
    };
    let Ok(Some(guard)) = table.get(run_id) else {
        return BTreeMap::new();
    };
    let Ok(details) = serde_json::from_slice::<lattice::store::RunDetailRecord>(guard.value()) else {
        return BTreeMap::new();
    };
    details
        .nodes
        .iter()
        .filter_map(|node| node.error.as_deref().map(|err| (node.node_id.0, classify_redacted_error_code(err))))
        .collect()
}

fn enrich_run_inspection_json(
    report: &lattice::run::inspection::Report,
    error_codes: &BTreeMap<u64, &'static str>,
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

fn enrich_run_inspection_text(rendered: String, error_codes: &BTreeMap<u64, &'static str>) -> String {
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

pub(crate) fn parse_search_attributes(entries: &[String]) -> Result<lattice_core::temporal::SearchAttributes, String> {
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

pub(crate) fn index_run_search_record(
    data_dir: &Path,
    summary: &headless::HeadlessRunSummary,
    attrs: &lattice_core::temporal::SearchAttributes,
) -> Result<(), String> {
    let db = lattice::temporal_control::open_shared_database(data_dir)?;
    let store = lattice::temporal_control::SignalQueryStore::from_database(db).map_err(|error| error.to_string())?;
    let mut search_attributes = BTreeMap::new();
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

fn load_active_signal_spec(
    app_config: &config::AppConfig,
    run_id: u64,
    signal_name: &str,
) -> Result<lattice::temporal_control::SignalSpec, String> {
    let store_path = config::store_path(&app_config.data_dir);
    let run_record = Store::load_run_read_only(&store_path, lattice::engine::RunId(run_id))
        .map_err(|error| format!("could not load run {run_id}: {error}"))?
        .ok_or_else(|| format!("run {run_id} not found in authoritative store"))?;
    if run_record.finished_epoch_ms.is_some() {
        return Err(format!("run {run_id} is already terminal and cannot accept signals"));
    }
    let workflow = Store::load_workflow_read_only(&store_path, &run_record.workflow_name)
        .map_err(|error| format!("could not load workflow: {error}"))?
        .ok_or_else(|| format!("workflow '{}' for run {run_id} not found", run_record.workflow_name))?;
    workflow
        .signals
        .iter()
        .find(|spec| spec.name == signal_name)
        .cloned()
        .ok_or_else(|| format!("signal '{signal_name}' is not declared on workflow '{}'", workflow.meta.name))
}

fn run_runs_signal_command(
    app_config: &config::AppConfig,
    run_id: u64,
    signal_name: &str,
    payload_raw: &str,
    allow_local_effects: bool,
    output: RunOutputFormat,
) -> ExitCode {
    finish_cli_result(
        "Signal",
        (|| -> Result<ExitCode, String> {
            if !allow_local_effects {
                return Err(format!(
                    "unauthorized signal '{signal_name}' for run {run_id}; pass --allow-local-effects to authorize mutating local signal state"
                ));
            }
            let payload: serde_json::Value =
                serde_json::from_str(payload_raw).map_err(|error| format!("invalid JSON payload: {error}"))?;
            let spec = load_active_signal_spec(app_config, run_id, signal_name)?;
            let db = lattice::temporal_control::open_shared_database(&app_config.data_dir)?;
            let store =
                lattice::temporal_control::SignalQueryStore::from_database(db).map_err(|error| error.to_string())?;
            let event = store
                .send_signal(run_id, &spec, payload, now_epoch_ms_u64(), allow_local_effects)
                .map_err(|error| error.to_string())?;
            Ok(match output {
                RunOutputFormat::Text => {
                    println!(
                        "signal seq={} run={} name={} blake3={}",
                        event.seq, event.run_id, event.signal_name, event.event_blake3,
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Signal", &event),
            })
        })(),
    )
}

fn run_runs_query_command(
    app_config: &config::AppConfig,
    run_id: u64,
    query_name: &str,
    output: RunOutputFormat,
) -> ExitCode {
    finish_cli_result(
        "Query",
        (|| -> Result<ExitCode, String> {
            let ro_db = lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("run {run_id} not found"))?;
            let result = lattice::temporal_control::SignalQueryStore::query_run_read_only(&ro_db, run_id, query_name)
                .map_err(|error| error.to_string())?;
            Ok(match output {
                RunOutputFormat::Text => {
                    println!("{result}");
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Query", &result),
            })
        })(),
    )
}
