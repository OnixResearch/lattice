//! Blocking-threadpool dispatch for `NodeConfig::Operation` nodes.
//!
//! Operation adapters execute bounded child processes synchronously; offloading them onto
//! `tokio::task::spawn_blocking` prevents starving sibling ready-frontier futures scheduled on
//! the same Tokio task while preserving exact authority binding, outcome durability, secret
//! scrubbing, and cancellation propagation.

pub(super) type OperationDispatchOutcome =
    Result<(Result<crate::agent_node::ProcessOutput, crate::agent_node::ProcessError>, Vec<String>), String>;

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
        let payload = operation_pack_payload_identity(pack_config, &resolved);
        let (authorized, dispatch_handle) = match effect {
            super::EffectExecution::Exact { binding, dispatch } => {
                if !super::authorized_request_matches_payload(binding, &payload) {
                    return Err(super::AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_owned());
                }
                let authorized = dispatch.authorize(binding.clone()).map_err(super::dispatch_error)?;
                let store = self.operation_pack_store.clone();
                let pack_config = pack_config.clone();
                let cancellation = std::sync::Arc::clone(&self.cancellation);
                let result = tokio::task::spawn_blocking(move || {
                    execute_admitted_operation_pack(
                        &app_config,
                        store.as_ref(),
                        &pack_config,
                        &resolved,
                        cancellation.as_ref(),
                    )
                })
                .await;
                return finish_operation_pack_dispatch(dispatch, &authorized, result);
            }
            super::EffectExecution::Product(session) => {
                let (binding, dispatch) = {
                    let mut session = session.lock();
                    let binding = session.bind_effect(node_id, &payload).map_err(super::choregraph_execution_error)?;
                    (binding, session.dispatch_handle())
                };
                let authorized = dispatch.authorize(binding).map_err(super::dispatch_error)?;
                (authorized, dispatch)
            }
            super::EffectExecution::Compatibility => {
                return Err("operation pack execution requires product authority".to_string());
            }
        };
        let store = self.operation_pack_store.clone();
        let pack_config = pack_config.clone();
        let cancellation = std::sync::Arc::clone(&self.cancellation);
        let result = tokio::task::spawn_blocking(move || {
            execute_admitted_operation_pack(
                &app_config,
                store.as_ref(),
                &pack_config,
                &resolved,
                cancellation.as_ref(),
            )
        })
        .await;
        finish_operation_pack_dispatch(dispatch_handle.as_ref(), &authorized, result)
    }
}

fn finish_operation_pack_dispatch(
    dispatch: &crate::engine::effect::dispatch::Shell,
    authorized: &crate::engine::effect::dispatch::AuthorizedAttempt,
    result: Result<Result<serde_json::Value, String>, tokio::task::JoinError>,
) -> Result<serde_json::Value, String> {
    match result {
        Ok(Ok(output)) => {
            dispatch.persist_observed_or_unknown(authorized, true).map_err(super::dispatch_error)?;
            Ok(output)
        }
        Ok(Err(error)) => {
            dispatch.persist_observed_or_unknown(authorized, false).map_err(super::dispatch_error)?;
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

fn operation_pack_payload_identity(
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    resolved: &crate::operation_pack::node::ResolvedPackInputs,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"lattice.operation-pack-node-payload.v1");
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
    hasher.update(&[u8::from(pack_config.side_effect == crate::operation::model::SideEffectClass::Mutation)]);
    hasher.update(&[u8::from(resolved.mutation_approval_digest.is_some())]);
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn admit_and_verify_pack_node(
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    resolved: &crate::operation_pack::node::ResolvedPackInputs,
) -> Result<crate::operation_pack::AdmittedPack, String> {
    crate::operation::runtime::validate_observed_directory_no_symlinks(&pack_config.pack_path)
        .map_err(str::to_string)?;
    crate::operation_pack::node::validate_observed_file_no_symlinks(&pack_config.lock_path).map_err(str::to_string)?;
    crate::operation_pack::node::validate_observed_file_no_symlinks(&pack_config.instances_path)
        .map_err(str::to_string)?;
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
    Ok(admitted)
}

fn execute_admitted_operation_pack(
    app_config: &crate::config::AppConfig,
    store: Option<&crate::store::Store>,
    pack_config: &crate::operation_pack::OperationPackNodeConfig,
    resolved: &crate::operation_pack::node::ResolvedPackInputs,
    cancellation: &std::sync::atomic::AtomicBool,
) -> Result<serde_json::Value, String> {
    let admitted = admit_and_verify_pack_node(pack_config, resolved)?;
    let pack_root = std::path::Path::new(&pack_config.pack_path);
    let instances_path = std::path::Path::new(&pack_config.instances_path);
    let outcome = crate::operation_pack::shell::execution::execute_with_store(
        crate::operation_pack::shell::execution::Request {
            app_config,
            pack_root,
            admitted: &admitted,
            instances_path,
            instance_id: &pack_config.instance_id,
            method: &pack_config.method,
            arguments_json: &resolved.arguments_json,
            sequence: pack_config.sequence,
            prohibited_fragments: &resolved.prohibited_fragments,
            cancellation: Some(cancellation),
            mutation_approval_digest: resolved.mutation_approval_digest.as_deref(),
        },
        store,
    )
    .map_err(|error| error.to_string())?;
    if outcome.report.status != crate::operation_pack::shell::execution::Status::Completed {
        let detail = outcome.diagnostic.as_deref().unwrap_or("no diagnostic");
        return Err(format!(
            "operation pack '{}' method '{}' did not complete (status={:?}, state={:?}, diagnostic={detail})",
            pack_config.instance_id, pack_config.method, outcome.report.status, outcome.report.operation_state
        ));
    }
    outcome
        .output
        .ok_or_else(|| "operation pack completed without producing structured JSON output".to_string())
}
