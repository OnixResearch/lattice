use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use super::*;
use crate::engine::effect::execution::RunContextProvider as _;
use crate::engine::executor::Executor;
use crate::engine::executor::NodeStatus;
use crate::engine::executor::ShellSpawnContext;
use crate::engine::value::Value;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::NodeId;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;
use crate::headless::local_authority::LocalExactWorkflowAuthorityProvider;
use crate::orchestration::workflow_revision;
use crate::pre_commit_cas::SharedPreCommitCas;
use crate::pre_commit_daemon::CachedEvaluatedWorkflow;
use crate::pre_commit_daemon::DaemonWorkflowKey;
use crate::pre_commit_mesh::AspenOptions;
use crate::pre_commit_mesh::SignedReceiptInput;
use crate::pre_commit_mesh::is_key_security_error;
use crate::pre_commit_mesh::sign_payload_with_aspen;
use crate::pre_commit_mesh::sign_receipt_ed25519;
use crate::pre_commit_remediation::parse_node_violations;
use crate::pre_commit_shadow::LazyShadowWorktree;
use crate::pre_commit_shadow::PRE_COMMIT_SHADOW_DIR_ENV;
use crate::shift_left::DEFAULT_MAX_SCENARIOS;
use crate::shift_left::LintOptions;
use crate::shift_left::SimulationMode;
use crate::shift_left::explain_workflow_plan;
use crate::shift_left::lint_workflow_with_options;
use crate::shift_left::load_workflow_from_nickel_file;
use crate::shift_left::load_workflow_from_nickel_source;
use crate::shift_left::simulate_workflow;
use crate::store::Store;
use crate::workflow_validation::DiagnosticSeverity;
use crate::workflow_validation::validate_workflow;

pub(super) fn compute_step2_workflow_source_digest(
    repo_root: &Path,
    wf_target: &WorkflowTarget,
    git_env: &BTreeMap<String, String>,
) -> Result<Option<String>, String> {
    match wf_target {
        WorkflowTarget::RepoRelative(rel) => {
            if is_tracked_in_index_with_env(repo_root, rel, git_env)? {
                let Some(staged_src) = read_staged_blob_with_env(repo_root, rel, git_env)? else {
                    return Err(format!("staged pre-commit workflow {rel} is not valid UTF-8"));
                };
                let mut hasher = blake3::Hasher::new();
                hasher.update(b"lattice.step2.staged.v2\0");
                hasher.update(rel.as_bytes());
                hasher.update(b"\0");
                hasher.update(staged_src.as_bytes());
                if source_needs_filesystem_context(&staged_src) {
                    let patterns: Vec<String> = INDEX_MATERIALIZE_PATTERNS.iter().map(|p| (*p).to_owned()).collect();
                    let imports_digest = compute_subtree_digest_with_env(repo_root, &patterns, git_env)?;
                    hasher.update(b"\0imports:");
                    hasher.update(imports_digest.as_bytes());
                }
                Ok(Some(hasher.finalize().to_hex().to_string()))
            } else {
                let full = repo_root.join(rel);
                let src =
                    fs::read_to_string(&full).map_err(|error| format!("failed to read {}: {error}", full.display()))?;
                if source_needs_filesystem_context(&src) {
                    Ok(None)
                } else {
                    Ok(Some(blake3::hash(src.as_bytes()).to_hex().to_string()))
                }
            }
        }
        WorkflowTarget::External(abs) => {
            let src = fs::read_to_string(abs).map_err(|error| format!("failed to read {}: {error}", abs.display()))?;
            if source_needs_filesystem_context(&src) {
                Ok(None)
            } else {
                Ok(Some(blake3::hash(src.as_bytes()).to_hex().to_string()))
            }
        }
    }
}

pub(super) fn workflow_source_uses_operation_pack(src: &str) -> bool {
    src.contains("\"operation_pack\"") || src.contains("operation_pack =") || src.contains("operation_pack=")
}

pub(super) fn workflow_contains_operation_pack(workflow: &Workflow) -> bool {
    workflow
        .graph
        .nodes()
        .any(|node| matches!(workflow.node_config(node.id), Some(NodeConfig::OperationPack(_))))
}

