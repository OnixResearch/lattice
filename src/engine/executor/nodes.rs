use std::collections::BTreeMap;
use std::collections::HashMap;

use super::APPROVAL_REQUIRES_DURABLE_SHELL;
use super::AUTHORIZED_EFFECT_REQUEST_MISMATCH;
use super::ConfiguredNodeExecution;
use super::EffectExecution;
use super::Executor;
use super::NodeStatus;
use super::PROCESS_TASK_FAILURE_DIAGNOSTIC;
use super::SHELL_SUCCESS_EXIT_CODE;
use super::StepResult;
use super::UNKNOWN_EXIT_CODE;
use super::cas;
use super::mapping::*;
use super::shell::*;
use crate::agent_node;
use crate::control_flow;
use crate::credentials;
use crate::credentials::NodeCredentialRefs;
use crate::engine::workflow::NodeConfig;
use crate::http::NativeHttpClient;

impl Executor {
    pub(super) async fn execute_configured_node(&self, ctx: ConfiguredNodeExecution<'_>) -> Result<StepResult, String> {
        let ConfiguredNodeExecution {
            workflow,
            node,
            node_id,
            config,
            node_credentials,
            inputs,
            expression_context,
            input_hash,
            parent_run_id,
            effect,
        } = ctx;

        match config {
            NodeConfig::Shell {
                command,
                cwd,
                env,
                timeout_secs,
                pipe_stdin,
            } => {
                crate::authoring::construction::check_runtime(workflow).map_err(str::to_owned)?;
                let output_ports = shell_output_port_ids(node)?;
                let resolved_command = resolve_config_string(command, expression_context)?;
                let resolved_cwd = resolve_optional_config_string(cwd, expression_context)?;
                let (resolved_env, env_sensitive_fragments) = resolve_config_map(env, expression_context)?;
                let mut sensitive_fragments = zeroize::Zeroizing::new(Vec::new());
                sensitive_fragments.extend(resolved_command.sensitive_fragments.clone());
                sensitive_fragments.extend(env_sensitive_fragments);
                sensitive_fragments.extend(collect_input_sensitive_fragments(inputs));
                let resolved_cwd_value = resolved_cwd.map(|value| {
                    sensitive_fragments.extend(value.sensitive_fragments);
                    value.value
                });
                let stdin_value = shell_stdin_value(node, inputs);
                let shell_input = ShellExecutionInput {
                    command: &resolved_command.value,
                    cwd: &resolved_cwd_value,
                    environment: &resolved_env,
                    env_remove: &self.shell_env_remove,
                    timeout_secs: *timeout_secs,
                    should_pipe_stdin: *pipe_stdin,
                    stdin_value,
                };
                let construction_backend = if workflow.construction_profile {
                    workflow.construction_runtime.as_ref()
                } else {
                    None
                };
                let in_process_output = if !*pipe_stdin
                    && node_credentials.is_none_or(|c| c.env.is_empty())
                    && matches!(effect, EffectExecution::Product(_) | EffectExecution::Compatibility)
                    && let Some(hook) = self.in_process_shell_hook.as_ref().map(std::sync::Arc::clone)
                {
                    if self.cancellation_requested() {
                        self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                        return Err("shell command cancelled".to_owned());
                    }
                    let cmd = resolved_command.value.clone();
                    let cwd_arg = resolved_cwd_value.clone();
                    let env_arg = resolved_env.clone();
                    let mut join = tokio::task::spawn_blocking(move || hook(&cmd, cwd_arg.as_deref(), &env_arg));
                    let has_timeout = *timeout_secs > 0;
                    let timeout_sleep = tokio::time::sleep(std::time::Duration::from_secs((*timeout_secs).max(1)));
                    tokio::pin!(timeout_sleep);
                    let mut cancel_poll = tokio::time::interval(std::time::Duration::from_millis(25));
                    cancel_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                    loop {
                        tokio::select! {
                            res = &mut join => {
                                break res.map_err(|_| PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())?;
                            }
                            () = &mut timeout_sleep, if has_timeout => {
                                join.abort();
                                return Err(format!("shell command timed out after {}s", *timeout_secs));
                            }
                            _ = cancel_poll.tick() => {
                                if self.cancellation_requested() {
                                    join.abort();
                                    self.cancellation_observed
                                        .store(true, std::sync::atomic::Ordering::Release);
                                    return Err("shell command cancelled".to_owned());
                                }
                            }
                        }
                    }
                } else {
                    None
                };

                let mut local_cas_miss = None;
                if in_process_output.is_none() {
                    let has_secrets =
                        node_credentials.is_some_and(|creds| !creds.env.is_empty()) || !sensitive_fragments.is_empty();
                    let cas_ctx = cas::ShellCasContext {
                        node_id,
                        node_label: &node.label,
                        command: &resolved_command.value,
                        cwd: resolved_cwd_value.as_deref(),
                        environment: &resolved_env,
                        env_remove: &self.shell_env_remove,
                        timeout_secs: *timeout_secs,
                        is_pipe_stdin: *pipe_stdin,
                        stdin_value,
                        input_hash,
                        shell_program: &self.local_process.shell_program,
                        is_cache_disabled: Self::node_cache_disabled(workflow, node_id),
                        has_secrets,
                        is_construction_profile: workflow.construction_profile,
                        is_exact_effect: matches!(effect, EffectExecution::Exact { .. }),
                    };
                    match self.try_resolve_shell_cas(&cas_ctx).await? {
                        cas::PreShellCasOutcome::Resolved { output, is_cached } => {
                            if let EffectExecution::Product(session) = effect {
                                session.lock().start_pure(node_id).map_err(choregraph_execution_error)?;
                            }
                            if self.require_successful_shells && output.exit_code != SHELL_SUCCESS_EXIT_CODE {
                                self.failed_shell_outputs.lock().insert(node_id, (output.stdout, output.stderr));
                                return Err(format!("shell command exited with status {}", output.exit_code));
                            }
                            return Ok(completed_step_result(
                                node_id,
                                input_hash,
                                node,
                                shell_outputs_by_real_port(output_ports, output),
                                is_cached,
                            ));
                        }
                        cas::PreShellCasOutcome::LocalMiss { cache, proof_input } => {
                            local_cas_miss = Some((cache, proof_input));
                        }
                        cas::PreShellCasOutcome::Bypass => {}
                    }
                }

                let output = if let Some(in_proc) = in_process_output {
                    if let EffectExecution::Product(session) = effect {
                        session.lock().start_pure(node_id).map_err(choregraph_execution_error)?;
                    }
                    in_proc
                } else {
                    let _exclusive_shell_guard =
                        if self.exclusive_shell_predicate.as_ref().is_some_and(|predicate| predicate(&resolved_env)) {
                            Some(std::sync::Arc::clone(&self.exclusive_shell_lock).lock_owned().await)
                        } else {
                            None
                        };
                    if self.cancellation_requested() {
                        self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                        return Err("shell command cancelled".to_owned());
                    }
                    let mut spawn_cwd_override = None;
                    let mut spawn_env_override = None;
                    if let Some(hook) = self.pre_spawn_shell_hook.as_ref().map(std::sync::Arc::clone) {
                        if self.cancellation_requested() {
                            self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                            return Err("shell command cancelled".to_owned());
                        }
                        let cwd_arg = resolved_cwd_value.clone();
                        let env_arg = resolved_env.clone();
                        let hook_res = tokio::task::spawn_blocking(move || hook(cwd_arg.as_deref(), &env_arg))
                            .await
                            .map_err(|_| PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())??;
                        if let Some(ctx) = hook_res {
                            spawn_cwd_override = Some(ctx.cwd);
                            spawn_env_override = Some(ctx.env);
                        }
                    }
                    let effective_cwd = spawn_cwd_override.as_ref().unwrap_or(&resolved_cwd_value);
                    let effective_env = spawn_env_override.as_ref().unwrap_or(&resolved_env);
                    let shell_input = ShellExecutionInput {
                        cwd: effective_cwd,
                        environment: effective_env,
                        ..shell_input
                    };
                    match effect {
                        EffectExecution::Exact { binding, dispatch } => {
                            let request = shell_process_recipe(
                                &shell_input,
                                &self.local_process,
                                construction_backend,
                                node_credentials,
                                std::sync::Arc::clone(&self.credential_provider),
                            )?;
                            if !authorized_request_matches_payload(binding, request.payload()) {
                                return Err(AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_owned());
                            }
                            let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                                dispatch,
                                self.http_client.as_ref(),
                                &self.local_process,
                                self.cancellation.as_ref(),
                            );
                            let result = dispatch.dispatch(&runtime, binding.clone(), &request).map_err(dispatch_error);
                            if request.cancellation_observed() {
                                self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                            }
                            result?
                        }
                        EffectExecution::Product(session) => {
                            let request = shell_process_recipe(
                                &shell_input,
                                &self.local_process,
                                construction_backend,
                                node_credentials,
                                std::sync::Arc::clone(&self.credential_provider),
                            )?;
                            let (binding, dispatch) = {
                                let mut session = session.lock();
                                let binding = session
                                    .bind_effect(node_id, request.payload())
                                    .map_err(choregraph_execution_error)?;
                                (binding, session.dispatch_handle())
                            };
                            let local_process = self.local_process.clone();
                            let cancellation = std::sync::Arc::clone(&self.cancellation);
                            let (result, cancelled) = tokio::task::spawn_blocking(move || {
                                let http_client = NativeHttpClient;
                                let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                                    dispatch.as_ref(),
                                    &http_client,
                                    &local_process,
                                    cancellation.as_ref(),
                                );
                                let result = dispatch.dispatch(&runtime, binding, &request).map_err(dispatch_error);
                                (result, request.cancellation_observed())
                            })
                            .await
                            .map_err(|_| PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())?;
                            if cancelled {
                                self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                            }
                            result?
                        }
                        EffectExecution::Compatibility => {
                            let subject =
                                credentials::execution::node_subject(workflow, node_id).map_err(str::to_owned)?;
                            let mut secrets = credentials::resolve_secret_env_in_context(
                                node_credentials.unwrap_or(&NodeCredentialRefs::default()),
                                self.credential_provider.as_ref(),
                                &subject,
                                credentials::CredentialDestination::ShellEnvironment,
                                Some(self.cancellation.as_ref()),
                            )
                            // Credential errors carry opaque reference identity and
                            // bounded provider diagnostics, never resolved values.
                            .map_err(|error| error.to_string())?;
                            sensitive_fragments.extend(std::mem::take(&mut secrets.secret_values));
                            let merged_env = credentials::ResolvedSecretEnv {
                                env: merged_shell_env(effective_env, &secrets.env),
                                secret_values: Vec::new(),
                            };
                            execute_shell(
                                ShellExecutionInput {
                                    environment: &merged_env.env,
                                    ..shell_input
                                },
                                &self.local_process,
                                std::sync::Arc::clone(&self.cancellation),
                            )
                            .await
                            .map_err(|error| {
                                if matches!(error, crate::agent_node::ProcessError::Cancelled) {
                                    self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                                }
                                error.to_string()
                            })?
                        }
                    }
                };

                let status_code = output.status_code;
                let redacted_outputs = redact_shell_outputs(shell_output_values(output), &sensitive_fragments);
                if self.require_successful_shells && status_code != Some(SHELL_SUCCESS_EXIT_CODE) {
                    self.failed_shell_outputs
                        .lock()
                        .insert(node_id, (redacted_outputs.stdout, redacted_outputs.stderr));
                    return Err(format!(
                        "shell command exited with status {}",
                        status_code.unwrap_or(UNKNOWN_EXIT_CODE)
                    ));
                }
                if let Some((cache, proof_input)) = local_cas_miss {
                    cas::persist_local_cas_proof(
                        cache,
                        proof_input,
                        redacted_outputs.exit_code,
                        redacted_outputs.stdout.as_bytes().to_vec(),
                    )
                    .await?;
                }
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    shell_outputs_by_real_port(output_ports, redacted_outputs),
                    false,
                ))
            }
            NodeConfig::Http {
                method,
                url,
                headers,
                body,
                timeout_secs,
            } => {
                let output_ports = http_output_port_ids(node)?;
                let resolved_method = resolve_config_string(method, expression_context)?;
                let resolved_url = resolve_config_string(url, expression_context)?;
                let (resolved_headers, _) = resolve_config_map(headers, expression_context)?;
                let resolved_body = resolve_optional_config_string(body, expression_context)?.map(|value| value.value);
                let request = http_request_plan(
                    node,
                    &resolved_method.value,
                    &resolved_url.value,
                    &resolved_headers,
                    &resolved_body,
                    *timeout_secs,
                    inputs,
                );
                let response = if matches!(&effect, EffectExecution::Compatibility)
                    && node_credentials.is_none_or(NodeCredentialRefs::is_empty)
                {
                    self.http_client
                        .execute_with_cancellation(&request, Some(self.cancellation.as_ref()))
                        .map_err(|error| error.to_string())?
                } else {
                    let recipe = crate::engine::effect::runtime::credential::NetworkRecipe::new(
                        request,
                        node_credentials,
                        std::sync::Arc::clone(&self.credential_provider),
                    )?;
                    match effect {
                        EffectExecution::Exact { binding, dispatch } => {
                            if !authorized_request_matches_payload(binding, recipe.payload()) {
                                return Err(AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_owned());
                            }
                            let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                                dispatch,
                                self.http_client.as_ref(),
                                &self.local_process,
                                self.cancellation.as_ref(),
                            );
                            dispatch.dispatch(&runtime, binding.clone(), &recipe).map_err(dispatch_error)?
                        }
                        EffectExecution::Product(session) => {
                            let (binding, dispatch) = {
                                let mut session = session.lock();
                                let binding = session
                                    .bind_effect(node_id, recipe.payload())
                                    .map_err(choregraph_execution_error)?;
                                (binding, session.dispatch_handle())
                            };
                            let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                                dispatch.as_ref(),
                                self.http_client.as_ref(),
                                &self.local_process,
                                self.cancellation.as_ref(),
                            );
                            dispatch.dispatch(&runtime, binding, &recipe).map_err(dispatch_error)?
                        }
                        EffectExecution::Compatibility => {
                            let subject =
                                credentials::execution::node_subject(workflow, node_id).map_err(str::to_owned)?;
                            recipe.consume_for_embedding(
                                self.http_client.as_ref(),
                                self.cancellation.as_ref(),
                                &subject,
                            )?
                        }
                    }
                };
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    http_outputs_by_real_port(output_ports, response),
                    false,
                ))
            }
            NodeConfig::File {
                operation,
                path,
                content,
                overwrite,
                allowed_roots,
            } => {
                let output_ports = file_output_port_ids(node)?;
                let resolved_path = resolve_config_string(path, expression_context)?;
                let resolved_content =
                    resolve_optional_config_string(content, expression_context)?.map(|value| value.value);
                let mut resolved_roots = Vec::with_capacity(allowed_roots.len());
                for root in allowed_roots {
                    resolved_roots.push(resolve_config_string(root, expression_context)?.value);
                }
                let plan = file_operation_plan(
                    node,
                    *operation,
                    &resolved_path.value,
                    &resolved_content,
                    *overwrite,
                    &resolved_roots,
                    inputs,
                );
                let result = match effect {
                    EffectExecution::Exact { binding, dispatch } => {
                        let request = authorized_file_request(&plan)?;
                        let payload = crate::engine::effect::runtime::file_plan_identity(&request);
                        if !authorized_request_matches_payload(binding, &payload) {
                            return Err(AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_owned());
                        }
                        let runtime = crate::engine::effect::runtime::Adapters::new(
                            dispatch,
                            self.http_client.as_ref(),
                            &self.local_process,
                        );
                        authorized_file_output(
                            dispatch.dispatch(&runtime, binding.clone(), &request).map_err(dispatch_error)?,
                        )?
                    }
                    EffectExecution::Product(session) => {
                        let request = authorized_file_request(&plan)?;
                        let payload = crate::engine::effect::runtime::file_plan_identity(&request);
                        let (binding, dispatch) = {
                            let mut session = session.lock();
                            let binding = session.bind_effect(node_id, &payload).map_err(choregraph_execution_error)?;
                            (binding, session.dispatch_handle())
                        };
                        let runtime = crate::engine::effect::runtime::Adapters::new(
                            dispatch.as_ref(),
                            self.http_client.as_ref(),
                            &self.local_process,
                        );
                        authorized_file_output(dispatch.dispatch(&runtime, binding, &request).map_err(dispatch_error)?)?
                    }
                    EffectExecution::Compatibility => {
                        self.file_system.execute(&plan).map_err(|error| error.to_string())?
                    }
                };
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    file_outputs_by_real_port(output_ports, &resolved_path.value, result),
                    false,
                ))
            }
            NodeConfig::ImageInput {
                path,
                allowed_roots,
                max_bytes,
            } => {
                let output_ports = image_output_port_ids(node)?;
                let resolved_path = resolve_config_string(path, expression_context)?;
                let resolved_roots = resolve_config_list(allowed_roots, expression_context)?;
                let plan = crate::image_node::image_input_plan(&resolved_path.value, &resolved_roots, *max_bytes);
                let image = self.image_io.load(&plan).map_err(|error| error.to_string())?;
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    image_outputs_by_real_port(output_ports, image),
                    false,
                ))
            }
            NodeConfig::Agent(settings) => {
                let output_ports = agent_output_port_ids(node)?;
                let resolved_prompt = resolve_config_string(&settings.prompt, expression_context)?;
                let resolved_model_hint =
                    resolve_optional_config_string(&settings.model_hint, expression_context)?.map(|value| value.value);
                let resolved_tool_policy = resolve_config_string(&settings.tool_policy, expression_context)?.value;
                let resolved_context_refs = resolve_config_list(&settings.context_refs, expression_context)?;
                let resolved_cwd =
                    resolve_optional_config_string(&settings.cwd, expression_context)?.map(|value| value.value);
                let resolved_session =
                    resolve_optional_config_string(&settings.session, expression_context)?.map(|value| value.value);
                let request = agent_request_from_settings(
                    settings,
                    resolved_prompt.value,
                    resolved_model_hint,
                    resolved_tool_policy,
                    resolved_context_refs,
                    resolved_cwd,
                    resolved_session,
                    inputs,
                );
                let response = match effect {
                    EffectExecution::Exact { binding, dispatch } => {
                        let recipe = agent_node::authority::Recipe::new(
                            request,
                            self.agent_adapter.as_ref(),
                            node_credentials,
                            std::sync::Arc::clone(&self.credential_provider),
                            self.cancellation.as_ref(),
                        )?;
                        if !authorized_request_matches_payload(binding, recipe.payload()) {
                            return Err(AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_owned());
                        }
                        let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                            dispatch,
                            self.http_client.as_ref(),
                            &self.local_process,
                            self.cancellation.as_ref(),
                        );
                        dispatch.dispatch(&runtime, binding.clone(), &recipe).map_err(dispatch_error)?
                    }
                    EffectExecution::Product(session) => {
                        let recipe = agent_node::authority::Recipe::new(
                            request,
                            self.agent_adapter.as_ref(),
                            node_credentials,
                            std::sync::Arc::clone(&self.credential_provider),
                            self.cancellation.as_ref(),
                        )?;
                        let (binding, dispatch) = {
                            let mut session = session.lock();
                            let binding =
                                session.bind_effect(node_id, recipe.payload()).map_err(choregraph_execution_error)?;
                            (binding, session.dispatch_handle())
                        };
                        let runtime = crate::engine::effect::runtime::Adapters::new_with_cancellation(
                            dispatch.as_ref(),
                            self.http_client.as_ref(),
                            &self.local_process,
                            self.cancellation.as_ref(),
                        );
                        dispatch.dispatch(&runtime, binding, &recipe).map_err(dispatch_error)?
                    }
                    EffectExecution::Compatibility => {
                        let subject = credentials::execution::node_subject(workflow, node_id).map_err(str::to_owned)?;
                        let mut resolved = credentials::resolve_secret_env_in_context(
                            node_credentials.unwrap_or(&NodeCredentialRefs::default()),
                            self.credential_provider.as_ref(),
                            &subject,
                            credentials::CredentialDestination::AgentEnvironment,
                            Some(self.cancellation.as_ref()),
                        )
                        .map_err(|error| error.to_string())?;
                        let context = agent_node::ExecutionContext::new(std::mem::take(&mut resolved.env));
                        agent_node::authority::execute_redacted(
                            self.agent_adapter.as_ref(),
                            &request,
                            &context,
                            Some(self.cancellation.as_ref()),
                        )
                        .map_err(|error| error.to_string())?
                    }
                };
                agent_node::validate_response_mode(&response, settings.output_mode)
                    .map_err(|error| error.to_string())?;
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    agent_outputs_by_real_port(output_ports, response),
                    false,
                ))
            }
            NodeConfig::Operation(plan) => {
                if crate::operation::runtime::mantle::uses_runtime(plan)
                    || plan.type_id == crate::operation::runtime::mantle::MANTLE_TYPE_ID
                {
                    crate::operation::runtime::mantle::validate_plan_profile(plan, true)
                        .map_err(|error| error.to_string())?;
                }
                let output_port = node
                    .output_ports
                    .first()
                    .map(|port| port.id)
                    .ok_or_else(|| "operation node output port is missing".to_string())?;
                let operation_context = if crate::render::operation::uses_runtime(plan) {
                    let authority_run = match &effect {
                        EffectExecution::Product(session) => Some(session.lock().run_identity().as_str().to_string()),
                        EffectExecution::Exact { binding, .. } => Some(binding.run.as_str().to_string()),
                        EffectExecution::Compatibility => None,
                    };
                    parent_run_id.zip(authority_run).and_then(|(run_id, authority_run_identity)| {
                        crate::orchestration::workflow_revision(workflow).ok().map(|revision| {
                            crate::render::shell::HostExecution {
                                run_id: run_id.0,
                                authority_run_identity,
                                node_id: node_id.0,
                                workflow_revision: format!("blake3:{}", revision.content_hash),
                                invocation_identity: plan.identity.clone(),
                            }
                        })
                    })
                } else {
                    None
                };
                let admitted_roots = match &effect {
                    EffectExecution::Product(session) => session.lock().dispatch().root_bindings(),
                    EffectExecution::Exact { dispatch, .. } => dispatch.root_bindings(),
                    EffectExecution::Compatibility => BTreeMap::new(),
                };
                let request = crate::operation::runtime::prepare_process_request_with_roots(
                    plan,
                    self.credential_provider.as_ref(),
                    operation_context.as_ref(),
                    &admitted_roots,
                )
                .map_err(|observation| observation.diagnostic)?;
                let payload = crate::engine::effect::runtime::process_plan_identity(&request.process);
                let dispatched = match effect {
                    EffectExecution::Exact { binding, dispatch } => {
                        if !authorized_request_matches_payload(binding, &payload) {
                            Err(AUTHORIZED_EFFECT_REQUEST_MISMATCH.to_string())
                        } else {
                            self.dispatch_exact_operation(dispatch, binding.clone(), request).await
                        }
                    }
                    EffectExecution::Product(session) => {
                        self.dispatch_product_operation(session, node_id, &payload, request).await
                    }
                    EffectExecution::Compatibility => Err("operation execution requires product authority".to_string()),
                };
                let observation = match dispatched {
                    Ok((Ok(output), secret_values)) => crate::operation::runtime::classify_process_output(
                        plan,
                        output,
                        &secret_values,
                        operation_context.as_ref(),
                    )
                    .unwrap_or_else(std::convert::identity),
                    Ok((Err(error), _)) => {
                        if matches!(error, crate::agent_node::ProcessError::Cancelled) {
                            self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                        }
                        crate::operation::runtime::process_failure(error)
                    }
                    Err(_) => {
                        crate::operation::runtime::unknown("operation authority or process outcome is unavailable")
                    }
                };
                match (observation.class, observation.output) {
                    (crate::operation::runtime::ObservationClass::Completed, Some(output)) => {
                        let mut outputs = HashMap::new();
                        outputs.insert(output_port, crate::engine::value::Value::from_json(output));
                        Ok(completed_step_result(node_id, input_hash, node, outputs, false))
                    }
                    _ => Err(observation.diagnostic),
                }
            }
            NodeConfig::OperationPack(pack_config) => {
                let output_port = node
                    .output_ports
                    .iter()
                    .find(|port| port.label == crate::operation_pack::node::DEFAULT_SOURCE_PORT)
                    .or_else(|| node.output_ports.first())
                    .map(|port| port.id)
                    .ok_or_else(|| "operation pack node output port is missing".to_string())?;
                let resolved =
                    crate::operation_pack::node::resolve_runtime_inputs(workflow, pack_config, expression_context)?;
                let output = self.dispatch_operation_pack(effect, node_id, pack_config, resolved).await?;
                let mut outputs = HashMap::new();
                outputs.insert(output_port, crate::engine::value::Value::from_json(output));
                Ok(completed_step_result(node_id, input_hash, node, outputs, false))
            }
            NodeConfig::Condition(config) => {
                let value = first_input_value(inputs);
                let matched_labels = control_flow::evaluate_condition(config, value);
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    condition_outputs_by_real_port(node, &matched_labels, value),
                    false,
                ))
            }
            NodeConfig::Merge(config) => {
                let decision = control_flow::merge_decision(config, merge_inputs_by_label(node, inputs))
                    .map_err(|error| error.to_string())?;
                if !decision.ready {
                    return Ok(StepResult {
                        node_id,
                        status: NodeStatus::Skipped,
                        input_hash,
                    });
                }
                Ok(completed_step_result(
                    node_id,
                    input_hash,
                    node,
                    merge_outputs_by_real_port(node, config.policy, decision.selected),
                    false,
                ))
            }
            NodeConfig::Subworkflow(config) => {
                control_flow::validate_subworkflow_admission(config, std::slice::from_ref(&workflow.meta.name))
                    .map_err(|error| error.to_string())?;
                let parent_run_id =
                    parent_run_id.ok_or_else(|| "subworkflow execution requires a parent run identity".to_string())?;
                let invocation =
                    crate::engine::child::build_invocation(&workflow.meta.name, parent_run_id, node, config, inputs)
                        .map_err(|error| error.to_string())?;
                let execution =
                    self.subworkflow_runner_shell.execute(&invocation).await.map_err(|error| error.to_string())?;
                let outputs = crate::engine::child::validate_and_map_execution(node, config, &invocation, execution)
                    .map_err(|error| error.to_string())?;
                Ok(completed_step_result(node_id, input_hash, node, outputs, false))
            }
            NodeConfig::Approval(_) => Err(APPROVAL_REQUIRES_DURABLE_SHELL.to_owned()),
        }
    }
}
