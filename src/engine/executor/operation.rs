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
}