pub(super) fn reject_operation_pack_in_pre_commit(rel_path: &str) -> String {
    format!(
        "pre-commit workflow {rel_path} contains operation_pack nodes; staged/tree pre-commit execution refuses mutable operation-pack content (run operation packs through the normal runtime instead)"
    )
}

pub(super) fn load_snapshot_workflow(
    repo_root: &Path,
    snapshot_path: &Path,
    rel_path: &str,
) -> Result<Workflow, String> {
    let staged_source = fs::read_to_string(snapshot_path)
        .map_err(|error| format!("failed to read staged workflow snapshot {}: {error}", snapshot_path.display()))?;
    if workflow_source_uses_operation_pack(&staged_source) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    // Resolve operation-pack paths against the staged snapshot directory, never the mutable
    // working tree, and fail closed if a dynamically constructed operation_pack config appears.
    let operation_pack_root = snapshot_path.parent().unwrap_or(repo_root);
    let workflow =
        crate::shift_left::load_workflow_from_nickel_file_with_operation_pack_root(snapshot_path, operation_pack_root)?;
    if workflow_contains_operation_pack(&workflow) {
        return Err(reject_operation_pack_in_pre_commit(rel_path));
    }
    Ok(workflow)
}

pub(super) fn load_step2_workflow(
    repo_root: &Path,
    wf_target: &WorkflowTarget,
    git_env: &BTreeMap<String, String>,
) -> Result<Workflow, String> {
    let workflow = match wf_target {
        WorkflowTarget::RepoRelative(rel) => {
            // Whenever the workflow is tracked in the git index, ALWAYS load from the staged
            // index so unstaged working-tree edits never silently leak into Step 2 execution.
            if is_tracked_in_index_with_env(repo_root, rel, git_env)? {
                let Some(staged_src) = read_staged_blob_with_env(repo_root, rel, git_env)? else {
                    return Err(format!("staged pre-commit workflow {rel} is not valid UTF-8"));
                };
                if source_needs_filesystem_context(&staged_src) {
                    let snap = materialize_staged_nickel_index_with_env(repo_root, git_env)?;
                    load_snapshot_workflow(repo_root, &snap.path().join(rel), rel)
                } else {
                    load_workflow_from_nickel_source(&staged_src)
                }
            } else {
                load_workflow_from_nickel_file(&repo_root.join(rel))
            }
        }
        WorkflowTarget::External(abs) => load_workflow_from_nickel_file(abs),
    }?;
    if workflow_contains_operation_pack(&workflow) {
        return Err(reject_operation_pack_in_pre_commit(&wf_target.display_path()));
    }
    Ok(workflow)
}

pub(super) fn shell_outputs_exit_zero(workflow: &Workflow, node_id: NodeId, outputs: &HashMap<PortId, Value>) -> bool {
    if !matches!(workflow.node_config(node_id), Some(NodeConfig::Shell { .. })) {
        return true;
    }
    let Some(node) = workflow.graph.node(node_id) else {
        return false;
    };
    let Some(exit_port) = node.output_ports.iter().find(|p| p.label == "exit") else {
        return true;
    };
    matches!(outputs.get(&exit_port.id).map(|v| &v.data), Some(crate::engine::value::ValueData::ExitCode(0)))
}

