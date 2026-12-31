//! DAG executor — runs workflows in topological order.
//!
//! Two modes:
//!  - **Run**: async parallel execution of independent branches via tokio.
//!  - **Debug**: step-through, one node at a time, with pause after each.

use std::collections::BTreeMap;
use std::collections::HashMap;

use tracing::error;
use tracing::info;

use crate::agent_node;
use crate::agent_node::Adapter;
use crate::control_flow;
use crate::credentials::CredentialProvider;
use crate::credentials::EmptyCredentialProvider;
use crate::credentials::NodeCredentialRefs;
use crate::engine::child::SubworkflowRunnerShell;
use crate::engine::value::ContentHash;
use crate::engine::workflow::Node;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::PortId;
use crate::engine::workflow::Workflow;
use crate::expressions::ExpressionContext;
use crate::file_node::FileSystem;
use crate::http::HttpClient;
use crate::http::NativeHttpClient;
use crate::image_node::ImageIo;
use crate::image_node::LocalImageIo;

const SHELL_STDOUT_OUTPUT_INDEX: usize = 0;
const SHELL_STDERR_OUTPUT_INDEX: usize = 1;
const SHELL_EXIT_OUTPUT_INDEX: usize = 2;
const SHELL_STDIN_INPUT_LABEL: &str = "stdin";
const SHELL_COMMAND_FLAG: &str = "-c";
const UNKNOWN_EXIT_CODE: i32 = -1;
const SHELL_SUCCESS_EXIT_CODE: i32 = 0;
const PROCESS_TASK_FAILURE_DIAGNOSTIC: &str = "bounded local process task failed";
const SHELL_ARGUMENT_COUNT: usize = 2;
const CHOREGRAPH_NODE_PREFIX: &str = "lattice-node/";
const EFFECT_TRANSITION: &str = "ready->start";
const EFFECT_RESOURCE_FILE_PREFIX: &str = "lattice://file/";
const EFFECT_RESOURCE_PROCESS_PREFIX: &str = "lattice://process/";
const EFFECT_RESOURCE_NETWORK_PREFIX: &str = "lattice://network/";
const EFFECT_OPERATION_SHELL: &str = "lattice/shell";
const EFFECT_OPERATION_HTTP: &str = "lattice/http";
const EFFECT_OPERATION_FILE: &str = "lattice/file";
const EFFECT_OPERATION_TYPED: &str = "lattice/operation";
const EFFECT_OPERATION_PACK: &str = "lattice/operation_pack";
const EFFECT_OPERATION_AGENT: &str = "lattice/agent";
const EFFECT_ABILITY_PROCESS: &str = "process/execute";
const EFFECT_ABILITY_PROCESS_MUTATE: &str = "process/mutate";
const EFFECT_ABILITY_NETWORK: &str = "network/request";
const EFFECT_ABILITY_FILE_READ: &str = "file/read";
const EFFECT_ABILITY_FILE_WRITE: &str = "file/write";
const EFFECT_ABILITY_FILE_APPEND: &str = "file/append";
const EFFECT_ABILITY_AGENT: &str = "agent/execute";
const EFFECT_RESOURCE_AGENT_PREFIX: &str = "lattice://agent/";
const AUTHORIZED_FILE_ROOT_COUNT: usize = 1;
const BYTES_PER_KIBIBYTE: usize = 1_024;
const KIBIBYTES_PER_MEBIBYTE: usize = 1_024;
const AUTHORIZED_FILE_READ_LIMIT_MEBIBYTES: usize = 64;
const AUTHORIZED_FILE_READ_MAX_BYTES: usize = AUTHORIZED_FILE_READ_LIMIT_MEBIBYTES
    .saturating_mul(KIBIBYTES_PER_MEBIBYTE)
    .saturating_mul(BYTES_PER_KIBIBYTE);
const AUTHORIZED_EFFECT_BINDING_MISMATCH: &str = "authorized effect binding does not match the selected executor node";
const AUTHORIZED_EFFECT_REQUEST_MISMATCH: &str = "authorized effect request does not match the resolved adapter plan";
const AUTHORIZED_FILE_ROOT_MISMATCH: &str = "authorized file effects require one configured root identifier";
const AUTHORIZED_FILE_READ_UTF8_ERROR: &str = "authorized file read output is not valid UTF-8";
const AUTHORIZED_EFFECTFUL_NODE_REQUIRED: &str = "authorized execution requires an effectful node";
const AUTHORIZED_WORKFLOW_CONTEXT_REQUIRED: &str =
    "product effect execution requires a current Choregraph authority context";
const CHOREGRAPH_EXECUTION_FAILURE: &str = "Choregraph product execution failed";
const APPROVAL_REQUIRES_DURABLE_SHELL: &str = "approval nodes require the durable workflow approval shell";

mod branch_frontier;
mod cas;
mod checkpoint;
mod choice;
mod hashing;
mod mapping;
mod nodes;
mod operation;
pub mod progress;
mod shell;

