//! Wave 48 CLI adapters for Lattice shift-left static verification (`lint`, `plan`,
//! `sim`), read-only MCP (`mcp`), Valence/Noble verification gates (`valence-gate`),
//! and closed-loop failed-run incident exports (`runs export-incident`).

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use clap::Subcommand;
use serde::Serialize;

use crate::engine::workflow::Workflow;
use crate::mcp_server::McpAnalysisHooks;
use crate::mcp_server::McpServerContext;
use crate::mcp_server::SimulationModeKind;
use crate::mcp_server::SimulationRequest;
use crate::mcp_server::run_mcp_stdio;
use crate::shift_left::DEFAULT_MAX_SCENARIOS;
use crate::shift_left::LintOptions;
use crate::shift_left::SimulationMode;
use crate::shift_left::explain_workflow_plan;
use crate::shift_left::lint_workflow_with_options;
use crate::shift_left::load_workflow_from_nickel_file;
use crate::shift_left::simulate_workflow;
use crate::store::Store;
use crate::trust_bridge::GateReceiptInput;
use crate::trust_bridge::LineageTargetKind;
use crate::trust_bridge::NobleGateRequest;
use crate::trust_bridge::ValenceGateQuery;
use crate::trust_bridge::ValenceShortCircuitDecision;
use crate::trust_bridge::ValenceStoreLayout;
use crate::trust_bridge::ValenceVerdict;
use crate::trust_bridge::check_valence_short_circuit;
use crate::trust_bridge::emit_gate_receipt_bundle;
use crate::trust_bridge::evaluate_noble_gate;
use crate::trust_bridge::export_incident_from_store_run;
use crate::trust_bridge::write_receipt_to_store;
use crate::workflow_validation::DiagnosticSeverity;

