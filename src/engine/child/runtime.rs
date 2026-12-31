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
    root_bindings: OrderedMap<String, std::path::PathBuf>,
    env_overrides: Vec<(String, String)>,
    require_shell_success: bool,
    operation_pack_app_config: Option<crate::config::AppConfig>,
    operation_pack_store: Option<crate::store::Store>,
}

impl<R> Clone for RepositorySubworkflowRunnerShell<R> {
    fn clone(&self) -> Self {
        Self {
            repository: Arc::clone(&self.repository),
            product_authority_required: self.product_authority_required,
            local_effect_authority: self.local_effect_authority.clone(),
            root_bindings: self.root_bindings.clone(),
            env_overrides: self.env_overrides.clone(),
            require_shell_success: self.require_shell_success,
            operation_pack_app_config: self.operation_pack_app_config.clone(),
            operation_pack_store: self.operation_pack_store.clone(),
        }
    }
}

impl<R> RepositorySubworkflowRunnerShell<R> {
    pub fn new(repository: Arc<R>) -> Self {
        Self {
            repository,
            product_authority_required: false,
            local_effect_authority: None,
            root_bindings: OrderedMap::new(),
            env_overrides: Vec::new(),
            require_shell_success: false,
            operation_pack_app_config: None,
            operation_pack_store: None,
        }
    }

    pub fn product(repository: Arc<R>) -> Self {
        Self {
            repository,
            product_authority_required: true,
            local_effect_authority: None,
            root_bindings: OrderedMap::new(),
            env_overrides: Vec::new(),
            require_shell_success: false,
            operation_pack_app_config: None,
            operation_pack_store: None,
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
        self.root_bindings = roots.clone();
        self.local_effect_authority = Some(LocalEffectAuthorityConfig { store, roots });
        self
    }

    /// Supply explicit `root_id -> physical path` bindings for child workflow cache hashing
    /// (for example from a standalone `effect_authority` profile).
    pub fn with_root_bindings(mut self, roots: OrderedMap<String, std::path::PathBuf>) -> Self {
        self.root_bindings = roots;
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

    /// Thread the application configuration into child subworkflow executors so
    /// `NodeConfig::OperationPack` nodes execute cleanly inside subworkflows.
    pub fn with_operation_pack_app_config(mut self, app_config: crate::config::AppConfig) -> Self {
        self.operation_pack_app_config = Some(app_config);
        self
    }

    /// Thread the shared durable store into child subworkflow executors so
    /// `NodeConfig::OperationPack` nodes share the open `redb` handle.
    pub fn with_operation_pack_store(mut self, store: crate::store::Store) -> Self {
        self.operation_pack_store = Some(store);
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
                Some((node.id, crate::engine::workflow::NodeConfig::Shell {
                    command: command.clone(),
                    cwd: cwd.clone(),
                    env: merged_env,
                    timeout_secs: *timeout_secs,
                    pipe_stdin: *pipe_stdin,
                }))
            } else {
                None
            }
        })
        .collect();
    for (node_id, config) in updates {
        workflow.set_node_config(node_id, config);
    }
}

const HASH_TAG_SUBWORKFLOW_EFFECTIVE_REVISION: &[u8] = b"lattice.subworkflow-effective-revision.v1";
const HASH_TAG_SUBWORKFLOW_CHILD_NODE: &[u8] = b"child-subworkflow-node";
const HASH_TAG_SUBWORKFLOW_CHILD_ROOT: &[u8] = b"child-root-binding";

fn hash_bytes_with_len(hasher: &mut blake3::Hasher, bytes: &[u8]) -> Option<()> {
    let encoded_len = u64::try_from(bytes.len()).ok()?;
    hasher.update(&encoded_len.to_le_bytes());
    hasher.update(bytes);
    Some(())
}

/// Compute a deterministic content hash of the effective resolved child workflow (recursively),
/// after applying `env_overrides` to child `Shell` nodes and folding any active `root_bindings`
/// referenced by child `File`/`ImageInput` nodes.
///
/// Guards against cyclic subworkflow definitions via an active-ancestor set so recursion always
/// terminates.
pub fn effective_subworkflow_hash<R: WorkflowRepository + ?Sized>(
    repository: &R,
    workflow_name: &str,
    env_overrides: &[(String, String)],
    root_bindings: &OrderedMap<String, std::path::PathBuf>,
) -> Option<crate::engine::ContentHash> {
    let mut visiting = std::collections::BTreeSet::new();
    effective_subworkflow_hash_inner(repository, workflow_name, env_overrides, root_bindings, &mut visiting)
}