pub(crate) use checkpoint::CheckpointInputVerificationError;
pub(crate) use checkpoint::CheckpointVerificationContext;
pub(crate) use checkpoint::admitted_runner_execution;
pub(super) use checkpoint::gather_inputs;
pub(super) use checkpoint::runner_step_state;
pub(crate) use checkpoint::verify_checkpoint_input_hashes;
use checkpoint::*;
pub(crate) use hashing::fold_runtime_node_input_hash;
pub(super) use hashing::input_values_hash;
pub use hashing::node_execution_cache_key;
pub use hashing::node_execution_cache_key_with_credentials;
pub(super) use hashing::node_execution_cache_key_with_expression_values;
pub(super) use mapping::choregraph_execution_error;
pub(super) use mapping::completed_step_result;
pub(super) use mapping::effect_operation;
pub(super) use mapping::expression_context_from_admitted_values;
pub(super) use mapping::expression_values_for_consumer;
pub(super) use mapping::failed_step_result;
use mapping::*;
pub use shell::ShellSpawnContext;

type LocalProcessConfig = crate::process::core::RuntimeConfig;
const HTTP_BODY_INPUT_LABEL: &str = "body";
const FILE_CONTENT_INPUT_LABEL: &str = "content";
const FILE_CONTENT_OUTPUT_INDEX: usize = 0;
const FILE_METADATA_OUTPUT_INDEX: usize = 1;
const FILE_BYTES_OUTPUT_INDEX: usize = 2;
const IMAGE_VALUE_OUTPUT_INDEX: usize = 0;
const IMAGE_METADATA_OUTPUT_INDEX: usize = 1;
const AGENT_TEXT_OUTPUT_INDEX: usize = 0;
const AGENT_JSON_OUTPUT_INDEX: usize = 1;
const AGENT_IMAGE_OUTPUT_INDEX: usize = 2;
const AGENT_ARTIFACT_OUTPUT_INDEX: usize = 3;
const AGENT_METADATA_OUTPUT_INDEX: usize = 4;
const HTTP_STATUS_OUTPUT_INDEX: usize = 0;
const HTTP_HEADERS_OUTPUT_INDEX: usize = 1;
const HTTP_BODY_OUTPUT_INDEX: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RunId(pub u64);

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "run:{}", self.0)
    }
}

/// Execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Run all independent branches in parallel.
    Run,
    /// Step through one node at a time.
    Debug,
}

/// Per-node execution status.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum NodeStatus {
    Pending,
    Running,
    Completed {
        outputs: HashMap<PortId, crate::engine::value::Value>,
        cached: bool,
    },
    Failed {
        error: String,
    },
    Skipped,
}

/// Observations of dispatch and the final admitted result of one node.
#[derive(Debug, Clone)]
pub enum NodeProgress {
    Started {
        node_id: crate::engine::workflow::NodeId,
    },
    Finished {
        node_id: crate::engine::workflow::NodeId,
        duration_millis: Option<u64>,
        result: StepResult,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StepResult {
    pub node_id: crate::engine::workflow::NodeId,
    pub status: NodeStatus,
    pub input_hash: ContentHash,
}

#[derive(Debug, Clone)]
pub struct ApprovalSuspensionPoint {
    pub node_id: crate::engine::workflow::NodeId,
    pub inputs: HashMap<PortId, crate::engine::value::Value>,
}

#[derive(Debug, Clone)]
pub struct ApprovalRunOutcome {
    pub run_id: RunId,
    pub results: Vec<StepResult>,
    pub suspension: Option<ApprovalSuspensionPoint>,
}

pub struct ApprovalResumeInput<'a> {
    pub workflow: &'a Workflow,
    pub cache: &'a HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
    pub context: &'a crate::engine::effect::execution::RunContext,
    pub checkpoint: &'a [StepResult],
    pub resumed_gate: crate::engine::workflow::NodeId,
    pub resumed_gate_outputs: &'a HashMap<PortId, crate::engine::value::Value>,
}

#[derive(Debug, Clone, Copy)]
struct ExecutionControl<'a> {
    checkpoint: &'a [StepResult],
    stop_at_approval: bool,
    resumed_gate: Option<crate::engine::workflow::NodeId>,
    resumed_gate_outputs: Option<&'a HashMap<PortId, crate::engine::value::Value>>,
}

impl ExecutionControl<'_> {
    const fn ordinary() -> Self {
        Self {
            checkpoint: &[],
            stop_at_approval: false,
            resumed_gate: None,
            resumed_gate_outputs: None,
        }
    }
}

struct RuntimeParts {
    credential_provider: Box<dyn CredentialProvider>,
    http_client: Box<dyn HttpClient>,
    file_system: Box<dyn FileSystem>,
    image_io: Box<dyn ImageIo>,
    agent_adapter: Box<dyn Adapter>,
    local_process: LocalProcessConfig,
}

pub(super) enum EffectExecution<'a> {
    Compatibility,
    Exact {
        binding: &'a crate::engine::effect::authority::IntentBinding,
        dispatch: &'a crate::engine::effect::dispatch::Shell,
    },
    Product(&'a std::sync::Arc<parking_lot::Mutex<crate::engine::effect::execution::Session>>),
}

