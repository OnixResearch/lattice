use super::SubworkflowRunnerShell;
use crate::store::WorkflowRepository;

type OrderedMap<K, V> = std::collections::BTreeMap<K, V>;
type HashMap<K, V> = std::collections::HashMap<K, V>;
type Arc<T> = std::sync::Arc<T>;
type Workflow = crate::engine::Workflow;
type Executor = crate::engine::executor::Executor;
type NodeStatus = crate::engine::executor::NodeStatus;
type StoreError = crate::store::StoreError;

pub struct WorkflowCatalogRepository {
    workflows: std::sync::RwLock<OrderedMap<String, Workflow>>,
}

impl WorkflowCatalogRepository {
    pub fn from_repository(repository: &impl WorkflowRepository) -> Result<Self, StoreError> {
        let workflow_names = repository.list_workflows()?;
        let workflows = workflow_names
            .into_iter()
            .map(|name| {
                repository
                    .load_workflow(&name)?
                    .ok_or_else(|| {
                        StoreError::NotFound("listed workflow disappeared while building execution catalog".to_string())
                    })
                    .map(|workflow| (name, workflow))
            })
            .collect::<Result<OrderedMap<_, _>, StoreError>>()?;
        Ok(Self {
            workflows: std::sync::RwLock::new(workflows),
        })
    }
}

impl WorkflowRepository for WorkflowCatalogRepository {
    fn save_workflow(&self, workflow: &Workflow) -> Result<(), StoreError> {
        self.workflows
            .write()
            .map_err(|_| StoreError::Db("workflow catalog write lock poisoned".to_string()))?
            .insert(workflow.meta.name.clone(), workflow.clone());
        Ok(())
    }

    fn load_workflow(&self, name: &str) -> Result<Option<Workflow>, StoreError> {
        Ok(self
            .workflows
            .read()
            .map_err(|_| StoreError::Db("workflow catalog read lock poisoned".to_string()))?
            .get(name)
            .cloned())
    }

    fn list_workflows(&self) -> Result<Vec<String>, StoreError> {
        Ok(self
            .workflows
            .read()
            .map_err(|_| StoreError::Db("workflow catalog read lock poisoned".to_string()))?
            .keys()
            .cloned()
            .collect())
    }

    fn delete_workflow(&self, name: &str) -> Result<(), StoreError> {
        self.workflows
            .write()
            .map_err(|_| StoreError::Db("workflow catalog write lock poisoned".to_string()))?
            .remove(name);
        Ok(())
    }
}

#[derive(Clone)]
struct LocalEffectAuthorityConfig {
    store: crate::store::Store,
    roots: OrderedMap<String, std::path::PathBuf>,
}

pub struct RepositorySubworkflowRunnerShell<R> {
    repository: Arc<R>,
    product_authority_required: bool,
    local_effect_authority: Option<LocalEffectAuthorityConfig>,
    env_overrides: Vec<(String, String)>,
    require_shell_success: bool,
}

impl<R> Clone for RepositorySubworkflowRunnerShell<R> {
    fn clone(&self) -> Self {
        Self {
            repository: Arc::clone(&self.repository),
            product_authority_required: self.product_authority_required,
            local_effect_authority: self.local_effect_authority.clone(),
            env_overrides: self.env_overrides.clone(),
            require_shell_success: self.require_shell_success,
        }
    }
}

impl<R> RepositorySubworkflowRunnerShell<R> {
    pub fn new(repository: Arc<R>) -> Self {
        Self {
            repository,
            product_authority_required: false,
            local_effect_authority: None,
            env_overrides: Vec::new(),
            require_shell_success: false,
        }
    }

    pub fn product(repository: Arc<R>) -> Self {
        Self {
            repository,
            product_authority_required: true,
            local_effect_authority: None,
            env_overrides: Vec::new(),
            require_shell_success: false,
        }
    }

    /// Explicitly opt child subworkflows executed by this shell into local
    /// exact-workflow-revision effect authority (matching `lattice run
    /// --allow-local-effects`). Default `product(...)` shells remain fail-closed
    /// when this method is not called.
    pub fn with_local_effect_authority(
        mut self,
        store: crate::store::Store,
        roots: OrderedMap<String, std::path::PathBuf>,
    ) -> Self {
        self.local_effect_authority = Some(LocalEffectAuthorityConfig { store, roots });
        self
    }

    /// Propagate CLI `--env KEY=VAL` overrides onto shell nodes inside child
    /// subworkflows before revision hashing and execution.
    pub fn with_env_overrides(mut self, overrides: Vec<(String, String)>) -> Self {
        self.env_overrides = overrides;
        self
    }

    /// Require child workflow shell nodes to exit with status `0` (matching
    /// headless product execution).
    pub fn with_required_shell_success(mut self) -> Self {
        self.require_shell_success = true;
        self
    }
}