fn effective_subworkflow_hash_inner<R: WorkflowRepository + ?Sized>(
    repository: &R,
    workflow_name: &str,
    env_overrides: &[(String, String)],
    root_bindings: &OrderedMap<String, std::path::PathBuf>,
    visiting: &mut std::collections::BTreeSet<String>,
) -> Option<crate::engine::ContentHash> {
    if !visiting.insert(workflow_name.to_string()) {
        return None;
    }
    let result = (|| {
        let mut workflow = repository.load_workflow(workflow_name).ok()??;
        apply_child_env_overrides(&mut workflow, env_overrides);
        let revision = crate::orchestration::workflow_revision(&workflow).ok()?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(HASH_TAG_SUBWORKFLOW_EFFECTIVE_REVISION);
        hash_bytes_with_len(&mut hasher, revision.content_hash.as_str().as_bytes())?;

        let workflow_nodes: Vec<_> = workflow.graph.nodes().collect();
        let mut child_nodes = Vec::with_capacity(workflow_nodes.len());
        let mut child_roots: OrderedMap<String, std::path::PathBuf> = OrderedMap::new();
        for node in workflow_nodes {
            match workflow.node_config(node.id) {
                Some(crate::engine::workflow::NodeConfig::Subworkflow(config)) => {
                    child_nodes.push((node.id.0, config.workflow_name.clone()));
                }
                Some(
                    crate::engine::workflow::NodeConfig::File { allowed_roots, .. }
                    | crate::engine::workflow::NodeConfig::ImageInput { allowed_roots, .. },
                ) => {
                    let has_dynamic_root = allowed_roots.iter().any(|root_id| root_id.contains("{{"));
                    if has_dynamic_root {
                        for (root_id, path) in root_bindings {
                            if path.as_path() != std::path::Path::new(root_id) {
                                child_roots.insert(root_id.clone(), path.clone());
                            }
                        }
                    } else {
                        for root_id in allowed_roots {
                            if let Some(path) = root_bindings.get(root_id)
                                && path.as_path() != std::path::Path::new(root_id)
                            {
                                child_roots.insert(root_id.clone(), path.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for (root_id, path) in &child_roots {
            hasher.update(HASH_TAG_SUBWORKFLOW_CHILD_ROOT);
            hash_bytes_with_len(&mut hasher, root_id.as_bytes())?;
            hash_bytes_with_len(&mut hasher, path.as_os_str().as_encoded_bytes())?;
        }
        child_nodes.sort_by_key(|(node_id, _)| *node_id);
        for (node_id, child_name) in child_nodes {
            hasher.update(HASH_TAG_SUBWORKFLOW_CHILD_NODE);
            hasher.update(&node_id.to_le_bytes());
            hash_bytes_with_len(&mut hasher, child_name.as_bytes())?;
            match effective_subworkflow_hash_inner(repository, &child_name, env_overrides, root_bindings, visiting) {
                Some(nested_hash) => {
                    hasher.update(b"some");
                    hasher.update(&nested_hash.0);
                }
                None => {
                    hasher.update(b"none");
                }
            }
        }
        Some(crate::engine::ContentHash(*hasher.finalize().as_bytes()))
    })();
    visiting.remove(workflow_name);
    result
}

#[async_trait::async_trait]
impl<R> SubworkflowRunnerShell for RepositorySubworkflowRunnerShell<R>
where R: WorkflowRepository + Send + Sync + 'static
{
    fn effective_child_hash(&self, workflow_name: &str) -> Option<crate::engine::ContentHash> {
        effective_subworkflow_hash(self.repository.as_ref(), workflow_name, &self.env_overrides, &self.root_bindings)
    }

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
        if let Some(app_config) = &self.operation_pack_app_config {
            executor = executor.with_operation_pack_app_config(app_config.clone());
        }
        if let Some(store) = &self.operation_pack_store {
            executor = executor.with_operation_pack_store(store.clone());
        } else if let Some(local_authority) = &self.local_effect_authority {
            executor = executor.with_operation_pack_store(local_authority.store.clone());
        }
        let (child_run_id, steps) = if self.product_authority_required {
            let (allocated_run_id, context) = if let Some(local_authority) = &self.local_effect_authority {
                let child_run_id = local_authority
                    .store
                    .next_run_id()
                    .map_err(|_| super::SubworkflowExecutionError::ChildWorkflowExecutionFailed)?;
                let provider =
                    crate::headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow_with_roots(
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