pub(super) struct NodeExecution<'a> {
    pub(super) workflow: &'a Workflow,
    pub(super) node_id: crate::engine::workflow::NodeId,
    pub(super) inputs: &'a HashMap<PortId, crate::engine::value::Value>,
    pub(super) expression_context: &'a ExpressionContext,
    pub(super) input_hash: Option<ContentHash>,
    pub(super) parent_run_id: Option<RunId>,
    pub(super) effect: EffectExecution<'a>,
}

struct ConfiguredNodeExecution<'a> {
    workflow: &'a Workflow,
    node: &'a Node,
    node_id: crate::engine::workflow::NodeId,
    config: &'a NodeConfig,
    node_credentials: Option<&'a NodeCredentialRefs>,
    inputs: &'a HashMap<PortId, crate::engine::value::Value>,
    expression_context: &'a ExpressionContext,
    input_hash: ContentHash,
    parent_run_id: Option<RunId>,
    effect: EffectExecution<'a>,
}

/// Optional in-process shell step interceptor (used by `lattice pre-commit` to dispatch built-in
/// helper subcommands without spawning `sh -c` or re-execing `lattice`).
pub type InProcessShellHook = std::sync::Arc<
    dyn Fn(&str, Option<&str>, &HashMap<String, String>) -> Option<crate::agent_node::ProcessOutput> + Send + Sync,
>;

/// Optional pre-spawn hook invoked ONLY on a cache miss right before spawning an external shell
/// subprocess (never for skipped nodes, cache hits, or in-process built-in commands).
pub type PreSpawnShellHook = std::sync::Arc<
    dyn Fn(Option<&str>, &HashMap<String, String>) -> Result<Option<ShellSpawnContext>, String> + Send + Sync,
>;

/// Optional predicate identifying shell nodes whose pre-spawn hook and execution must be
/// serialized under a per-executor mutex (used to prevent concurrent shadow worktree races).
pub type ExclusiveShellPredicate = std::sync::Arc<dyn Fn(&HashMap<String, String>) -> bool + Send + Sync>;

/// Optional secondary node-result cache lookup consulted after the in-memory/local cache
/// (used by `lattice pre-commit` shared cross-worktree CAS).
pub type NodeCacheFallback =
    std::sync::Arc<dyn Fn(&ContentHash) -> Option<HashMap<PortId, crate::engine::value::Value>> + Send + Sync>;

/// The executor.
pub struct Executor {
    next_run_id: u64,
    credential_provider: std::sync::Arc<dyn CredentialProvider>,
    http_client: Box<dyn HttpClient>,
    file_system: Box<dyn FileSystem>,
    image_io: Box<dyn ImageIo>,
    agent_adapter: Box<dyn Adapter>,
    local_process: LocalProcessConfig,
    require_successful_shells: bool,
    subworkflow_runner_shell: Box<dyn SubworkflowRunnerShell>,
    cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cancellation_observed: std::sync::atomic::AtomicBool,
    pub(super) frontier_policy: lattice_core::scheduling::CapacityPolicy,
    frontier_conflicts: BTreeMap<u64, lattice_core::scheduling::ConflictState>,
    observed_completion_order: Vec<crate::engine::workflow::NodeId>,
    progress_sender: Option<progress::Sender>,
    typed_policy: Option<crate::workflow::decision::Runtime>,
    policy_decisions: parking_lot::Mutex<Vec<crate::workflow::decision::ledger::NodeRecord>>,
    in_process_shell_hook: Option<InProcessShellHook>,
    pre_spawn_shell_hook: Option<PreSpawnShellHook>,
    exclusive_shell_predicate: Option<ExclusiveShellPredicate>,
    exclusive_shell_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    shell_env_remove: Vec<String>,
    cache_fallback: Option<NodeCacheFallback>,
    failed_shell_outputs: parking_lot::Mutex<HashMap<crate::engine::workflow::NodeId, (String, String)>>,
    operation_pack_app_config: Option<crate::config::AppConfig>,
    operation_pack_store: Option<crate::store::Store>,
    cas_execution: cas::CasExecutionConfig,
}

// r[impl n8nclone.workflow_execution.image_input_nodes.production_io.default_executor]
fn default_image_io() -> Box<dyn ImageIo> {
    Box::<LocalImageIo>::default()
}

// r[impl n8nclone.workflow_execution.file_nodes.interface]
// r[impl n8nclone.workflow_execution.llm_operating_graph.scenario.production-file-effects]
fn default_file_system() -> Box<dyn FileSystem> {
    Box::new(crate::file_node::LocalFs)
}

// r[impl n8nclone.workflow_execution.agent_nodes.production_adapters.default_executor]
fn default_agent_adapter() -> Box<dyn Adapter> {
    Box::<agent_node::ProductionAdapter>::default()
}

fn default_subworkflow_runner_shell() -> Box<dyn SubworkflowRunnerShell> {
    Box::new(crate::engine::child::UnavailableSubworkflowRunnerShell)
}

