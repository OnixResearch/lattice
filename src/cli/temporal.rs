//! `lattice lineage` and `lattice queue` CLI handlers (Continue-As-New lineage & fleet task
//! queues).

use std::process::ExitCode;

use lattice::config;
use lattice::store::Store;
use lattice::temporal_control::FleetTaskQueue;

use super::args::LineageCliCommand;
use super::args::LineageCommandArgs;
use super::args::QueueCliCommand;
use super::args::QueueCommandArgs;
use super::args::RunOutputFormat;
use super::exchange::finish_cli_result;
use super::exchange::now_epoch_ms_u64;
use super::exchange::print_json_pretty;
use super::exchange::resolve_workflow_revision_strict;

pub(crate) fn run_lineage_show_read_only(
    app_config: &config::AppConfig,
    root_run_id: u64,
    output: RunOutputFormat,
) -> ExitCode {
    let chain = match lattice::temporal_control::open_shared_database_read_only(&app_config.data_dir) {
        Ok(None) => Vec::new(),
        Ok(Some(ro_db)) => match lattice::temporal_control::ContinueAsNewLedger::lineage_read_only(&ro_db, root_run_id)
        {
            Ok(chain) => chain,
            Err(error) => {
                eprintln!("Lineage show failed: {error}");
                return ExitCode::FAILURE;
            }
        },
        Err(error) => {
            eprintln!("Lineage show failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    render_lineage_chain(root_run_id, &chain, output)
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
        RunOutputFormat::Json => print_json_pretty("Lineage show", &chain),
    }
}

struct LineageAdmitRequest<'a> {
    parent_run_id: u64,
    workflow: &'a str,
    generation: u32,
    remaining_budget: u64,
    inputs: Option<&'a str>,
    approved: bool,
    workflow_revision: Option<&'a str>,
    output: RunOutputFormat,
}

fn verify_lineage_parent_and_policy(
    app_config: &config::AppConfig,
    parent_run_id: u64,
    workflow: &str,
) -> Result<lattice::temporal_control::ContinueAsNewPolicy, String> {
    let store_path = config::store_path(&app_config.data_dir);
    let parent_record = Store::load_run_read_only(&store_path, lattice::engine::RunId(parent_run_id))
        .map_err(|error| format!("could not load parent run {parent_run_id}: {error}"))?
        .ok_or_else(|| format!("parent run {parent_run_id} not found in authoritative store"))?;
    if parent_record.finished_epoch_ms.is_none() {
        return Err(format!("parent run {parent_run_id} is not terminal and cannot continue-as-new"));
    }
    if parent_record.workflow_name != workflow {
        return Err(format!(
            "parent run {parent_run_id} belongs to workflow '{}', not '{workflow}'",
            parent_record.workflow_name
        ));
    }
    let saved_workflow = Store::load_workflow_read_only(&store_path, workflow)
        .map_err(|error| format!("could not load workflow '{workflow}': {error}"))?
        .ok_or_else(|| format!("workflow '{workflow}' not found"))?;
    saved_workflow
        .continue_as_new
        .ok_or_else(|| format!("workflow '{workflow}' does not declare a pinned continue_as_new policy"))
}

fn run_lineage_admit(app_config: &config::AppConfig, req: LineageAdmitRequest<'_>) -> ExitCode {
    finish_cli_result(
        "Lineage admit",
        (|| -> Result<ExitCode, String> {
            let next_inputs = match req.inputs {
                Some(raw) => serde_json::from_str::<serde_json::Value>(raw)
                    .map_err(|error| format!("invalid --inputs JSON: {error}"))?,
                None => serde_json::json!({}),
            };
            let pinned_policy = verify_lineage_parent_and_policy(app_config, req.parent_run_id, req.workflow)?;
            let resolved_revision = resolve_workflow_revision_strict(app_config, req.workflow, req.workflow_revision)?;
            let db = lattice::temporal_control::open_shared_database(&app_config.data_dir)?;
            let ledger =
                lattice::temporal_control::ContinueAsNewLedger::from_database(db).map_err(|error| error.to_string())?;
            let handoff = lattice::temporal_control::ContinueAsNewHandoff {
                parent_run_id: req.parent_run_id,
                workflow_name: req.workflow.to_string(),
                workflow_revision: resolved_revision,
                generation_index: req.generation,
                remaining_budget_units: req.remaining_budget,
                next_inputs,
                operator_approved: req.approved,
            };
            let edge = ledger.admit_next_generation(handoff, &pinned_policy).map_err(|error| error.to_string())?;
            Ok(match req.output {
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
                RunOutputFormat::Json => print_json_pretty("Lineage admit", &edge),
            })
        })(),
    )
}

pub(crate) fn run_lineage_command(app_config: &config::AppConfig, args: &LineageCommandArgs) -> ExitCode {
    match &args.command {
        LineageCliCommand::Show { root_run_id, output } => {
            run_lineage_show_read_only(app_config, *root_run_id, *output)
        }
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
        } => run_lineage_admit(app_config, LineageAdmitRequest {
            parent_run_id: *parent_run_id,
            workflow,
            generation: *generation,
            remaining_budget: *remaining_budget,
            inputs: inputs.as_deref(),
            approved: *approved,
            workflow_revision: workflow_revision.as_deref(),
            output: *output,
        }),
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

pub(crate) fn run_queue_command(app_config: &config::AppConfig, args: &QueueCommandArgs) -> ExitCode {
    let db = match lattice::temporal_control::open_shared_database(&app_config.data_dir) {
        Ok(db) => db,
        Err(error) => {
            eprintln!("Queue failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let task_queue = match FleetTaskQueue::from_database(db) {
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
        } => run_queue_enqueue(app_config, &task_queue, QueueEnqueueInput {
            queue,
            item_id,
            workflow,
            run_id: *run_id,
            node_id: *node_id,
            cap,
            workflow_revision: workflow_revision.as_deref(),
            output: *output,
        }),
        QueueCliCommand::Lease {
            queue,
            worker_id,
            cap,
            max_concurrent,
            lease_timeout_ms,
            output,
        } => run_queue_lease(&task_queue, queue, worker_id, cap, *max_concurrent, *lease_timeout_ms, *output),
        QueueCliCommand::Heartbeat {
            item_id,
            lease_token,
            extend_ms,
            progress,
            output,
        } => run_queue_heartbeat(&task_queue, item_id, lease_token, *extend_ms, progress.as_deref(), *output),
        QueueCliCommand::Complete {
            item_id,
            lease_token,
            output_digest,
            output,
        } => run_queue_complete(&task_queue, item_id, lease_token, output_digest, *output),
        QueueCliCommand::Reclaim { queue, output } => run_queue_reclaim(&task_queue, queue, *output),
    }
}

struct QueueEnqueueInput<'a> {
    queue: &'a str,
    item_id: &'a str,
    workflow: &'a str,
    run_id: u64,
    node_id: u64,
    cap: &'a [String],
    workflow_revision: Option<&'a str>,
    output: RunOutputFormat,
}

fn run_queue_enqueue(
    app_config: &config::AppConfig,
    task_queue: &FleetTaskQueue,
    input: QueueEnqueueInput<'_>,
) -> ExitCode {
    finish_cli_result(
        "Queue enqueue",
        (|| -> Result<ExitCode, String> {
            let resolved_revision =
                resolve_workflow_revision_strict(app_config, input.workflow, input.workflow_revision)?;
            let item = lattice::temporal_control::QueuedWorkItem {
                item_id: input.item_id.to_string(),
                queue_name: input.queue.to_string(),
                workflow_name: input.workflow.to_string(),
                workflow_revision: resolved_revision,
                run_id: input.run_id,
                node_id: input.node_id,
                required_capabilities: input.cap.to_vec(),
                payload_blake3: compute_queue_payload_blake3(
                    input.queue,
                    input.item_id,
                    input.workflow,
                    input.run_id,
                    input.node_id,
                    input.cap,
                ),
            };
            let record = task_queue.enqueue(item, now_epoch_ms_u64()).map_err(|error| error.to_string())?;
            Ok(match input.output {
                RunOutputFormat::Text => {
                    println!(
                        "enqueued item={} queue={} seq={} state={:?}",
                        record.item.item_id, record.item.queue_name, record.enqueue_seq, record.state,
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Queue enqueue", &record),
            })
        })(),
    )
}

fn run_queue_lease(
    task_queue: &FleetTaskQueue,
    queue: &str,
    worker_id: &str,
    cap: &[String],
    max_concurrent: u32,
    lease_timeout_ms: u64,
    output: RunOutputFormat,
) -> ExitCode {
    finish_cli_result(
        "Queue lease",
        (|| -> Result<ExitCode, String> {
            let queue_config = lattice::temporal_control::TaskQueueConfig {
                queue_name: queue.to_string(),
                max_concurrent,
                lease_timeout_ms,
            };
            let lease = task_queue
                .lease_next(worker_id, cap, &queue_config, now_epoch_ms_u64())
                .map_err(|error| error.to_string())?;
            Ok(match output {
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
                RunOutputFormat::Json => print_json_pretty("Queue lease", &lease),
            })
        })(),
    )
}

fn run_queue_heartbeat(
    task_queue: &FleetTaskQueue,
    item_id: &str,
    lease_token: &str,
    extend_ms: u64,
    progress: Option<&str>,
    output: RunOutputFormat,
) -> ExitCode {
    finish_cli_result(
        "Queue heartbeat",
        (|| -> Result<ExitCode, String> {
            let progress_json = match progress {
                Some(raw) => Some(
                    serde_json::from_str::<serde_json::Value>(raw)
                        .map_err(|error| format!("invalid --progress JSON: {error}"))?,
                ),
                None => None,
            };
            let lease = task_queue
                .heartbeat_lease(item_id, lease_token, now_epoch_ms_u64(), extend_ms, progress_json)
                .map_err(|error| error.to_string())?;
            Ok(match output {
                RunOutputFormat::Text => {
                    println!(
                        "heartbeat item={} worker={} expires_at_ms={}",
                        lease.item_id, lease.worker_id, lease.expires_at_ms,
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Queue heartbeat", &lease),
            })
        })(),
    )
}

fn run_queue_complete(
    task_queue: &FleetTaskQueue,
    item_id: &str,
    lease_token: &str,
    output_digest: &str,
    output: RunOutputFormat,
) -> ExitCode {
    finish_cli_result(
        "Queue complete",
        (|| -> Result<ExitCode, String> {
            let record = task_queue
                .complete_lease(item_id, lease_token, output_digest, now_epoch_ms_u64())
                .map_err(|error| error.to_string())?;
            Ok(match output {
                RunOutputFormat::Text => {
                    println!(
                        "completed item={} state={:?} output_digest={}",
                        record.item.item_id,
                        record.state,
                        record.output_digest.as_deref().unwrap_or(""),
                    );
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Queue complete", &record),
            })
        })(),
    )
}

fn run_queue_reclaim(task_queue: &FleetTaskQueue, queue: &str, output: RunOutputFormat) -> ExitCode {
    finish_cli_result(
        "Queue reclaim",
        (|| -> Result<ExitCode, String> {
            let reclaimed = task_queue
                .reclaim_expired_leases_for_queue(queue, now_epoch_ms_u64())
                .map_err(|error| error.to_string())?;
            let report = serde_json::json!({
                "queue": queue,
                "reclaimed_item_ids": reclaimed,
            });
            Ok(match output {
                RunOutputFormat::Text => {
                    println!("reclaimed {} expired leases for queue '{}'", reclaimed.len(), queue);
                    ExitCode::SUCCESS
                }
                RunOutputFormat::Json => print_json_pretty("Queue reclaim", &report),
            })
        })(),
    )
}
