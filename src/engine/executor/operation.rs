//! Blocking-threadpool dispatch for `NodeConfig::Operation` nodes.
//!
//! Operation adapters execute bounded child processes synchronously; offloading them onto
//! `tokio::task::spawn_blocking` prevents starving sibling ready-frontier futures scheduled on
//! the same Tokio task while preserving exact authority binding, outcome durability, secret
//! scrubbing, and cancellation propagation.

pub(super) type OperationDispatchOutcome =
    Result<(Result<crate::agent_node::ProcessOutput, crate::agent_node::ProcessError>, Vec<String>), String>;

enum OperationPackExecutionOutcome {
    Completed(serde_json::Value),
    DeterministicFailure(String),
    UnknownOutcome(String),
    Cancelled(String),
}

struct AdmittedPackNode {
    admitted: crate::operation_pack::AdmittedPack,
    ca_store: Option<crate::operation_pack::ca_plane::LatticeCaBaoStore>,
}

impl super::Executor {
    pub(super) async fn dispatch_exact_operation(
        &self,
        dispatch: &crate::engine::effect::dispatch::Shell,
        binding: crate::engine::effect::authority::IntentBinding,
        request: crate::operation::runtime::AuthorizedProcessRequest,
    ) -> OperationDispatchOutcome {
        let authorized = dispatch.authorize(binding).map_err(super::dispatch_error)?;
        let attempt = authorized.clone();
        let local_process = self.local_process.clone();
        let cancellation = std::sync::Arc::clone(&self.cancellation);
        match tokio::task::spawn_blocking(move || {
            let outcome = crate::engine::effect::runtime::operation::execute_authorized_process(
                &attempt,
                &request,
                &local_process,
                Some(cancellation.as_ref()),
            );
            (outcome, request.secret_values)
        })
        .await
        {
            Ok((Ok(output), secret_values)) => {
                dispatch.persist_observed_or_unknown(&authorized, true).map_err(super::dispatch_error)?;
                Ok((output, secret_values))
            }
            Ok((Err(error), _)) => {
                dispatch.persist_observed_or_unknown(&authorized, false).map_err(super::dispatch_error)?;
                Err(super::dispatch_error(error))
            }
            Err(_) => {
                if let Err(persist_error) = dispatch.record_unknown_after_dispatch(&authorized) {
                    tracing::error!(?persist_error, "operation unknown-outcome persistence failed");
                }
                Err(super::PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())
            }
        }
    }