pub(super) async fn execute_pre_commit_workflow(
    ctx: &PreCommitExecContext<'_>,
    wf_target: &WorkflowTarget,
    staged_files: &[String],
    git_env: &BTreeMap<String, String>,
) -> Result<(PreCommitWorkflowRunReport, bool, bool), String> {
    let PreCommitExecContext {
        repo_root,
        args,
        strict,
        run_sim,
        fix_mode,
        caller_env,
        daemon_cache,
        ..
    } = *ctx;
    let started = Instant::now();
    let rel_display = wf_target.display_path();
    let staged_identity = compute_staged_index_identity_with_env(repo_root, git_env)?;
    let cache_dir = resolve_pre_commit_cache_dir_with_env(repo_root, args.cache_dir.as_deref(), git_env)?;
    let shared_cas =
        resolve_shared_cas_dir_with_env(args.shared_cas.as_deref(), args.no_shared_cas, caller_env).map(|dir| {
            let repo_identity = resolve_repo_identity(repo_root, git_env);
            SharedPreCommitCas::for_repo_and_env(dir, repo_identity, caller_env)
        });
    let replay_hint = format!("lattice pre-commit --no-cache --workflow {}", posix_shell_quote(&rel_display));

    let daemon_key = if daemon_cache.is_some() {
        compute_step2_workflow_source_digest(repo_root, wf_target, git_env)?.map(|source_digest| DaemonWorkflowKey {
            repo_root: repo_root.to_path_buf(),
            workflow_path: rel_display.clone(),
            source_digest,
            strict,
            run_sim,
        })
    } else {
        None
    };

    let cached_wf = if let (Some(cache), Some(key)) = (daemon_cache, daemon_key.as_ref()) {
        cache.write().get_workflow(key)
    } else {
        None
    };

    let (mut workflow, check, daemon_cache_hit) = if let Some(hit) = cached_wf {
        (hit.workflow, hit.check, true)
    } else {
        let wf = match load_step2_workflow(repo_root, wf_target, git_env) {
            Ok(wf) => wf,
            Err(error) => {
                remove_stale_receipt(
                    &cache_dir,
                    shared_cas.as_ref(),
                    &staged_identity.tree_oid,
                    Some(&rel_display),
                    None,
                );
                if let Err(incident_err) = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
                    tree_oid: staged_identity.tree_oid,
                    staged_key: staged_identity.staged_key,
                    workflow_path: rel_display.clone(),
                    workflow_name: "step2-static-load".to_owned(),
                    workflow_revision: String::new(),
                    run_id: 0,
                    failed_nodes: vec![PreCommitFailedNodeJson {
                        node_id: 0,
                        label: format!("step2-load:{rel_display}"),
                        error: error.clone(),
                    }],
                    violations: Vec::new(),
                    raw_logs: None,
                    replay_hint,
                }) {
                    tracing::warn!(error = %incident_err, "failed to persist step2 load failure incident");
                }
                return Err(error);
            }
        };
        let check = evaluate_loaded_workflow(&rel_display, &wf, strict, run_sim);
        if let (Some(cache), Some(key)) = (daemon_cache, daemon_key)
            && check.passed
        {
            cache.write().put_workflow(key, CachedEvaluatedWorkflow {
                workflow: wf.clone(),
                check: check.clone(),
            });
        }
        (wf, check, false)
    };

    if !check.passed {
        let detail = check
            .diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        let msg = format!("pre-commit workflow {rel_display} failed static validation: {detail}");
        let rev_for_cleanup = check.workflow_revision.clone();
        remove_stale_receipt(
            &cache_dir,
            shared_cas.as_ref(),
            &staged_identity.tree_oid,
            Some(&rel_display),
            rev_for_cleanup.as_deref(),
        );
        if let Err(incident_err) = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
            tree_oid: staged_identity.tree_oid,
            staged_key: staged_identity.staged_key,
            workflow_path: rel_display.clone(),
            workflow_name: check.workflow_name.unwrap_or_else(|| workflow.meta.name.clone()),
            workflow_revision: check.workflow_revision.unwrap_or_default(),
            run_id: 0,
            failed_nodes: vec![PreCommitFailedNodeJson {
                node_id: 0,
                label: format!("step2-static:{rel_display}"),
                error: msg.clone(),
            }],
            violations: Vec::new(),
            raw_logs: None,
            replay_hint,
        }) {
            tracing::warn!(error = %incident_err, "failed to persist step2 static failure incident");
        }
        return Err(msg);
    }

    // Compute workflow revision BEFORE injecting dynamic shell env so `verify-receipt` can
    // deterministically compare against the committed workflow blob in `<tree_oid>`.
    let raw_workflow_revision = check.workflow_revision.unwrap_or_default();

    let needs_shadow_worktree = workflow_needs_shadow_worktree(&workflow, args.staged_sandbox, fix_mode);

    let dirty_nodes = inject_pre_commit_shell_context(&mut workflow, &ShellContextInput {
        repo_root,
        staged_key: &staged_identity.staged_key,
        staged_files,
        fix_mode,
        staged_sandbox: args.staged_sandbox,
        caller_env,
        git_env,
    })?;

    fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("failed to create pre-commit cache dir {}: {error}", cache_dir.display()))?;
    let store_path = crate::config::store_path(&cache_dir);
    let store = Store::new(&store_path).map_err(|error| format!("failed to open pre-commit store: {error}"))?;
    let run_id = store.next_run_id().map_err(|error| format!("failed to allocate pre-commit run id: {error}"))?;

    let mut local_roots = BTreeMap::new();
    local_roots.insert("repo".to_owned(), repo_root.to_path_buf());
    let authority_provider =
        LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(&workflow, run_id, local_roots.clone())?;
    let authority = authority_provider
        .load(run_id, Some(store.clone()))
        .map_err(|error| format!("failed to load pre-commit local authority: {error}"))?;

    let workflow_catalog = std::sync::Arc::new(
        crate::engine::WorkflowCatalogRepository::from_repository(&store)
            .map_err(|error| format!("failed to load workflow catalog: {error}"))?,
    );
    let abs_cache_dir = if cache_dir.is_absolute() {
        cache_dir.clone()
    } else {
        fs::canonicalize(&cache_dir).unwrap_or_else(|_| cache_dir.clone())
    };
    let op_pack_app_config = crate::config::AppConfig {
        data_dir: abs_cache_dir,
        ..crate::config::AppConfig::default()
    };
    let subworkflow_shell = crate::engine::RepositorySubworkflowRunnerShell::product(workflow_catalog)
        .with_local_effect_authority(store.clone(), local_roots)
        .with_required_shell_success()
        .with_operation_pack_app_config(op_pack_app_config.clone())
        .with_operation_pack_store(store.clone());

    let slots = args.jobs.max(1);
    let frontier_policy = lattice_core::scheduling::CapacityPolicy {
        total_slots: slots,
        lane_slots: crate::engine::frontier::uniform_lane_limits(slots),
    };
    // Side-effecting `--fix` passes must NEVER read from or write to the content-addressed cache.
    let disable_cache = args.no_cache || fix_mode;

    // Prepare a LAZY on-demand staged-index shadow worktree guard whenever any node runs in
    // shadow mode (global `--staged-sandbox` when `!fix_mode`, or explicit per-node
    // `LATTICE_STAGED_WORKTREE=1` in both `--fix` and verify passes).
    // ZERO disk I/O or git commands happen unless a shadow-isolated shell node actually misses
    // cache and is about to spawn! Scoped so `executor` drops before `lazy_shadow`.
    let (outcome, failed_shell_outputs) = {
        let lazy_shadow = if needs_shadow_worktree {
            Some(Arc::new(LazyShadowWorktree::new(
                repo_root.to_path_buf(),
                staged_identity.tree_oid.clone(),
                git_env.clone(),
            )))
        } else {
            None
        };
        let mut executor = Executor::new()
            .with_frontier_policy(frontier_policy)
            .map_err(|error| format!("invalid pre-commit frontier policy: {error:?}"))?
            .with_required_shell_success()
            .with_subworkflow_runner_shell(Box::new(subworkflow_shell))
            .with_operation_pack_app_config(op_pack_app_config)
            .with_operation_pack_store(store.clone())
            .with_in_process_shell_hook(Arc::new(execute_builtin_pre_commit_in_process));

        // When executing inside `lattice-guardd`, scrub caller-passthrough and git/Mantle/Lattice
        // env keys from the daemon's ambient environment whenever absent from the node's own env map.
        if daemon_cache.is_some() {
            executor = executor.with_shell_env_remove(daemon_scrub_env_keys());
        }

        if let Some(lazy) = lazy_shadow.clone() {
            let shadow_repo_root = repo_root.to_path_buf();
            let staged_sandbox = args.staged_sandbox;
            executor = executor
                .with_exclusive_shell_predicate(Arc::new(move |env| {
                    node_uses_shadow_worktree(env, staged_sandbox, fix_mode)
                }))
                .with_pre_spawn_shell_hook(Arc::new(move |cwd, env| {
                    if !node_uses_shadow_worktree(env, staged_sandbox, fix_mode) {
                        return Ok(None);
                    }
                    let paths = lazy.ensure_synced_and_clean()?;
                    let rebased_cwd =
                        StagedShadowWorktree::rebase_node_cwd_onto(&paths.shadow_dir, &shadow_repo_root, cwd);
                    let mut updated_env = env.clone();
                    updated_env.insert(PRE_COMMIT_SHADOW_DIR_ENV.to_owned(), paths.shadow_dir.display().to_string());
                    updated_env.insert("GIT_DIR".to_owned(), paths.git_dir.display().to_string());
                    updated_env.insert("GIT_INDEX_FILE".to_owned(), paths.git_index_file.display().to_string());
                    updated_env.insert("GIT_WORK_TREE".to_owned(), paths.shadow_dir.display().to_string());
                    Ok(Some(ShellSpawnContext {
                        cwd: Some(rebased_cwd),
                        env: updated_env,
                    }))
                }));
        }

        let cache = if disable_cache {
            HashMap::new()
        } else {
            if let Some(cas) = shared_cas.clone() {
                let wf_rev = raw_workflow_revision.clone();
                executor =
                    executor.with_cache_fallback(Arc::new(move |input_hash| cas.get_node_outputs(&wf_rev, input_hash)));
            }
            store.load_all_cache(MAX_PRE_COMMIT_CACHE_ENTRIES).unwrap_or_default()
        };

        let outcome = executor.run_authorized_until_approval(&workflow, &cache, &authority).await;
        let failed_shell_outputs = executor.take_failed_shell_outputs();
        (outcome, failed_shell_outputs)
    };

    let mut nodes_completed = 0usize;
    let mut nodes_skipped = 0usize;
    let mut nodes_failed = 0usize;
    let mut cache_hits = 0usize;
    let result_cap = outcome.results.len();
    let mut passed_nodes = Vec::with_capacity(result_cap);
    let mut skipped_nodes = Vec::with_capacity(result_cap);
    let mut failed_nodes = Vec::with_capacity(result_cap);
    let mut executed_node_dirty = false;
    let mut executed_scope_paths: BTreeSet<String> = BTreeSet::new();

    for step in &outcome.results {
        let label = workflow
            .graph
            .node(step.node_id)
            .map(|n| n.label.clone())
            .unwrap_or_else(|| format!("node-{}", step.node_id.0));
        match &step.status {
            NodeStatus::Completed { outputs, cached, .. } => {
                nodes_completed += 1;
                passed_nodes.push(label);
                if let Some(NodeConfig::Shell { env, .. }) = workflow.node_config(step.node_id)
                    && let Some(scope) = env.get(PRE_COMMIT_CACHE_SCOPE_ENV)
                {
                    for path in split_scope_paths(scope) {
                        executed_scope_paths.insert(path);
                    }
                }
                let node_is_dirty = dirty_nodes.contains(&step.node_id);
                if node_is_dirty {
                    executed_node_dirty = true;
                }
                if *cached {
                    cache_hits += 1;
                } else if !disable_cache && !node_is_dirty {
                    if let Err(error) = store.put_cache(&step.input_hash, outputs) {
                        tracing::warn!(node_id = step.node_id.0, %error, "failed to persist pre-commit step cache");
                    }
                    if let Some(cas) = &shared_cas
                        && shell_outputs_exit_zero(&workflow, step.node_id, outputs)
                        && let Err(error) = cas.put_node_outputs(&raw_workflow_revision, &step.input_hash, outputs)
                    {
                        tracing::warn!(node_id = step.node_id.0, %error, "failed to persist shared CAS node outputs");
                    }
                }
            }
            NodeStatus::Skipped => {
                nodes_skipped += 1;
                skipped_nodes.push(label);
            }
            NodeStatus::Failed { error, .. } => {
                nodes_failed += 1;
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: step.node_id.0,
                    label,
                    error: error.clone(),
                });
            }
            NodeStatus::Pending | NodeStatus::Running => {
                nodes_failed += 1;
                failed_nodes.push(PreCommitFailedNodeJson {
                    node_id: step.node_id.0,
                    label,
                    error: "node did not reach terminal state".to_owned(),
                });
            }
        }
    }

    let expected_nodes = workflow.graph.node_count();
    let all_nodes_accounted = expected_nodes == 0 || (outcome.results.len() == expected_nodes && nodes_completed > 0);
    if !all_nodes_accounted && failed_nodes.is_empty() {
        nodes_failed += 1;
        failed_nodes.push(PreCommitFailedNodeJson {
            node_id: 0,
            label: workflow.meta.name.clone(),
            error: format!(
                "workflow execution did not evaluate all graph nodes (evaluated {} of {}, completed {})",
                outcome.results.len(),
                expected_nodes,
                nodes_completed
            ),
        });
    }

    let succeeded = nodes_failed == 0 && outcome.suspension.is_none() && all_nodes_accounted;

    // In `--fix` mode, detect whether any fixer re-staged files (changing the index tree OID).
    // Never write a passing receipt for stale `T_old`; let the caller re-run cleanly on `T_new`.
    let restaged_during_fix = if fix_mode {
        let post_identity = compute_staged_index_identity_with_env(repo_root, git_env)?;
        post_identity.tree_oid != staged_identity.tree_oid
    } else {
        false
    };

    let now_secs = current_epoch_secs();
    let mut receipt_path_str = None;
    let mut incident_path_str = None;
    let mut mneme_bundle_path_str = None;

    if restaged_during_fix {
        remove_stale_receipt(
            &cache_dir,
            shared_cas.as_ref(),
            &staged_identity.tree_oid,
            Some(&rel_display),
            Some(&raw_workflow_revision),
        );
    } else if succeeded {
        let post_fix_dirty = if fix_mode {
            let staged_dirty = check_worktree_dirty_for_paths(repo_root, staged_files, false, git_env)?.is_some();
            let scope_dirty = if !staged_dirty && !executed_scope_paths.is_empty() {
                let scope_vec: Vec<String> = executed_scope_paths.into_iter().collect();
                check_worktree_dirty_for_paths(repo_root, &scope_vec, true, git_env)?.is_some()
            } else {
                false
            };
            staged_dirty || scope_dirty
        } else {
            false
        };
        let worktree_clean = !executed_node_dirty && !post_fix_dirty;
        let receipt_path = cache_dir.join("receipts").join(format!("{}.json", staged_identity.tree_oid));
        let tree_oid = staged_identity.tree_oid;
        let require_receipt_signing = caller_env.get("LATTICE_SIGN_RECEIPTS").is_some_and(|v| env_str_truthy(v));
        let want_aspen_sign = caller_env.get("LATTICE_ASPEN_SIGN").is_some_and(|v| env_str_truthy(v));
        let proof_blake3 = compute_proof_attest_blake3(&tree_oid, &rel_display, &raw_workflow_revision, &passed_nodes);

        // ONLY sign receipts when ALL strictness & cleanliness invariants hold (`succeeded && strict
        // && run_sim && worktree_clean`), binding `timestamp_epoch_secs == signed_at_epoch_secs` and
        // separating native Ed25519 signing from optional Aspen co-signing.
        let (
            signature_alg,
            signer_pubkey_hex,
            ed25519_signature_hex,
            bao_root_blake3,
            signed_at_epoch_secs,
            aspen_signed_path,
        ) = if strict && run_sim && worktree_clean {
            let receipt_sig_input = SignedReceiptInput {
                tree_oid: &tree_oid,
                workflow_path: &rel_display,
                workflow_revision: &raw_workflow_revision,
                succeeded: true,
                strict,
                run_sim,
                worktree_clean,
                passed_nodes: &passed_nodes,
                skipped_nodes: &skipped_nodes,
                timestamp_epoch_secs: now_secs,
                proof_blake3: &proof_blake3,
                signed_at_epoch_secs: now_secs,
            };
            match sign_receipt_ed25519(&receipt_sig_input, None, Some(caller_env)) {
                Ok((sig, payload_bytes)) => {
                    let aspen_path = if want_aspen_sign {
                        let aspen_opts = AspenOptions::from_cli_and_env(None, None, None, None, Some(caller_env));
                        sign_payload_with_aspen(
                            &payload_bytes,
                            &sig.bao_root_blake3,
                            &cache_dir.join("aspen-receipts"),
                            &aspen_opts,
                            Some(caller_env),
                        )
                        .map_err(|error| format!("failed to Aspen co-sign pre-commit receipt: {error}"))?
                    } else {
                        None
                    };
                    (
                        Some(sig.signature_alg),
                        Some(sig.signer_pubkey_hex),
                        Some(sig.ed25519_signature_hex),
                        Some(sig.bao_root_blake3),
                        Some(sig.signed_at_epoch_secs),
                        aspen_path,
                    )
                }
                Err(error) => {
                    if require_receipt_signing || want_aspen_sign || is_key_security_error(&error) {
                        return Err(format!("failed to Ed25519-sign pre-commit receipt: {error}"));
                    }
                    eprintln!("lattice pre-commit: warning: skipping best-effort receipt signing: {error}");
                    (None, None, None, None, None, None)
                }
            }
        } else {
            (None, None, None, None, None, None)
        };
        let receipt = PreCommitReceipt {
            schema: PRE_COMMIT_RECEIPT_SCHEMA.to_owned(),
            tree_oid: tree_oid.clone(),
            workflow_path: rel_display.clone(),
            workflow_revision: raw_workflow_revision.clone(),
            succeeded: true,
            strict,
            run_sim,
            worktree_clean,
            passed_nodes,
            skipped_nodes,
            timestamp_epoch_secs: now_secs,
            signature_alg,
            signer_pubkey_hex,
            ed25519_signature_hex,
            bao_root_blake3,
            signed_at_epoch_secs,
            aspen_signed_path,
        };
        write_json_atomic(&receipt_path, &receipt)?;
        if strict
            && run_sim
            && worktree_clean
            && let Some(cas) = &shared_cas
            && let Err(error) = cas.put_keyed_receipt(&tree_oid, &rel_display, &raw_workflow_revision, &receipt)
        {
            tracing::warn!(workflow = %rel_display, %error, "failed to persist shared CAS pre-commit receipt");
        }
        receipt_path_str = Some(receipt_path.display().to_string());
    } else {
        remove_stale_receipt(
            &cache_dir,
            shared_cas.as_ref(),
            &staged_identity.tree_oid,
            Some(&rel_display),
            Some(&raw_workflow_revision),
        );
        let mut parsed_violations = Vec::new();
        let mut combined_logs = String::new();
        for failed in &failed_nodes {
            let (stdout, stderr) = failed_shell_outputs
                .get(&NodeId(failed.node_id))
                .map(|(out, err)| (out.as_str(), err.as_str()))
                .unwrap_or(("", ""));
            if !stdout.is_empty() || !stderr.is_empty() {
                push_line(&mut combined_logs, format!("=== node {} ({}) ===", failed.node_id, failed.label));
                if !stdout.is_empty() {
                    push_line(&mut combined_logs, format!("--- stdout ---\n{stdout}"));
                }
                if !stderr.is_empty() {
                    push_line(&mut combined_logs, format!("--- stderr ---\n{stderr}"));
                }
            }
            parsed_violations.extend(parse_node_violations(
                &failed.label,
                stdout,
                stderr,
                &failed.error,
                scrub_secret_markers,
            ));
        }
        let (incident_path, bundle_path) = write_failure_incident(&cache_dir, caller_env, FailureIncidentInput {
            tree_oid: staged_identity.tree_oid,
            staged_key: staged_identity.staged_key,
            workflow_path: rel_display.clone(),
            workflow_name: workflow.meta.name.clone(),
            workflow_revision: raw_workflow_revision,
            run_id: run_id.0,
            failed_nodes: failed_nodes.clone(),
            violations: parsed_violations,
            raw_logs: (!combined_logs.is_empty()).then_some(combined_logs),
            replay_hint,
        })?;
        incident_path_str = Some(incident_path.display().to_string());
        mneme_bundle_path_str = bundle_path;
    }

    Ok((
        PreCommitWorkflowRunReport {
            path: rel_display,
            workflow_name: workflow.meta.name.clone(),
            run_id: run_id.0,
            succeeded,
            nodes_completed,
            nodes_skipped,
            nodes_failed,
            cache_hits,
            elapsed_ms: elapsed_millis(started),
            failed_nodes,
            receipt_path: receipt_path_str,
            incident_path: incident_path_str,
            mneme_bundle_path: mneme_bundle_path_str,
        },
        restaged_during_fix,
        daemon_cache_hit,
    ))
}

