# Canonical reusable Nickel contract library for Lattice workflow authoring.
#
# Matches the portable workflow schema accepted by `lattice import` /
# `lattice::workflow_format::load_workflow_nickel_file`.
#
# Usage:
#   let W = import "path/to/lattice/contracts/workflow.ncl" in
#   {
#     meta = { name = "my-dag", description = "..." },
#     nodes = [ ... ],
#     edges = [ ... ],
#     configs = [ W.shell_config 0 "echo ok" ],
#   } | W.Workflow

{
  Port = {
    id | Number,
    label | String,
    type_tag | String,
  },

  Node = {
    id | Number,
    label | String,
    x | Number | default = 0,
    y | Number | default = 0,
    input_ports | Array Port | default = [],
    output_ports | Array Port | default = [],
  },

  Edge = {
    source | Number,
    target | Number,
  },

  EnvVar = {
    key | String,
    value | String,
  },

  SecretEnvVar = {
    name | String,
    provider | String,
    key | String,
    field | Array String | default = [],
    value | optional | Dyn,
  },

  ConditionBranch = {
    label | String,
    predicate | String,
  },

  SubworkflowInputMapping = {
    parent_input | String,
    child_input | String,
  },

  SubworkflowOutputMapping = {
    child_output | String,
    parent_output | String,
  },

  ApprovalAuthority = {
    profile | String,
    local_actors | Array String,
    accepted_abilities | Array String,
    prohibit_self_approval | Bool,
    delegated_policy_reference | Dyn,
  },

  ApprovalExpiry = {
    decision_ttl_millis | Number,
    resume_ttl_millis | Number,
    approval_must_be_fresh_at_resume | Bool,
    clock_source | String,
  },

  ApprovalReason = {
    required | Bool,
    identity_bound | Bool,
    max_bytes | Number,
  },

  ApprovalResumeValue = {
    name | String,
    type_tag | String,
  },

  ApprovalResume = {
    values | Array ApprovalResumeValue,
    credential_bindings | Array String,
  },

  ApprovalTerminal = {
    on_rejection | String,
    on_expiry | String,
  },

  ApprovalNodeConfig = {
    gate_id | String,
    safe_summary | String,
    selected_input_ports | Array String,
    required_artifacts | Array String,
    authority | ApprovalAuthority,
    expiry | ApprovalExpiry,
    reason | ApprovalReason,
    resume | ApprovalResume,
    terminal | ApprovalTerminal,
    required_non_claims | Array String,
  },

  OperationBounds = {
    timeout_seconds | Number,
    input_bytes | Number,
    output_bytes | Number,
    artifact_bytes | Number,
  },

  OperationField = {
    name | String,
    value_type | String,
    required | Bool,
    max_bytes | Number,
  },

  OperationRecord = {
    fields | Array OperationField,
    deny_unknown_fields | Bool,
  },

  OperationRuntime = {
    kind | String,
    key | String,
    executor_identity | String,
    executable_path | String,
    available | Bool,
    maximum_bounds | OperationBounds,
  },

  OperationBackendResources = {
    memory_bytes | Number,
    storage_bytes | Number,
    cpu_milliseconds | Number,
    wall_milliseconds | Number,
  },

  OperationExecutionRequirements = {
    format | String,
    filesystem | String,
    network | String,
    process | String,
    terminal | String,
    peripheral | String,
    persistence | String,
    isolation | String,
    resources | OperationBackendResources,
  },

  OperationBackendRoute = {
    schema | String,
    planner_cohort | String,
    planner_schema | String,
    planner_plan_identity | String,
    requirement_profile_identity | String,
    backend_class | String,
    backend_identity | String,
    adapter_identity | String,
    application_host_binding_identity | String,
    runtime_authority_identity | String,
    credential_reference_identity | String,
    effect_permission_identity | String,
    budget_identity | String,
    resource_profile_identity | String,
    enforcement_profile_identity | String,
    persistence_policy_identity | String,
    recovery_policy_identity | String,
    policy_identity | String,
    resources | OperationBackendResources,
  },

  OperationSecretRef = {
    provider | String,
    key | String,
    field | optional | String,
  },

  OperationPlan = {
    schema | String,
    identity | String,
    catalog_identity | String,
    type_id | String,
    type_revision | String,
    instance_id | String,
    instance_identity | String,
    method | String,
    method_identity | String,
    arguments | { _ | Dyn },
    arguments_identity | String,
    output_contract | OperationRecord,
    output_contract_identity | String,
    runtime | OperationRuntime,
    execution_requirements | OperationExecutionRequirements,
    backend_route | OperationBackendRoute,
    capabilities | Array String,
    target | { _ | Dyn },
    credentials | { _ | OperationSecretRef },
    bounds | OperationBounds,
    required_non_claims | Array String,
  },

  MantleOperationSpec = {
    method | String,
    repository_root | String,
    arguments | { _ | Dyn } | default = {},
    store_dir | optional | String,
    state_dir | optional | String,
    allow_mutation | Bool | default = false,
  },

  RetryPolicy = {
    max_attempts | Number,
    initial_interval_ms | Number,
    backoff_coefficient | Number,
    max_interval_ms | Number,
    jitter | Bool,
    non_retryable_error_codes | Array String | default = [],
  },

  ScatterPolicy = {
    max_parallel | Number,
    max_items | Number,
    require_disjoint_scopes | Bool,
  },

  LifecycleHookSpec = {
    name | String,
    event | String,
    command | String,
    timeout_secs | Number,
    allow_on_replay | Bool | default = false,
  },

  MatrixItem = {
    key | String,
    value | String,
    env | Array EnvVar | default = [],
  },

  MatrixFanout = {
    name | String,
    items | Array MatrixItem,
    command | String,
    item_env_var | String | default = "MATRIX_ITEM",
    item_key_env_var | String | default = "MATRIX_KEY",
    cwd | Array String | default = [],
    env | Array EnvVar | default = [],
    secret_env | Array SecretEnvVar | default = [],
    timeout_secs | Number | default = 60,
    pipe_stdin | Bool | default = false,
    cache_policy | String | default = "",
    upstream_source_port | optional | Number,
    downstream_target_port | optional | Number,
    join_label | optional | String,
  },

  ConstructionRuntimeBinding = {
    runtime_artifact | String,
    shell_path | String,
    shell_artifact | String,
    shell_implementation | String,
  },

  NodeConfig = {
    node_id | Number,
    kind | String,
    runtime_kind | String | default = "",
    runtime_key | String | default = "",
    effect_policy | String | default = "",
    cache_policy | String | default = "",
    retry_policy | String | default = "",
    artifact_policy | String | default = "",
    command | String | default = "",
    cwd | Array String | default = [],
    env | Array EnvVar | default = [],
    secret_env | Array SecretEnvVar | default = [],
    http_method | String | default = "",
    url | String | default = "",
    headers | Array EnvVar | default = [],
    body | Array String | default = [],
    file_operation | String | default = "",
    file_path | String | default = "",
    file_content | Array String | default = [],
    overwrite | Bool | default = false,
    allowed_roots | Array String | default = [],
    image_path | String | default = "",
    image_allowed_roots | Array String | default = [],
    image_max_bytes | Number | default = 0,
    agent_target | String | default = "",
    agent_prompt | String | default = "",
    agent_prompt_file | Array String | default = [],
    agent_output_mode | String | default = "",
    agent_model_hint | Array String | default = [],
    agent_tool_policy | String | default = "",
    agent_context_refs | Array String | default = [],
    agent_cwd | Array String | default = [],
    agent_session | Array String | default = [],
    condition_branches | Array ConditionBranch | default = [],
    merge_policy | String | default = "",
    merge_required_inputs | Array String | default = [],
    subworkflow_name | String | default = "",
    subworkflow_input_mappings | Array SubworkflowInputMapping | default = [],
    subworkflow_output_mappings | Array SubworkflowOutputMapping | default = [],
    approval | Array ApprovalNodeConfig | default = [],
    operation_plan | Array OperationPlan | default = [],
    mantle_operation | optional | MantleOperationSpec,
    timeout_secs | Number | default = 60,
    pipe_stdin | Bool | default = true,
    retry | optional | RetryPolicy,
    heartbeat_timeout_secs | optional | Number,
    task_queue | optional | String,
    compensate_command | optional | String,
    scatter | optional | ScatterPolicy,
  },

  TriggerInputBinding = {
    input_label | String,
    source_kind | String,
    source_name | String,
    type_tag | String,
    required | Bool,
  },

  Trigger = {
    id | String,
    workflow_name | String,
    enabled | Bool,
    kind | String,
    webhook_method | String,
    webhook_path | String,
    webhook_content_types | Array String,
    auth_kind | String,
    auth_provider | String,
    auth_key | String,
    auth_field | Array String | default = [],
    auth_header | String,
    schedule_interval_secs | Number,
    schedule_next_run_epoch_ms | Number,
    schedule_missed_run_policy | String,
    input_bindings | Array TriggerInputBinding,
    overlap_policy | String,
    idempotency_policy | String,
    idempotency_json_pointer | String,
  },

  Meta = {
    name | String,
    description | String,
    created | String | default = "1970-01-01T00:00:00+00:00",
    modified | String | default = "1970-01-01T00:00:00+00:00",
  },

  Workflow = {
    meta | Meta,
    nodes | Array Node,
    edges | Array Edge,
    configs | Array NodeConfig,
    triggers | Array Trigger | default = [],
    hooks | Array LifecycleHookSpec | default = [],
    matrix_fanouts | Array MatrixFanout | default = [],
  },

  WorkflowWithControls = Workflow & {
    control_dependencies | Array Edge | default = [],
    construction_profile | Bool | default = false,
    construction_runtime | optional | ConstructionRuntimeBinding,
  },

  SignalSpec = {
    name | String,
    required_keys | Array String | default = [],
    max_payload_bytes | Number,
  },

  ContinueAsNewPolicy = {
    max_generations | Number,
    require_operator_approval | Bool,
  },

  WorkflowWithTemporal = WorkflowWithControls & {
    signals | Array SignalSpec | default = [],
    continue_as_new | optional | ContinueAsNewPolicy,
  },

  # Reusable node configuration constructors that rely on `NodeConfig` defaults.
  # Leaving `runtime_kind` and `runtime_key` at their `""` defaults lets Lattice
  # resolve each node kind's canonical built-in runtime binding on import.
  shell_config = fun id cmd =>
    {
      node_id = id,
      kind = "shell",
      command = cmd,
      timeout_secs = 60,
      pipe_stdin = true,
    },

  condition_config = fun id branches =>
    {
      node_id = id,
      kind = "condition",
      condition_branches = branches,
    },

  merge_config = fun id policy required_inputs =>
    {
      node_id = id,
      kind = "merge",
      merge_policy = policy,
      merge_required_inputs = required_inputs,
    },

  subworkflow_config = fun id wf_name in_mappings out_mappings =>
    {
      node_id = id,
      kind = "subworkflow",
      subworkflow_name = wf_name,
      subworkflow_input_mappings = in_mappings,
      subworkflow_output_mappings = out_mappings,
    },

  # Typed, authority-audited Mantle operation node constructors (`mantle.workspace`).
  # Each helper builds a declarative `mantle_operation` admitted into an
  # identity-bound `InvocationPlan` on import (pure / zero host I/O; executable
  # resolved strictly from the trusted host runtime on execution). `| priority -10`
  # overrides `NodeConfig`'s `| default` fields while yielding cleanly to user
  # `& { ... }` overrides (priority 0).
  mantle_eval_config = fun id repo_root file_path =>
    {
      node_id = id,
      kind = "operation",
      runtime_kind | priority -10 = "process",
      runtime_key | priority -10 = "mantle-workspace-v1",
      effect_policy | priority -10 = "process",
      cache_policy | priority -10 = "disabled",
      retry_policy | priority -10 = "none",
      artifact_policy | priority -10 = "metadata-only",
      mantle_operation = {
        method = "eval",
        repository_root = repo_root,
        arguments = { path | priority -10 = file_path },
        allow_mutation | priority -10 = false,
      },
      timeout_secs | priority -10 = 300,
      pipe_stdin | priority -10 = false,
    },

  mantle_search_config = fun id repo_root query_text max_hits =>
    {
      node_id = id,
      kind = "operation",
      runtime_kind | priority -10 = "process",
      runtime_key | priority -10 = "mantle-workspace-v1",
      effect_policy | priority -10 = "process",
      cache_policy | priority -10 = "disabled",
      retry_policy | priority -10 = "none",
      artifact_policy | priority -10 = "metadata-only",
      mantle_operation = {
        method = "search",
        repository_root = repo_root,
        arguments = { limit | priority -10 = max_hits, query | priority -10 = query_text },
        allow_mutation | priority -10 = false,
      },
      timeout_secs | priority -10 = 300,
      pipe_stdin | priority -10 = false,
    },

  mantle_doctor_config = fun id repo_root =>
    {
      node_id = id,
      kind = "operation",
      runtime_kind | priority -10 = "process",
      runtime_key | priority -10 = "mantle-workspace-v1",
      effect_policy | priority -10 = "process",
      cache_policy | priority -10 = "disabled",
      retry_policy | priority -10 = "none",
      artifact_policy | priority -10 = "metadata-only",
      mantle_operation = {
        method = "doctor",
        repository_root = repo_root,
        arguments = {},
        allow_mutation | priority -10 = false,
      },
      timeout_secs | priority -10 = 300,
      pipe_stdin | priority -10 = false,
    },

  mantle_sbom_config = fun id repo_root lock_path sbom_format =>
    {
      node_id = id,
      kind = "operation",
      runtime_kind | priority -10 = "process",
      runtime_key | priority -10 = "mantle-workspace-v1",
      effect_policy | priority -10 = "process",
      cache_policy | priority -10 = "disabled",
      retry_policy | priority -10 = "none",
      artifact_policy | priority -10 = "metadata-only",
      mantle_operation = {
        method = "sbom",
        repository_root = repo_root,
        arguments = { format | priority -10 = sbom_format, lockfile | priority -10 = lock_path },
        allow_mutation | priority -10 = false,
      },
      timeout_secs | priority -10 = 300,
      pipe_stdin | priority -10 = false,
    },

  mantle_verify_config = fun id repo_root kind_tag path_target =>
    {
      node_id = id,
      kind = "operation",
      runtime_kind | priority -10 = "process",
      runtime_key | priority -10 = "mantle-workspace-v1",
      effect_policy | priority -10 = "process",
      cache_policy | priority -10 = "disabled",
      retry_policy | priority -10 = "none",
      artifact_policy | priority -10 = "metadata-only",
      mantle_operation = {
        method = "verify",
        repository_root = repo_root,
        arguments = { target_kind | priority -10 = kind_tag, target_path | priority -10 = path_target },
        allow_mutation | priority -10 = false,
      },
      timeout_secs | priority -10 = 300,
      pipe_stdin | priority -10 = false,
    },

  mantle_build_config = fun id repo_root build_target =>
    {
      node_id = id,
      kind = "operation",
      runtime_kind | priority -10 = "process",
      runtime_key | priority -10 = "mantle-workspace-v1",
      effect_policy | priority -10 = "process",
      cache_policy | priority -10 = "disabled",
      retry_policy | priority -10 = "none",
      artifact_policy | priority -10 = "metadata-only",
      mantle_operation = {
        method = "build",
        repository_root = repo_root,
        arguments = { target | priority -10 = build_target },
        allow_mutation | priority -10 = true,
      },
      timeout_secs | priority -10 = 300,
      pipe_stdin | priority -10 = false,
    },
}