    pub(super) async fn dispatch_product_operation(
        &self,
        session: &std::sync::Arc<parking_lot::Mutex<crate::engine::effect::execution::Session>>,
        node_id: crate::engine::workflow::NodeId,
        payload: &str,
        request: crate::operation::runtime::AuthorizedProcessRequest,
    ) -> OperationDispatchOutcome {
        let (binding, dispatch) = {
            let mut session = session.lock();
            let binding = session.bind_effect(node_id, payload).map_err(super::choregraph_execution_error)?;
            (binding, session.dispatch_handle())
        };
        let local_process = self.local_process.clone();
        let cancellation = std::sync::Arc::clone(&self.cancellation);
        match tokio::task::spawn_blocking(move || {
            let http_client = crate::http::NativeHttpClient;
            let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                dispatch.as_ref(),
                &http_client,
                &local_process,
                cancellation.as_ref(),
            );
            let outcome = dispatch.dispatch(&runtime, binding, &request).map_err(super::dispatch_error);
            (outcome, request.secret_values)
        })
        .await
        {
            Ok((Ok(output), secret_values)) => Ok((output, secret_values)),
            Ok((Err(error), _)) => Err(error),
            Err(_) => Err(super::PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned()),
        }
    }

    pub(super) async fn dispatch_operation_pack(
        &self,
        effect: super::EffectExecution<'_>,
        node_id: crate::engine::workflow::NodeId,
        pack_config: &crate::operation_pack::OperationPackNodeConfig,
        resolved: crate::operation_pack::node::ResolvedPackInputs,
    ) -> Result<serde_json::Value, String> {
        let app_config = self
            .operation_pack_app_config
            .clone()
            .ok_or_else(|| "operation pack execution requires configured app data directory".to_string())?;
        if pack_config.timeout_secs == Some(0) {
            return Err("operation pack timeout_secs must be greater than zero when set".to_string());
        }
        let payload = operation_pack_payload_identity(pack_config, &resolved);
        validate_operation_pack_effect_preconditions(&effect, &payload)?;
        let admit_config = pack_config.clone();
        let admit_resolved = resolved.clone();
        let admitted_node =
            tokio::task::spawn_blocking(move || admit_and_verify_pack_node(&admit_config, &admit_resolved))
                .await
                .map_err(|_| super::PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())??;
        match effect {
            super::EffectExecution::Exact { binding, dispatch } => {
                let authorized = dispatch.authorize(binding.clone()).map_err(super::dispatch_error)?;
                let result = self
                    .spawn_admitted_operation_pack(app_config, admitted_node, pack_config, resolved, &authorized)
                    .await;
                self.finish_operation_pack_dispatch(dispatch, &authorized, result)
            }
            super::EffectExecution::Product(session) => {
                let (binding, dispatch) = {
                    let mut session = session.lock();
                    let binding = session.bind_effect(node_id, &payload).map_err(super::choregraph_execution_error)?;
                    (binding, session.dispatch_handle())
                };
                let authorized = dispatch.authorize(binding).map_err(super::dispatch_error)?;
                let result = self
                    .spawn_admitted_operation_pack(app_config, admitted_node, pack_config, resolved, &authorized)
                    .await;
                self.finish_operation_pack_dispatch(dispatch.as_ref(), &authorized, result)
            }
            super::EffectExecution::Compatibility => {
                Err("operation pack execution requires product authority".to_string())
            }
        }
    }

    async fn spawn_admitted_operation_pack(
        &self,
        app_config: crate::config::AppConfig,
        admitted_node: AdmittedPackNode,
        pack_config: &crate::operation_pack::OperationPackNodeConfig,
        resolved: crate::operation_pack::node::ResolvedPackInputs,
        authorized: &crate::engine::effect::dispatch::AuthorizedAttempt,
    ) -> Result<OperationPackExecutionOutcome, tokio::task::JoinError> {
        let attempt_key = (pack_config.side_effect == crate::operation::model::SideEffectClass::ReadOnly)
            .then(|| authorized.attempt.identity.as_str().to_string());
        let store = self.operation_pack_store.clone();
        let pack_config = pack_config.clone();
        let cancellation = std::sync::Arc::clone(&self.cancellation);
        tokio::task::spawn_blocking(move || {
            execute_admitted_operation_pack(
                &app_config,
                store.as_ref(),
                &admitted_node,
                &pack_config,
                &resolved,
                cancellation.as_ref(),
                attempt_key.as_deref(),
            )
        })
        .await
    }

    fn finish_operation_pack_dispatch(
        &self,
        dispatch: &crate::engine::effect::dispatch::Shell,
        authorized: &crate::engine::effect::dispatch::AuthorizedAttempt,
        result: Result<OperationPackExecutionOutcome, tokio::task::JoinError>,
    ) -> Result<serde_json::Value, String> {
        match result {
            Ok(OperationPackExecutionOutcome::Completed(output)) => {
                dispatch.persist_observed_or_unknown(authorized, true).map_err(super::dispatch_error)?;
                Ok(output)
            }
            Ok(OperationPackExecutionOutcome::DeterministicFailure(error)) => {
                dispatch.persist_observed_or_unknown(authorized, false).map_err(super::dispatch_error)?;
                Err(error)
            }
            Ok(OperationPackExecutionOutcome::UnknownOutcome(error)) => {
                if let Err(persist_error) = dispatch.record_unknown_after_dispatch(authorized) {
                    tracing::error!(?persist_error, "operation pack unknown-outcome persistence failed");
                }
                Err(error)
            }
            Ok(OperationPackExecutionOutcome::Cancelled(error)) => {
                self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                if let Err(persist_error) = dispatch.record_unknown_after_dispatch(authorized) {
                    tracing::error!(?persist_error, "operation pack cancelled unknown-outcome persistence failed");
                }
                Err(error)
            }
            Err(_) => {
                if let Err(persist_error) = dispatch.record_unknown_after_dispatch(authorized) {
                    tracing::error!(?persist_error, "operation pack unknown-outcome persistence failed");
                }
                Err(super::PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())
            }
        }
    }
}