pub(super) fn evaluate_loaded_workflow(
    rel_path: &str,
    workflow: &crate::engine::workflow::Workflow,
    strict: bool,
    run_sim: bool,
) -> PreCommitFileReport {
    let validation_diags = validate_workflow(workflow);
    let lint_report = lint_workflow_with_options(workflow, LintOptions { strict });
    let revision = workflow_revision(workflow).ok().map(|rev| rev.content_hash.as_str().to_owned());

    let mut diagnostics = Vec::new();
    let mut fatal_count = 0usize;
    let mut warning_count = 0usize;
    let mut seen_keys: BTreeSet<(String, String)> = BTreeSet::new();

    let mut push_diag = |severity: DiagnosticSeverity, code: String, message: String| {
        if !seen_keys.insert((code.clone(), message.clone())) {
            return;
        }
        let sev = match severity {
            DiagnosticSeverity::Fatal => {
                fatal_count += 1;
                "fatal"
            }
            DiagnosticSeverity::Warning => {
                warning_count += 1;
                "warning"
            }
        };
        diagnostics.push(PreCommitDiagnosticJson {
            severity: sev.to_owned(),
            code,
            message,
        });
    };

    for diag in &validation_diags {
        push_diag(diag.severity, format!("{:?}", diag.code), diag.message.clone());
    }
    for diag in &lint_report.diagnostics {
        push_diag(diag.severity, format!("{:?}", diag.code), diag.message.clone());
    }

    let mut sim_scenarios_run = None;
    let mut sim_deadlocked_scenarios = None;
    let mut plan_waves = None;

    if run_sim {
        let plan = explain_workflow_plan(workflow);
        plan_waves = Some(plan.waves.len());
        if plan.has_cycle {
            push_diag(
                DiagnosticSeverity::Fatal,
                "PlanCycle".to_owned(),
                "workflow execution plan detected a dependency cycle".to_owned(),
            );
        }

        let sim = simulate_workflow(workflow, SimulationMode::AllBranches {
            max_scenarios: DEFAULT_MAX_SCENARIOS,
        });
        sim_scenarios_run = Some(sim.scenarios_run);
        sim_deadlocked_scenarios = Some(sim.deadlocked_scenarios);
        if sim.deadlocked_scenarios > 0 {
            let deadlocked_nodes: BTreeSet<String> =
                sim.scenarios.iter().flat_map(|scenario| scenario.deadlocked_nodes.iter().cloned()).collect();
            let node_summary = if deadlocked_nodes.is_empty() {
                "unknown".to_owned()
            } else {
                deadlocked_nodes.into_iter().collect::<Vec<_>>().join(", ")
            };
            push_diag(
                DiagnosticSeverity::Fatal,
                "SimDeadlock".to_owned(),
                format!(
                    "exhaustive branch simulation found {} deadlocked scenario(s) out of {} (deadlocked nodes: {node_summary})",
                    sim.deadlocked_scenarios, sim.scenarios_run
                ),
            );
        }
    }

    let passed = fatal_count == 0 && lint_report.passed;
    PreCommitFileReport {
        rel_path: rel_path.to_owned(),
        workflow_name: Some(lint_report.workflow_name),
        workflow_revision: revision,
        passed,
        fatal_count,
        warning_count,
        error: None,
        diagnostics,
        sim_scenarios_run,
        sim_deadlocked_scenarios,
        plan_waves,
    }
}