impl Executor {
    fn with_components(components: RuntimeParts) -> Self {
        Self {
            next_run_id: 0,
            credential_provider: components.credential_provider.into(),
            http_client: components.http_client,
            file_system: components.file_system,
            image_io: components.image_io,
            agent_adapter: components.agent_adapter,
            local_process: components.local_process,
            require_successful_shells: false,
            subworkflow_runner_shell: default_subworkflow_runner_shell(),
            cancellation: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cancellation_observed: std::sync::atomic::AtomicBool::new(false),
            frontier_policy: crate::engine::frontier::serial_capacity_policy(),
            frontier_conflicts: BTreeMap::new(),
            observed_completion_order: Vec::new(),
            progress_sender: None,
            typed_policy: None,
            policy_decisions: parking_lot::Mutex::new(Vec::new()),
            in_process_shell_hook: None,
            pre_spawn_shell_hook: None,
            exclusive_shell_predicate: None,
            exclusive_shell_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            shell_env_remove: Vec::new(),
            cache_fallback: None,
            failed_shell_outputs: parking_lot::Mutex::new(HashMap::new()),
            operation_pack_app_config: None,
            operation_pack_store: None,
            cas_execution: cas::CasExecutionConfig::disabled(),
        }
    }

    pub fn new() -> Self {
        Self::with_components(RuntimeParts {
            credential_provider: Box::<EmptyCredentialProvider>::default(),
            http_client: Box::<NativeHttpClient>::default(),
            file_system: default_file_system(),
            image_io: default_image_io(),
            agent_adapter: default_agent_adapter(),
            local_process: LocalProcessConfig::default(),
        })
    }