/// CLI arguments for `lattice lint`.
#[derive(Args, Debug)]
pub struct LintCommandArgs {
    /// Path to a typed Nickel workflow file (`.ncl`)
    pub file: PathBuf,
    /// Promote shell-injection warnings to fatal errors
    #[arg(long)]
    pub strict: bool,
    /// Emit machine-readable JSON (`lattice.lint.v1`)
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice plan`.
#[derive(Args, Debug)]
pub struct PlanCommandArgs {
    /// Path to a typed Nickel workflow file (`.ncl`)
    pub file: PathBuf,
    /// Emit machine-readable JSON (`lattice.plan.v1`)
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice sim`.
#[derive(Args, Debug)]
pub struct SimCommandArgs {
    /// Path to a typed Nickel workflow file (`.ncl`)
    pub file: PathBuf,
    /// Exhaustively simulate all reachable Condition branches (default)
    #[arg(long)]
    pub all_branches: bool,
    /// Inject a simulated failure at the named node ID or label
    #[arg(long = "fail-at", value_name = "NODE")]
    pub fail_at: Option<String>,
    /// Maximum scenarios to simulate in all-branches mode
    #[arg(long, default_value_t = DEFAULT_MAX_SCENARIOS)]
    pub max_scenarios: usize,
    /// Emit machine-readable JSON (`lattice.sim.v1`)
    #[arg(long)]
    pub json: bool,
}

/// CLI arguments for `lattice mcp`.
#[derive(Args, Debug)]
pub struct McpCommandArgs {
    /// Workspace root directory confining all on-disk workflow reads (defaults to current directory)
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

/// CLI arguments for `lattice valence-gate`.
#[derive(Args, Debug)]
pub struct ValenceGateCommandArgs {
    #[command(subcommand)]
    pub command: ValenceGateSubcommand,
}

#[derive(Subcommand, Debug)]
pub enum ValenceGateSubcommand {
    /// Check a single-file or O(1) sharded Valence proof cache for a 0ms short-circuit hit
    Check {
        #[arg(long, value_name = "PATH")]
        store: PathBuf,
        #[arg(long = "fn-hash", value_name = "HEX")]
        fn_hash: String,
        #[arg(long = "contract-hash", value_name = "HEX")]
        contract_hash: String,
        #[arg(long = "policy-hash", value_name = "HEX")]
        policy_hash: String,
        #[arg(long, value_name = "KIND")]
        kind: String,
        #[arg(long)]
        json: bool,
    },
    /// Emit and persist a canonical Valence verification receipt + lineage bundle
    Emit {
        #[arg(long, value_name = "PATH")]
        store: PathBuf,
        #[arg(long = "workflow-id", value_name = "ID")]
        workflow_id: String,
        #[arg(long = "workflow-revision", value_name = "HEX")]
        workflow_revision: String,
        #[arg(long = "fn-hash", value_name = "HEX")]
        fn_hash: String,
        #[arg(long = "contract-hash", value_name = "HEX")]
        contract_hash: String,
        #[arg(long = "policy-hash", value_name = "HEX")]
        policy_hash: String,
        #[arg(long, value_name = "KIND")]
        kind: String,
        #[arg(long, value_name = "VERDICT")]
        verdict: String,
        #[arg(long = "verifier-version", value_name = "VERSION")]
        verifier_version: String,
        #[arg(long = "proof-hash", value_name = "HEX")]
        proof_hash: Option<String>,
        #[arg(long = "repo", value_name = "OWNER/REPO")]
        repos: Vec<String>,
        #[arg(long = "lineage-out", value_name = "PATH")]
        lineage_out: Option<PathBuf>,
        #[arg(long)]
        sharded: bool,
        #[arg(long)]
        json: bool,
    },
    /// Evaluate a Noble `.nssa` kernel (and optional `.npkg` v3) via `noble guard-nssa` / `valence-export`
    Noble {
        #[arg(long, value_name = "FILE")]
        nssa: PathBuf,
        #[arg(long = "spec-id", value_name = "HEX")]
        spec_id: Option<String>,
        #[arg(long = "contract-id", value_name = "HEX")]
        contract_id: Option<String>,
        #[arg(long, value_name = "FILE")]
        npkg: Option<PathBuf>,
        #[arg(long, value_name = "FILE")]
        evidence: Option<PathBuf>,
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
        #[arg(long = "noble-bin", value_name = "PATH")]
        noble_bin: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

/// CLI arguments for `lattice runs export-incident`.
#[derive(Args, Debug)]
pub struct ExportIncidentArgs {
    /// Persisted run ID of the failed workflow run
    #[arg(long = "run-id")]
    pub run_id: u64,
    /// Optional path to write the `mneme` incident JSON (accepted by `kiln-fleet mneme-record-incident --from-chaoscontrol`)
    #[arg(long = "out", value_name = "PATH")]
    pub out: Option<PathBuf>,
    /// Optional path to write the deterministic `lattice sim` regression fixture JSON
    #[arg(long = "sim-out", value_name = "PATH")]
    pub sim_out: Option<PathBuf>,
    /// Emit machine-readable JSON (`lattice.run-incident.v1`)
    #[arg(long)]
    pub json: bool,
}

/// Returns [`McpAnalysisHooks`] wired directly to Wave 48's `shift_left` static verifier,
/// branch simulator, and execution planner.
#[must_use]
pub fn shift_left_mcp_hooks() -> McpAnalysisHooks {
    McpAnalysisHooks {
        lint_hook: mcp_shift_left_lint,
        sim_hook: mcp_shift_left_sim,
        plan_hook: mcp_shift_left_plan,
    }
}

fn mcp_shift_left_lint(workflow: &Workflow, strict: bool) -> Result<serde_json::Value, String> {
    let report = lint_workflow_with_options(workflow, LintOptions { strict });
    serde_json::to_value(report).map_err(|error| format!("serialize lint report: {error}"))
}

fn mcp_shift_left_sim(
    workflow: &Workflow,
    request: &SimulationRequest,
) -> Result<serde_json::Value, String> {
    let mode = match request.mode {
        SimulationModeKind::AllBranches => SimulationMode::AllBranches {
            max_scenarios: request.max_scenarios,
        },
        SimulationModeKind::FailAt => {
            let node_id = request
                .fail_node_id
                .clone()
                .ok_or_else(|| "fail_at simulation mode requires `fail_node_id`".to_owned())?;
            SimulationMode::FailAtNode { node_id }
        }
    };
    let report = simulate_workflow(workflow, mode);
    serde_json::to_value(report).map_err(|error| format!("serialize simulation report: {error}"))
}

fn mcp_shift_left_plan(workflow: &Workflow) -> Result<serde_json::Value, String> {
    let report = explain_workflow_plan(workflow);
    serde_json::to_value(report).map_err(|error| format!("serialize plan report: {error}"))
}

pub fn run_lint(args: &LintCommandArgs) -> ExitCode {
    let workflow = match load_workflow_from_nickel_file(&args.file) {
        Ok(workflow) => workflow,
        Err(error) => {
            eprintln!("Lint failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let report = lint_workflow_with_options(&workflow, LintOptions { strict: args.strict });
    if args.json {
        if !print_json_pretty("Lint", &report) {
            return ExitCode::FAILURE;
        }
    } else {
        println!(
            "Workflow '{}' lint: {} (fatal={}, warnings={})",
            report.workflow_name,
            if report.passed { "PASS" } else { "FAIL" },
            report.fatal_count,
            report.warning_count
        );
        for diag in &report.diagnostics {
            let sev = match diag.severity {
                DiagnosticSeverity::Fatal => "FATAL",
                DiagnosticSeverity::Warning => "WARN",
            };
            println!("  [{sev}] {:?}: {}", diag.code, diag.message);
        }
    }
    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub fn run_plan(args: &PlanCommandArgs) -> ExitCode {
    let workflow = match load_workflow_from_nickel_file(&args.file) {
        Ok(workflow) => workflow,
        Err(error) => {
            eprintln!("Plan failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let report = explain_workflow_plan(&workflow);
    if args.json {
        if !print_json_pretty("Plan", &report) {
            return ExitCode::FAILURE;
        }
    } else {
        println!(
            "Workflow '{}' plan: {} waves, critical_path={} nodes, max_timeout={}ms",
            report.workflow_name,
            report.waves.len(),
            report.critical_path_nodes.len(),
            report.estimated_max_timeout_ms
        );
        for (idx, wave) in report.waves.iter().enumerate() {
            println!("  wave {}: {}", idx + 1, wave.join(", "));
        }
    }
    ExitCode::SUCCESS
}

pub fn run_sim(args: &SimCommandArgs) -> ExitCode {
    let workflow = match load_workflow_from_nickel_file(&args.file) {
        Ok(workflow) => workflow,
        Err(error) => {
            eprintln!("Simulation failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mode = if let Some(node_id) = &args.fail_at {
        SimulationMode::FailAtNode {
            node_id: node_id.clone(),
        }
    } else {
        SimulationMode::AllBranches {
            max_scenarios: args.max_scenarios.max(1),
        }
    };
    let report = simulate_workflow(&workflow, mode);
    if args.json {
        if !print_json_pretty("Sim", &report) {
            return ExitCode::FAILURE;
        }
    } else {
        println!(
            "Workflow '{}' simulation: scenarios={}, completed={}, deadlocked={}, branches={}/{} ({}%)",
            report.workflow_name,
            report.scenarios_run,
            report.completed_scenarios,
            report.deadlocked_scenarios,
            report.branches_covered,
            report.total_branches,
            report.branch_coverage_pct
        );
    }
    if report.deadlocked_scenarios == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub fn run_mcp(args: &McpCommandArgs) -> ExitCode {
    let workspace_root = match &args.root {
        Some(root) => root.clone(),
        None => match std::env::current_dir() {
            Ok(dir) => dir,
            Err(error) => {
                eprintln!("MCP failed: cannot determine current working directory: {error}");
                return ExitCode::FAILURE;
            }
        },
    };
    let ctx = McpServerContext::with_hooks(workspace_root, shift_left_mcp_hooks());
    match run_mcp_stdio(&ctx) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("MCP server error: {error}");
            ExitCode::FAILURE
        }
    }
}

pub fn run_valence_gate(args: &ValenceGateCommandArgs) -> ExitCode {
    match &args.command {
        ValenceGateSubcommand::Check {
            store,
            fn_hash,
            contract_hash,
            policy_hash,
            kind,
            json,
        } => {
            let query = ValenceGateQuery {
                canonical_fn_blake3: fn_hash.clone(),
                contract_hash: contract_hash.clone(),
                policy_hash: policy_hash.clone(),
                verifier_kind: kind.clone(),
            };
            match check_valence_short_circuit(store, &query) {
                Ok(outcome) => {
                    if *json {
                        if !print_json_pretty("Valence gate check", &outcome) {
                            return ExitCode::FAILURE;
                        }
                    } else {
                        match &outcome.decision {
                            ValenceShortCircuitDecision::Hit {
                                provenance_badge, ..
                            } => println!("HIT: {provenance_badge}"),
                            ValenceShortCircuitDecision::Miss {
                                reason, refuted, ..
                            } => println!("MISS (refuted={refuted}): {reason}"),
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("Valence gate check failed: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        ValenceGateSubcommand::Emit {
            store,
            workflow_id,
            workflow_revision,
            fn_hash,
            contract_hash,
            policy_hash,
            kind,
            verdict,
            verifier_version,
            proof_hash,
            repos,
            lineage_out,
            sharded,
            json,
        } => {
            let parsed_verdict = match parse_verdict(verdict) {
                Ok(v) => v,
                Err(error) => {
                    eprintln!("Valence gate emit failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let observed_repos: BTreeSet<String> = repos.iter().cloned().collect();
            let input = GateReceiptInput {
                workflow_id: workflow_id.clone(),
                workflow_revision: workflow_revision.clone(),
                canonical_fn_blake3: fn_hash.clone(),
                contract_hash: contract_hash.clone(),
                policy_hash: policy_hash.clone(),
                verifier_kind: kind.clone(),
                verifier_version: verifier_version.clone(),
                verdict: parsed_verdict,
                proof_artifact_hash: proof_hash.clone(),
                provenance_badge: None,
                observed_repos,
                target_node_kind: LineageTargetKind::FormalProof,
                target_node_id: None,
                source_path: None,
                mac_signing_key: None,
            };
            let bundle = match emit_gate_receipt_bundle(&input) {
                Ok(bundle) => bundle,
                Err(error) => {
                    eprintln!("Valence gate emit failed: {error}");
                    return ExitCode::FAILURE;
                }
            };
            let layout = if *sharded {
                ValenceStoreLayout::ShardedDir
            } else {
                ValenceStoreLayout::Auto
            };
            if let Err(error) = write_receipt_to_store(store, &bundle.receipt, layout) {
                eprintln!("Valence gate emit failed: {error}");
                return ExitCode::FAILURE;
            }
            if let Some(lineage_path) = lineage_out
                && let Err(error) = write_json_file(lineage_path, &bundle.lineage)
            {
                eprintln!("Valence gate emit failed: {error}");
                return ExitCode::FAILURE;
            }
            if *json {
                if !print_json_pretty("Valence gate emit", &bundle) {
                    return ExitCode::FAILURE;
                }
            } else {
                println!(
                    "Recorded receipt {} ({}) -> {}",
                    bundle.receipt.key_hash,
                    bundle.receipt.provenance_badge,
                    store.display()
                );
            }
            ExitCode::SUCCESS
        }
        ValenceGateSubcommand::Noble {
            nssa,
            spec_id,
            contract_id,
            npkg,
            evidence,
            repo,
            noble_bin,
            json,
        } => {
            let req = NobleGateRequest {
                nssa_path: nssa.clone(),
                noble_bin: noble_bin.clone(),
                spec_id: spec_id.clone(),
                contract_id: contract_id.clone(),
                npkg_path: npkg.clone(),
                evidence_path: evidence.clone(),
                repo: repo.clone(),
            };
            match evaluate_noble_gate(&req) {
                Ok(report) => {
                    if *json {
                        if !print_json_pretty("Noble gate", &report) {
                            return ExitCode::FAILURE;
                        }
                    } else {
                        println!(
                            "Noble gate '{}': ok={}, verdict={:?}, functions={}",
                            report.nssa_path,
                            report.ok,
                            report.verdict,
                            report.functions.len()
                        );
                    }
                    if report.ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(error) => {
                    eprintln!("Noble gate failed: {error}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

pub fn run_export_incident(store_path: &Path, args: &ExportIncidentArgs) -> ExitCode {
    let store = match Store::new(store_path) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Export incident failed: open store {}: {error}", store_path.display());
            return ExitCode::FAILURE;
        }
    };
    let export = match export_incident_from_store_run(&store, &args.run_id.to_string()) {
        Ok(export) => export,
        Err(error) => {
            eprintln!("Export incident failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(out_path) = &args.out
        && let Err(error) = write_json_file(out_path, &export.mneme_incident)
    {
        eprintln!("Export incident failed: {error}");
        return ExitCode::FAILURE;
    }
    if let Some(sim_out_path) = &args.sim_out
        && let Err(error) = write_json_file(sim_out_path, &export.sim_regression)
    {
        eprintln!("Export incident failed: {error}");
        return ExitCode::FAILURE;
    }
    if args.json {
        if !print_json_pretty("Export incident", &export) {
            return ExitCode::FAILURE;
        }
    } else {
        println!(
            "Exported incident {} for failed run {} (node={}, pattern='{}')",
            export.incident_blake3,
            export.run_id,
            export.failed_node_id,
            export.mneme_incident.match_pattern
        );
    }
    ExitCode::SUCCESS
}

fn parse_verdict(raw: &str) -> Result<ValenceVerdict, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "verified" => Ok(ValenceVerdict::Verified),
        "refuted" => Ok(ValenceVerdict::Refuted),
        "unknown" => Ok(ValenceVerdict::Unknown),
        other => Err(format!(
            "invalid verdict `{other}`; expected `verified`, `refuted`, or `unknown`"
        )),
    }
}

fn write_json_file<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let mut rendered = serde_json::to_string_pretty(value)
        .map_err(|error| format!("serialize JSON for {}: {error}", path.display()))?;
    rendered.push('\n');
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create parent dir {}: {error}", parent.display()))?;
    }
    std::fs::write(path, rendered.as_bytes())
        .map_err(|error| format!("write {}: {error}", path.display()))
}

fn print_json_pretty<T: Serialize>(label: &str, value: &T) -> bool {
    match serde_json::to_string_pretty(value) {
        Ok(rendered) => {
            println!("{rendered}");
            true
        }
        Err(error) => {
            eprintln!("{label} failed: serialize JSON: {error}");
            false
        }
    }
}