fn validate_operation_pack_effect_preconditions(
    effect: &super::EffectExecution<'_>,
    payload: &str,
) -> Result<(), String> {
    match effect {
        super::EffectExecution::Exact { binding, .. } => {
            if !super::authorized_request_matches_payload(binding, payload) {
                return Err(super::AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_owned());
            }
            Ok(())
        }
        super::EffectExecution::Product(_) => Ok(()),
        super::EffectExecution::Compatibility => Err("operation pack execution requires product authority".to_string()),
    }
}

fn operation_pack_payload_identity(
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    resolved: &crate::operation_pack::node::ResolvedPackInputs,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.operation-pack-node-payload.v2");
    for field in [
        pack_config.pack_path.as_str(),
        pack_config.lock_path.as_str(),
        pack_config.instances_path.as_str(),
        pack_config.instance_id.as_str(),
        pack_config.method.as_str(),
        resolved.arguments_json.as_str(),
    ] {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update(&[u8::from(
        pack_config.side_effect == crate::operation::model::SideEffectClass::Mutation,
    )]);
    match resolved.mutation_approval_digest.as_deref() {
        Some(digest) => {
            hasher.update(&[1u8]);
            hasher.update(&(digest.len() as u64).to_le_bytes());
            hasher.update(digest.as_bytes());
        }
        None => {
            hasher.update(&[0u8]);
        }
    }
    hasher.update(&pack_config.sequence.to_le_bytes());
    let mut sorted_licenses = pack_config.allow_licenses.clone();
    sorted_licenses.sort();
    hasher.update(&(sorted_licenses.len() as u64).to_le_bytes());
    for license in &sorted_licenses {
        hasher.update(&(license.len() as u64).to_le_bytes());
        hasher.update(license.as_bytes());
    }
    match pack_config.timeout_secs {
        Some(timeout_secs) => {
            hasher.update(&[1u8]);
            hasher.update(&timeout_secs.to_le_bytes());
        }
        None => {
            hasher.update(&[0u8]);
        }
    }
    match pack_config.ca_store_path.as_deref() {
        Some(ca_store_path) => {
            hasher.update(&[1u8]);
            hasher.update(&(ca_store_path.len() as u64).to_le_bytes());
            hasher.update(ca_store_path.as_bytes());
        }
        None => {
            hasher.update(&[0u8]);
        }
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn admit_and_verify_pack_node(
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    resolved: &crate::operation_pack::node::ResolvedPackInputs,
) -> Result<AdmittedPackNode, String> {
    crate::operation::runtime::validate_observed_directory_no_symlinks(&pack_config.pack_path)
        .map_err(str::to_string)?;
    crate::operation_pack::node::validate_observed_file_no_symlinks(&pack_config.lock_path).map_err(str::to_string)?;
    crate::operation_pack::node::validate_observed_file_no_symlinks(&pack_config.instances_path)
        .map_err(str::to_string)?;
    if let Some(ca_store_path) = pack_config.ca_store_path.as_deref() {
        crate::operation::runtime::validate_observed_directory_no_symlinks(ca_store_path).map_err(str::to_string)?;
    }
    if !pack_config.confirm_trust_local {
        return Err("operation pack node requires explicit confirm_trust_local = true".to_string());
    }
    let pack_root = std::path::Path::new(&pack_config.pack_path);
    let lock_path = std::path::Path::new(&pack_config.lock_path);
    let candidate = crate::operation_pack::shell::load(pack_root).map_err(|error| error.to_string())?;
    let lock = crate::operation_pack::shell::load_lock(lock_path).map_err(|error| error.to_string())?;
    let facts = crate::operation_pack::AdmissionFacts {
        trusted_pack_identity: candidate.pack_identity.clone(),
        platform: crate::operation_pack::shell::platform_label(),
        dependency_identities: std::collections::BTreeMap::new(),
        allowed_licenses: pack_config.allow_licenses.clone(),
        allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
        evidence: std::collections::BTreeMap::new(),
    };
    let admitted = crate::operation_pack::admit(&candidate, &lock, &facts).map_err(|error| error.to_string())?;
    let catalog_side_effect =
        crate::operation_pack::shell::execution::preview_method_side_effect(pack_root, &admitted, &pack_config.method)
            .map_err(|error| error.to_string())?;
    if catalog_side_effect != pack_config.side_effect {
        return Err(format!(
            "operation pack node declared side_effect {:?} does not match admitted catalog side_effect {:?}",
            pack_config.side_effect, catalog_side_effect
        ));
    }
    match catalog_side_effect {
        crate::operation::model::SideEffectClass::ReadOnly => {
            if !pack_config.confirm_read_only {
                return Err("read-only operation pack node requires confirm_read_only = true".to_string());
            }
            if resolved.mutation_approval_digest.is_some() {
                return Err("read-only operation pack node does not accept a mutation approval digest".to_string());
            }
        }
        crate::operation::model::SideEffectClass::Mutation => {
            if pack_config.confirm_read_only {
                return Err("mutating operation pack node must not set confirm_read_only = true".to_string());
            }
            if resolved.mutation_approval_digest.is_none() {
                return Err("mutating operation pack node requires an explicit mutation approval digest".to_string());
            }
        }
    }
    // Verify CA-plane store and input references strictly BEFORE effect authorization so pre-dispatch
    // CA failures never burn authorizations or persist ObservedFailure (LAT-BAO-H3).
    let ca_store = verify_ca_plane_inputs(pack_config, &resolved.arguments_json)?;
    Ok(AdmittedPackNode { admitted, ca_store })
}

fn verify_ca_plane_inputs(
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    arguments_json: &str,
) -> Result<Option<crate::operation_pack::ca_plane::LatticeCaBaoStore>, String> {
    let Some(store_path) = pack_config.ca_store_path.as_deref() else {
        return Ok(None);
    };
    let ca_store = crate::operation_pack::ca_plane::LatticeCaBaoStore::open_existing(store_path)
        .map_err(|error| format!("operation pack ca_store_path failed verification: {error}"))?;
    let args_value: serde_json::Value = serde_json::from_str(arguments_json)
        .map_err(|error| format!("operation pack resolved arguments are not valid JSON: {error}"))?;
    let _ = crate::operation_pack::ca_plane::verify_json_ca_refs(&ca_store, &args_value)
        .map_err(|error| format!("operation pack input CA verification failed before dispatch: {error}"))?;
    Ok(Some(ca_store))
}

fn verify_ca_plane_output(
    ca_store: Option<&crate::operation_pack::ca_plane::LatticeCaBaoStore>,
    output: &serde_json::Value,
) -> Result<(), String> {
    let Some(store) = ca_store else {
        return Ok(());
    };
    let _ = crate::operation_pack::ca_plane::verify_json_ca_refs(store, output)
        .map_err(|error| format!("operation pack output CA verification failed: {error}"))?;
    Ok(())
}

fn classify_operation_pack_outcome(
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    ca_store: Option<&crate::operation_pack::ca_plane::LatticeCaBaoStore>,
    outcome: crate::operation_pack::shell::execution::ExecutionOutcome,
) -> OperationPackExecutionOutcome {
    let detail = outcome.diagnostic.as_deref().unwrap_or("no diagnostic");
    let formatted_error = format!(
        "operation pack '{}' method '{}' did not complete (status={:?}, state={:?}, diagnostic={detail})",
        pack_config.instance_id, pack_config.method, outcome.report.status, outcome.report.operation_state
    );
    match outcome.report.status {
        crate::operation_pack::shell::execution::Status::Completed => match outcome.output {
            Some(value) => match verify_ca_plane_output(ca_store, &value) {
                Ok(()) => OperationPackExecutionOutcome::Completed(value),
                // LAT2-H2 / LAT-BAO-H3: primary dispatch already completed; any post-dispatch CA
                // output verification failure must record UnknownAfterDispatch for BOTH ReadOnly
                // and Mutation nodes (never ObservedFailure).
                Err(error) => OperationPackExecutionOutcome::UnknownOutcome(error),
            },
            None => OperationPackExecutionOutcome::UnknownOutcome(
                "operation pack completed without producing structured JSON output".to_string(),
            ),
        },
        crate::operation_pack::shell::execution::Status::Unknown => {
            if outcome.cancelled {
                OperationPackExecutionOutcome::Cancelled(formatted_error)
            } else {
                OperationPackExecutionOutcome::UnknownOutcome(formatted_error)
            }
        }
        crate::operation_pack::shell::execution::Status::Failed => {
            if outcome.cancelled {
                OperationPackExecutionOutcome::Cancelled(formatted_error)
            } else if outcome.report.operation_state == crate::operation::RunState::Completed {
                // Primary operation already completed before a post-dispatch analyzer or publication
                // gate failed/timed out; record UnknownAfterDispatch instead of ObservedFailure.
                OperationPackExecutionOutcome::UnknownOutcome(formatted_error)
            } else {
                OperationPackExecutionOutcome::DeterministicFailure(formatted_error)
            }
        }
    }
}

fn execute_admitted_operation_pack(
    app_config: &crate::config::AppConfig,
    store: Option<&crate::store::Store>,
    admitted_node: &AdmittedPackNode,
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    resolved: &crate::operation_pack::node::ResolvedPackInputs,
    cancellation: &std::sync::atomic::AtomicBool,
    execution_attempt_key: Option<&str>,
) -> OperationPackExecutionOutcome {
    let pack_root = std::path::Path::new(&pack_config.pack_path);
    let instances_path = std::path::Path::new(&pack_config.instances_path);
    let outcome = match crate::operation_pack::shell::execution::execute_with_store(
        crate::operation_pack::shell::execution::Request {
            app_config,
            pack_root,
            admitted: &admitted_node.admitted,
            instances_path,
            instance_id: &pack_config.instance_id,
            method: &pack_config.method,
            arguments_json: &resolved.arguments_json,
            sequence: pack_config.sequence,
            prohibited_fragments: &resolved.prohibited_fragments,
            cancellation: Some(cancellation),
            mutation_approval_digest: resolved.mutation_approval_digest.as_deref(),
            timeout_secs_override: pack_config.timeout_secs,
            execution_attempt_key,
        },
        store,
    ) {
        Ok(outcome) => outcome,
        Err(error) if error.is_post_dispatch() => {
            return OperationPackExecutionOutcome::UnknownOutcome(error.to_string());
        }
        Err(error) => return OperationPackExecutionOutcome::DeterministicFailure(error.to_string()),
    };
    classify_operation_pack_outcome(pack_config, admitted_node.ca_store.as_ref(), outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pack_config() -> crate::operation_pack::OperationPackNodeConfig {
        crate::operation_pack::OperationPackNodeConfig {
            pack_path: "/tmp/pack".to_string(),
            lock_path: "/tmp/pack.lock.json".to_string(),
            instances_path: "/tmp/instances.ncl".to_string(),
            instance_id: "acme-mut".to_string(),
            method: "apply_change".to_string(),
            arguments: serde_json::json!({ "target": "alpha" }),
            input_bindings: std::collections::BTreeMap::new(),
            allow_licenses: vec!["Apache-2.0".to_string()],
            confirm_trust_local: true,
            confirm_read_only: false,
            mutation_approval_digest: None,
            mutation_approval_binding: None,
            side_effect: crate::operation::model::SideEffectClass::Mutation,
            timeout_secs: Some(30),
            sequence: 1,
            ca_store_path: None,
        }
    }

    #[test]
    fn operation_pack_payload_identity_binds_digest_value_sequence_licenses_and_timeout() {
        let base_cfg = sample_pack_config();
        let d1 = crate::operation::identity::hash_bytes("test.payload.v1", b"approval-1");
        let d2 = crate::operation::identity::hash_bytes("test.payload.v1", b"approval-2");
        let r1 = crate::operation_pack::node::ResolvedPackInputs {
            arguments_json: r#"{"target":"alpha"}"#.to_string(),
            mutation_approval_digest: Some(d1),
            prohibited_fragments: Vec::new(),
        };
        let r2 = crate::operation_pack::node::ResolvedPackInputs {
            arguments_json: r#"{"target":"alpha"}"#.to_string(),
            mutation_approval_digest: Some(d2),
            prohibited_fragments: Vec::new(),
        };
        let base_id = operation_pack_payload_identity(&base_cfg, &r1);
        assert_ne!(
            base_id,
            operation_pack_payload_identity(&base_cfg, &r2),
            "different approval digest values must produce different payload identities"
        );

        let mut seq_cfg = base_cfg.clone();
        seq_cfg.sequence = 2;
        assert_ne!(base_id, operation_pack_payload_identity(&seq_cfg, &r1));

        let mut lic_cfg = base_cfg.clone();
        lic_cfg.allow_licenses = vec!["MIT".to_string()];
        assert_ne!(base_id, operation_pack_payload_identity(&lic_cfg, &r1));

        let mut reordered_lic_a = base_cfg.clone();
        reordered_lic_a.allow_licenses = vec!["MIT".to_string(), "Apache-2.0".to_string()];
        let mut reordered_lic_b = base_cfg.clone();
        reordered_lic_b.allow_licenses = vec!["Apache-2.0".to_string(), "MIT".to_string()];
        assert_eq!(
            operation_pack_payload_identity(&reordered_lic_a, &r1),
            operation_pack_payload_identity(&reordered_lic_b, &r1),
            "allow_licenses hashing must be order-independent"
        );

        let mut timeout_cfg = base_cfg.clone();
        timeout_cfg.timeout_secs = Some(10);
        assert_ne!(base_id, operation_pack_payload_identity(&timeout_cfg, &r1));
    }

    #[test]
    fn classify_operation_pack_outcome_maps_post_dispatch_ca_failure_to_unknown_for_both_side_effect_classes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ca_store =
            crate::operation_pack::ca_plane::LatticeCaBaoStore::open_or_create(dir.path().join("ca")).expect("store");
        let missing_root = "0".repeat(64);
        let forged_output = serde_json::json!({ "uri": format!("ca://{missing_root}") });

        for side_effect in [
            crate::operation::model::SideEffectClass::ReadOnly,
            crate::operation::model::SideEffectClass::Mutation,
        ] {
            let mut cfg = sample_pack_config();
            cfg.side_effect = side_effect;
            cfg.confirm_read_only = side_effect == crate::operation::model::SideEffectClass::ReadOnly;
            let outcome = crate::operation_pack::shell::execution::ExecutionOutcome {
                report: crate::operation_pack::shell::execution::Report {
                    pack_identity: "b3:1111".to_string(),
                    lock_identity: "b3:2222".to_string(),
                    invocation_identity: "b3:3333".to_string(),
                    run_id: 1,
                    operation_state: crate::operation::RunState::Completed,
                    status: crate::operation_pack::shell::execution::Status::Completed,
                    operation_data_version: None,
                    analyzer_outcomes: Vec::new(),
                    component: None,
                    effect_run_ids: Vec::new(),
                    output_content_omitted: true,
                    credentials_omitted: true,
                    private_paths_omitted: true,
                },
                output: Some(forged_output.clone()),
                diagnostic: None,
                cancelled: false,
            };
            let classified = classify_operation_pack_outcome(&cfg, Some(&ca_store), outcome);
            assert!(
                matches!(classified, OperationPackExecutionOutcome::UnknownOutcome(_)),
                "LAT-BAO-H3: post-dispatch CA output failure for {side_effect:?} must map to UnknownOutcome"
            );
        }
    }
}