    pub fn new_with_credential_provider(credential_provider: Box<dyn CredentialProvider>) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider,
            http_client: Box::<NativeHttpClient>::default(),
            file_system: default_file_system(),
            image_io: default_image_io(),
            agent_adapter: default_agent_adapter(),
            local_process: LocalProcessConfig::default(),
        })
    }

    // r[impl n8nclone.workflow_execution.agent_nodes.production_adapters.config]
    pub fn new_with_agent_runtime_config(agent_runtime: crate::agent_node::RuntimeOptions) -> Self {
        let credential_env_keys: Vec<String> = agent_runtime
            .openai_compatible
            .values()
            .filter_map(|runtime| runtime.api_key_env.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let credential_provider =
            crate::credentials::EnvironmentCredentialProvider::from_current_env(&credential_env_keys);
        let local_process = agent_runtime.local_process.clone();
        Self::with_components(RuntimeParts {
            credential_provider: Box::new(credential_provider),
            http_client: Box::<NativeHttpClient>::default(),
            file_system: default_file_system(),
            image_io: default_image_io(),
            agent_adapter: Box::new(agent_node::ProductionAdapter::new(agent_runtime)),
            local_process,
        })
    }

    pub fn new_with_http_client(http_client: Box<dyn HttpClient>) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider: Box::<EmptyCredentialProvider>::default(),
            http_client,
            file_system: default_file_system(),
            image_io: default_image_io(),
            agent_adapter: default_agent_adapter(),
            local_process: LocalProcessConfig::default(),
        })
    }

    pub fn new_with_file_system(file_system: Box<dyn FileSystem>) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider: Box::<EmptyCredentialProvider>::default(),
            http_client: Box::<NativeHttpClient>::default(),
            file_system,
            image_io: default_image_io(),
            agent_adapter: default_agent_adapter(),
            local_process: LocalProcessConfig::default(),
        })
    }

    pub fn new_with_image_io(image_io: Box<dyn ImageIo>) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider: Box::<EmptyCredentialProvider>::default(),
            http_client: Box::<NativeHttpClient>::default(),
            file_system: default_file_system(),
            image_io,
            agent_adapter: default_agent_adapter(),
            local_process: LocalProcessConfig::default(),
        })
    }

    pub fn new_with_agent_adapter(agent_adapter: Box<dyn Adapter>) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider: Box::<EmptyCredentialProvider>::default(),
            http_client: Box::<NativeHttpClient>::default(),
            file_system: default_file_system(),
            image_io: default_image_io(),
            agent_adapter,
            local_process: LocalProcessConfig::default(),
        })
    }

    pub fn new_with_subworkflow_runner_shell(subworkflow_runner_shell: Box<dyn SubworkflowRunnerShell>) -> Self {
        Self::new().with_subworkflow_runner_shell(subworkflow_runner_shell)
    }

    pub fn with_subworkflow_runner_shell(mut self, subworkflow_runner_shell: Box<dyn SubworkflowRunnerShell>) -> Self {
        self.subworkflow_runner_shell = subworkflow_runner_shell;
        self
    }

    pub fn with_credential_provider(mut self, provider: Box<dyn CredentialProvider>) -> Self {
        self.credential_provider = provider.into();
        self
    }

    pub fn with_cancellation(mut self, cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub fn with_progress_sender(mut self, sender: progress::Sender) -> Self {
        self.progress_sender = Some(sender);
        self
    }

    /// Binds enabled typed policy profiles to their declared Condition nodes (Lattice #23).
    // r[impl lattice.typed_policy.route]
    #[must_use]
    pub fn with_typed_policy(mut self, runtime: crate::workflow::decision::Runtime) -> Self {
        self.typed_policy = Some(runtime);
        self
    }

    /// Drains the typed policy decisions made since the last call, for durable persistence.
    pub fn take_policy_decisions(&self) -> Vec<crate::workflow::decision::ledger::NodeRecord> {
        std::mem::take(&mut *self.policy_decisions.lock())
    }

    /// Installs an optional in-process interceptor for built-in shell commands.
    #[must_use]
    pub fn with_in_process_shell_hook(mut self, hook: InProcessShellHook) -> Self {
        self.in_process_shell_hook = Some(hook);
        self
    }

    /// Installs an optional pre-spawn hook invoked ONLY on a cache miss right before spawning
    /// an external shell subprocess (used for lazy on-demand shadow worktree sync).
    #[must_use]
    pub fn with_pre_spawn_shell_hook(mut self, hook: PreSpawnShellHook) -> Self {
        self.pre_spawn_shell_hook = Some(hook);
        self
    }

    /// Installs an optional predicate identifying shell nodes whose pre-spawn hook and execution
    /// must be serialized (non-matching nodes continue running in full parallel).
    #[must_use]
    pub fn with_exclusive_shell_predicate(mut self, predicate: ExclusiveShellPredicate) -> Self {
        self.exclusive_shell_predicate = Some(predicate);
        self
    }

    /// Configures ambient environment variable names to scrub from spawned shell subprocesses
    /// unless explicitly present in the node's environment map (used for daemon isolation).
    #[must_use]
    pub fn with_shell_env_remove(mut self, keys: Vec<String>) -> Self {
        self.shell_env_remove = keys;
        self
    }

    /// Installs an optional fallback node-output cache consulted after the primary cache map.
    #[must_use]
    pub fn with_cache_fallback(mut self, fallback: NodeCacheFallback) -> Self {
        self.cache_fallback = Some(fallback);
        self
    }

    pub(crate) fn lookup_cache_fallback(
        &self,
        key: &ContentHash,
    ) -> Option<HashMap<PortId, crate::engine::value::Value>> {
        self.cache_fallback.as_ref().and_then(|lookup| lookup(key))
    }

    /// Returns true when caching is disabled for `node_id` (either via `cache_policy = "disabled"`
    /// or for `mantle.workspace` operations whose cache key does not hash external workspace
    /// files).
    pub(crate) fn node_cache_disabled(workflow: &Workflow, node_id: crate::engine::workflow::NodeId) -> bool {
        let is_policy_disabled = workflow
            .node_runner_settings(node_id)
            .is_some_and(|settings| settings.cache_policy.eq_ignore_ascii_case("disabled"));
        let is_mantle_operation = matches!(
            workflow.node_config(node_id),
            Some(NodeConfig::Operation(plan)) if crate::operation::runtime::mantle::uses_runtime(plan)
        );
        let is_operation_pack = matches!(workflow.node_config(node_id), Some(NodeConfig::OperationPack(_)));
        is_policy_disabled || is_mantle_operation || is_operation_pack
    }

    pub fn with_operation_pack_app_config(mut self, app_config: crate::config::AppConfig) -> Self {
        self.operation_pack_app_config = Some(app_config);
        self
    }

    #[must_use]
    pub fn operation_pack_app_config(&self) -> Option<&crate::config::AppConfig> {
        self.operation_pack_app_config.as_ref()
    }

    pub fn with_operation_pack_store(mut self, store: crate::store::Store) -> Self {
        self.operation_pack_store = Some(store);
        self
    }

    /// Drains redacted `(stdout, stderr)` captured from shell nodes that failed
    /// `require_successful_shells`.
    pub fn take_failed_shell_outputs(&self) -> HashMap<crate::engine::workflow::NodeId, (String, String)> {
        std::mem::take(&mut *self.failed_shell_outputs.lock())
    }

    pub(crate) fn progress_sender(&self) -> Option<progress::Sender> {
        self.progress_sender.clone()
    }

    // r[impl lattice.workflow_interchange.shell_success]
    pub fn with_required_shell_success(mut self) -> Self {
        self.require_successful_shells = true;
        self
    }

    pub fn with_frontier_policy(
        mut self,
        policy: lattice_core::scheduling::CapacityPolicy,
    ) -> Result<Self, lattice_core::scheduling::PolicyError> {
        lattice_core::scheduling::validate_policy(&policy)?;
        self.frontier_policy = policy;
        Ok(self)
    }

    pub fn with_resolved_resource_alias(
        mut self,
        node_id: crate::engine::workflow::NodeId,
        alias: impl Into<String>,
    ) -> Result<Self, &'static str> {
        let alias = alias.into();
        if alias.trim().is_empty() {
            return Err("resource alias must not be empty");
        }
        self.frontier_conflicts.insert(node_id.0, lattice_core::scheduling::ConflictState::Resolved(alias));
        Ok(self)
    }

    // r[impl lattice.workflow_execution.ready_frontier.determinism]
    pub fn observed_completion_order(&self) -> &[crate::engine::workflow::NodeId] {
        &self.observed_completion_order
    }

    pub fn frontier_policy_identity(&self) -> Result<String, serde_json::Error> {
        crate::engine::frontier::capacity_policy_identity(&self.frontier_policy)
    }

    pub(super) fn cancellation_requested(&self) -> bool {
        self.cancellation.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn cancellation_observed(&self) -> bool {
        self.cancellation_observed.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn effective_frontier_conflict(
        &self,
        workflow: &Workflow,
        node_id: crate::engine::workflow::NodeId,
    ) -> Option<lattice_core::scheduling::ConflictState> {
        if let Some(explicit) = self.frontier_conflicts.get(&node_id.0) {
            return Some(explicit.clone());
        }
        if matches!(workflow.node_config(node_id), Some(NodeConfig::Shell { .. })) {
            return Some(lattice_core::scheduling::ConflictState::Resolved(format!("shell:node:{}", node_id.0)));
        }
        None
    }

    pub fn new_with_clients(
        credential_provider: Box<dyn CredentialProvider>,
        http_client: Box<dyn HttpClient>,
        file_system: Box<dyn FileSystem>,
    ) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider,
            http_client,
            file_system,
            image_io: default_image_io(),
            agent_adapter: default_agent_adapter(),
            local_process: LocalProcessConfig::default(),
        })
    }

    pub fn new_with_runtime_clients(
        credential_provider: Box<dyn CredentialProvider>,
        http_client: Box<dyn HttpClient>,
        file_system: Box<dyn FileSystem>,
        image_io: Box<dyn ImageIo>,
        agent_adapter: Box<dyn Adapter>,
    ) -> Self {
        Self::with_components(RuntimeParts {
            credential_provider,
            http_client,
            file_system,
            image_io,
            agent_adapter,
            local_process: LocalProcessConfig::default(),
        })
    }

    /// Execute a single node through the compatibility adapter surface.
    ///
    /// Product effect execution must use [`Self::execute_authorized_node`].
    pub async fn execute_node(
        &self,
        workflow: &Workflow,
        node_id: crate::engine::workflow::NodeId,
        inputs: &HashMap<PortId, crate::engine::value::Value>,
    ) -> StepResult {
        self.execute_node_with_expression_context(NodeExecution {
            workflow,
            node_id,
            inputs,
            expression_context: &ExpressionContext::new(HashMap::new()),
            input_hash: None,
            parent_run_id: None,
            effect: EffectExecution::Compatibility,
        })
        .await
    }

    // r[impl lattice.choregraph_effect_authority.binding]
    // r[impl lattice.choregraph_effect_authority.adapters]
    /// Execute one effectful node through its exact Choregraph V2 binding.
    pub async fn execute_authorized_node(
        &self,
        workflow: &Workflow,
        node_id: crate::engine::workflow::NodeId,
        inputs: &HashMap<PortId, crate::engine::value::Value>,
        binding: &crate::engine::effect::authority::IntentBinding,
        dispatch: &crate::engine::effect::dispatch::Shell,
    ) -> StepResult {
        if workflow.node_config(node_id).and_then(effect_operation).is_none() {
            return StepResult {
                node_id,
                status: NodeStatus::Failed {
                    error: AUTHORIZED_EFFECTFUL_NODE_REQUIRED.to_owned(),
                },
                input_hash: input_values_hash(inputs),
            };
        }
        self.execute_node_with_expression_context(NodeExecution {
            workflow,
            node_id,
            inputs,
            expression_context: &ExpressionContext::new(HashMap::new()),
            input_hash: None,
            parent_run_id: None,
            effect: EffectExecution::Exact { binding, dispatch },
        })
        .await
    }

    pub(super) async fn execute_node_with_expression_context(&self, execution: NodeExecution<'_>) -> StepResult {
        let NodeExecution {
            workflow,
            node_id,
            inputs,
            expression_context,
            input_hash: precomputed_input_hash,
            parent_run_id,
            effect,
        } = execution;
        let Some(node) = workflow.graph.node(node_id) else {
            return failed_step_result(node_id, ContentHash::from_bytes(b""), "node not found in graph");
        };

        let fallback_input_hash = precomputed_input_hash.unwrap_or_else(|| input_values_hash(inputs));

        let Some(config) = workflow.node_config(node_id) else {
            return failed_step_result(
                node_id,
                fallback_input_hash,
                format!("no config for node {:?} '{}'", node_id, node.label),
            );
        };
        let node_credentials = workflow.node_credentials(node_id);
        let input_hash = precomputed_input_hash.unwrap_or_else(|| {
            let key = node_execution_cache_key_with_credentials(node_id, config, node_credentials, inputs);
            let dispatch = match &effect {
                EffectExecution::Product(session) => Some(session.lock().dispatch_handle()),
                EffectExecution::Exact { .. } | EffectExecution::Compatibility => None,
            };
            fold_runtime_node_input_hash(
                config,
                key,
                Some(expression_context),
                |child_name| self.subworkflow_runner_shell.effective_child_hash(child_name),
                |root_id| match &effect {
                    EffectExecution::Exact { dispatch, .. } => {
                        dispatch.root_path(root_id).map(std::path::Path::to_path_buf)
                    }
                    EffectExecution::Product(_) => {
                        dispatch.as_ref().and_then(|d| d.root_path(root_id)).map(std::path::Path::to_path_buf)
                    }
                    EffectExecution::Compatibility => None,
                },
            )
        });
        // r[impl lattice.graph_construction.authority]
        if matches!(&effect, EffectExecution::Compatibility)
            && (workflow.construction_profile
                || crate::authoring::construction::has_retained_construction_lineage(workflow))
        {
            return failed_step_result(node_id, input_hash, "construction effects require admitted authority");
        }
        if let EffectExecution::Exact { binding, .. } = &effect
            && !authorized_binding_matches_node(binding, node_id, config)
        {
            return failed_step_result(node_id, input_hash, AUTHORIZED_EFFECT_BINDING_MISMATCH);
        }

        if let Some(step) = self
            .decide_bound_node(choice::Step {
                workflow,
                node,
                config,
                inputs,
                input_hash,
            })
            .await
        {
            return step;
        }

        info!(node = %node.label, "executing node");

        self.execute_configured_node(ConfiguredNodeExecution {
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
        })
        .await
        .unwrap_or_else(|error| failed_step_result(node_id, input_hash, error))
    }

    /// Run the full workflow through the explicit compatibility adapter surface.
    ///
    /// Product entry points must use [`Self::run_authorized`].
    pub async fn run(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
    ) -> (RunId, Vec<StepResult>) {
        self.run_with_bound_inputs(workflow, cache, &HashMap::new(), None).await
    }

    // r[impl lattice.choregraph_effect_authority.binding]
    // r[impl lattice.choregraph_effect_authority.denial]
    /// Run a product workflow through one run-scoped Choregraph authority context.
    pub async fn run_authorized(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
        context: &crate::engine::effect::execution::RunContext,
    ) -> (RunId, Vec<StepResult>) {
        self.run_with_bound_inputs(workflow, cache, &HashMap::new(), Some(context)).await
    }

    pub async fn run_authorized_until_approval(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
        context: &crate::engine::effect::execution::RunContext,
    ) -> ApprovalRunOutcome {
        self.run_with_bound_inputs_control(workflow, cache, &HashMap::new(), Some(context), ExecutionControl {
            checkpoint: &[],
            stop_at_approval: true,
            resumed_gate: None,
            resumed_gate_outputs: None,
        })
        .await
    }

    pub async fn resume_authorized_after_approval(&mut self, input: ApprovalResumeInput<'_>) -> ApprovalRunOutcome {
        self.run_with_bound_inputs_control(
            input.workflow,
            input.cache,
            &HashMap::new(),
            Some(input.context),
            ExecutionControl {
                checkpoint: input.checkpoint,
                stop_at_approval: true,
                resumed_gate: Some(input.resumed_gate),
                resumed_gate_outputs: Some(input.resumed_gate_outputs),
            },
        )
        .await
    }

    pub async fn run_with_named_inputs(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
        named_inputs: &BTreeMap<String, crate::engine::value::Value>,
    ) -> Result<(RunId, Vec<StepResult>), crate::engine::child::SubworkflowExecutionError> {
        let bound_inputs = crate::engine::child::bind_named_inputs(workflow, named_inputs)?;
        Ok(self.run_with_bound_inputs(workflow, cache, &bound_inputs, None).await)
    }

    pub(crate) fn runtime_node_cache_key(
        &self,
        workflow: &Workflow,
        node_id: crate::engine::workflow::NodeId,
        key: ContentHash,
        expression_context: Option<&ExpressionContext>,
        product_session: Option<&std::sync::Arc<parking_lot::Mutex<crate::engine::effect::execution::Session>>>,
    ) -> ContentHash {
        let Some(config) = workflow.node_config(node_id) else {
            return key;
        };
        let dispatch = product_session.map(|session| session.lock().dispatch_handle());
        fold_runtime_node_input_hash(
            config,
            key,
            expression_context,
            |child_name| self.subworkflow_runner_shell.effective_child_hash(child_name),
            |root_id| dispatch.as_ref().and_then(|d| d.root_path(root_id)).map(std::path::Path::to_path_buf),
        )
    }

    pub async fn run_authorized_with_named_inputs(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
        named_inputs: &BTreeMap<String, crate::engine::value::Value>,
        context: &crate::engine::effect::execution::RunContext,
    ) -> Result<(RunId, Vec<StepResult>), crate::engine::child::SubworkflowExecutionError> {
        let bound_inputs = crate::engine::child::bind_named_inputs(workflow, named_inputs)?;
        Ok(self.run_with_bound_inputs(workflow, cache, &bound_inputs, Some(context)).await)
    }

    async fn run_with_bound_inputs(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
        bound_inputs: &HashMap<PortId, crate::engine::value::Value>,
        product_context: Option<&crate::engine::effect::execution::RunContext>,
    ) -> (RunId, Vec<StepResult>) {
        let outcome = self
            .run_with_bound_inputs_control(workflow, cache, bound_inputs, product_context, ExecutionControl::ordinary())
            .await;
        (outcome.run_id, outcome.results)
    }

    async fn run_with_bound_inputs_control(
        &mut self,
        workflow: &Workflow,
        cache: &HashMap<ContentHash, HashMap<PortId, crate::engine::value::Value>>,
        bound_inputs: &HashMap<PortId, crate::engine::value::Value>,
        product_context: Option<&crate::engine::effect::execution::RunContext>,
        control: ExecutionControl<'_>,
    ) -> ApprovalRunOutcome {
        self.observed_completion_order.clear();
        self.cancellation_observed.store(false, std::sync::atomic::Ordering::Release);
        let run_id = RunId(self.next_run_id);
        self.next_run_id = self.next_run_id.saturating_add(1);
        let product_session = match product_context {
            Some(context) => {
                let session = if control.checkpoint.is_empty() {
                    crate::engine::effect::execution::Session::new(workflow, context)
                } else {
                    crate::engine::effect::execution::Session::new_with_checkpoint(
                        workflow,
                        context,
                        control.checkpoint,
                    )
                };
                match session {
                    Ok(session) => Some(std::sync::Arc::new(parking_lot::Mutex::new(session))),
                    Err(error) => {
                        let diagnostic = choregraph_execution_error(error);
                        return ApprovalRunOutcome {
                            run_id,
                            results: failed_product_run(workflow, &diagnostic),
                            suspension: None,
                        };
                    }
                }
            }
            None => None,
        };

        let (runner_plan, topo) = match admitted_runner_execution(workflow) {
            Some(admitted) => admitted,
            None => {
                error!("workflow failed shared graph admission, cannot execute");
                return ApprovalRunOutcome {
                    run_id,
                    results: Vec::new(),
                    suspension: None,
                };
            }
        };

        info!(run = %run_id, nodes = topo.len(), "starting workflow execution");

        let has_approval_gate =
            topo.iter().any(|node_id| matches!(workflow.node_config(*node_id), Some(NodeConfig::Approval(_))));
        let has_condition =
            topo.iter().any(|node_id| matches!(workflow.node_config(*node_id), Some(NodeConfig::Condition(_))));
        let has_settled_merge = topo.iter().any(|node_id| {
            matches!(
                workflow.node_config(*node_id),
                Some(NodeConfig::Merge(config)) if config.policy == control_flow::MergePolicy::Settled
            )
        });
        if (!control.stop_at_approval || !has_approval_gate)
            && !has_condition
            && !has_settled_merge
            && control.checkpoint.is_empty()
        {
            let outcome = crate::engine::frontier::runtime::run(crate::engine::frontier::runtime::RunRequest {
                executor: self,
                workflow,
                cache,
                bound_inputs,
                run_id,
                runner_plan: &runner_plan,
                canonical_order: &topo,
                product_session: product_session.clone(),
            })
            .await;
            self.observed_completion_order = outcome.observed_completion_order;
            info!(run = %run_id, steps = outcome.results.len(), "workflow frontier execution complete");
            return ApprovalRunOutcome {
                run_id,
                results: outcome.results,
                suspension: None,
            };
        }

        let branch_outcome = branch_frontier::run(branch_frontier::BranchFrontierRequest {
            executor: self,
            workflow,
            cache,
            bound_inputs,
            run_id,
            runner_plan: &runner_plan,
            topo: &topo,
            product_session,
            control,
        })
        .await;
        self.observed_completion_order = branch_outcome.observed_completion_order;
        branch_outcome.outcome
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}

fn emit_finished_progress(progress: Option<&progress::Sender>, step: &StepResult, duration_millis: Option<u64>) {
    if let Some(sender) = progress
        && let Err(fault) = sender.send(NodeProgress::Finished {
            node_id: step.node_id,
            duration_millis,
            result: step.clone(),
        })
    {
        error!(node = ?step.node_id, ?fault, "executor finish observation incomplete");
    }
}

fn failed_product_run(workflow: &Workflow, diagnostic: &str) -> Vec<StepResult> {
    workflow
        .graph
        .nodes()
        .map(|node| failed_product_step(node.id, ContentHash::from_bytes(b""), diagnostic))
        .collect()
}

pub(super) fn failed_product_step(
    node_id: crate::engine::workflow::NodeId,
    input_hash: ContentHash,
    diagnostic: &str,
) -> StepResult {
    StepResult {
        node_id,
        status: NodeStatus::Failed {
            error: diagnostic.to_owned(),
        },
        input_hash,
    }
}

#[must_use]
pub fn authority_context_required_diagnostic() -> &'static str {
    AUTHORIZED_WORKFLOW_CONTEXT_REQUIRED
}