fn apply_child_env_overrides(workflow: &mut Workflow, overrides: &[(String, String)]) {
    if overrides.is_empty() {
        return;
    }
    let updates: Vec<(crate::engine::workflow::NodeId, crate::engine::workflow::NodeConfig)> = workflow
        .graph
        .nodes()
        .filter_map(|node| {
            if let Some(crate::engine::workflow::NodeConfig::Shell {
                command,
                cwd,
                env,
                timeout_secs,
                pipe_stdin,
            }) = workflow.node_config(node.id)
            {
                let mut merged_env = env.clone();
                for (key, value) in overrides {
                    merged_env.insert(key.clone(), value.clone());
                }
                Some((
                    node.id,
                    crate::engine::workflow::NodeConfig::Shell {
                        command: command.clone(),
                        cwd: cwd.clone(),
                        env: merged_env,
                        timeout_secs: *timeout_secs,
                        pipe_stdin: *pipe_stdin,
                    },
                ))
            } else {
                None
            }
        })
        .collect();
    for (node_id, config) in updates {
        workflow.set_node_config(node_id, config);
    }
}

#[async_trait::async_trait]
impl<R> SubworkflowRunnerShell for RepositorySubworkflowRunnerShell<R>
where R: WorkflowRepository + Send + Sync + 'static
{
    // r[impl n8nclone.workflow_execution.subworkflows.events]
    async fn execute(
        &self,
        invocation: &super::SubworkflowInvocation,
    ) -> Result<super::SubworkflowExecution, super::SubworkflowExecutionError> {
        let mut workflow = self
            .repository
            .load_workflow(&invocation.workflow_name)
            .map_err(|_| super::SubworkflowExecutionError::ChildWorkflowLoadFailed)?
            .ok_or_else(|| super::SubworkflowExecutionError::ChildWorkflowMissing(invocation.workflow_name.clone()))?;
        crate::control_flow::validate_subworkflow_admission(
            &crate::control_flow::SubworkflowNodeConfig {
                workflow_name: workflow.meta.name.clone(),
                input_mappings: Vec::new(),
                output_mappings: Vec::new(),
            },
            &invocation.ancestry,
        )
        .map_err(|_| super::SubworkflowExecutionError::WorkflowIdentityMismatch)?;
        apply_child_env_overrides(&mut workflow, &self.env_overrides);

        let mut executor = Executor::new().with_subworkflow_runner_shell(Box::new(self.clone()));
        if self.require_shell_success {
            executor = executor.with_required_shell_success();
        }
        let (child_run_id, steps) = if self.product_authority_required {
            let (allocated_run_id, context) = if let Some(local_authority) = &self.local_effect_authority {
                let child_run_id = local_authority
                    .store
                    .next_run_id()
                    .map_err(|_| super::SubworkflowExecutionError::ChildWorkflowExecutionFailed)?;
                let provider = crate::headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(
                    &workflow,
                    child_run_id,
                    local_authority.roots.clone(),
                )
                .map_err(|_| super::SubworkflowExecutionError::ChildWorkflowExecutionFailed)?;
                let context = crate::engine::effect::execution::RunContextProvider::load(
                    &provider,
                    child_run_id,
                    Some(local_authority.store.clone()),
                )
                .map_err(|_| super::SubworkflowExecutionError::ChildWorkflowExecutionFailed)?;
                (Some(child_run_id), context)
            } else {
                let context = crate::engine::effect::execution::RunContext::unavailable_for_store(
                    invocation.correlation.parent_run_id,
                    None,
                )
                .map_err(|_| super::SubworkflowExecutionError::ChildWorkflowExecutionFailed)?;
                (None, context)
            };
            let (executor_run_id, steps) = executor
                .run_authorized_with_named_inputs(&workflow, &HashMap::new(), &invocation.inputs, &context)
                .await?;
            (allocated_run_id.unwrap_or(executor_run_id), steps)
        } else {
            executor.run_with_named_inputs(&workflow, &HashMap::new(), &invocation.inputs).await?
        };
        if let Some(failed) = steps.iter().find(|step| matches!(step.status, NodeStatus::Failed { .. })) {
            if let NodeStatus::Failed { error } = &failed.status {
                tracing::warn!(
                    child_workflow = %invocation.workflow_name,
                    child_run_id = %child_run_id,
                    node_id = ?failed.node_id,
                    error = %error,
                    "child subworkflow node failed"
                );
            }
            return Err(super::SubworkflowExecutionError::ChildWorkflowExecutionFailed);
        }
        let outputs = super::collect_requested_outputs(&workflow, &steps, &invocation.requested_outputs)?;
        let metadata = super::SubworkflowEventMetadata {
            parent_run_id: invocation.correlation.parent_run_id,
            subworkflow_node_id: invocation.correlation.subworkflow_node_id,
            child_run_id,
            workflow_name: invocation.workflow_name.clone(),
        };
        Ok(super::SubworkflowExecution {
            workflow_name: invocation.workflow_name.clone(),
            child_run_id,
            outputs,
            events: vec![
                super::SubworkflowEvent {
                    kind: super::SubworkflowEventKind::Started,
                    metadata: metadata.clone(),
                },
                super::SubworkflowEvent {
                    kind: super::SubworkflowEventKind::Completed,
                    metadata,
                },
            ],
        })
    }
}
