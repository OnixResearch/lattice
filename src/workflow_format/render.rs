//! Pure typed Nickel renderer for `Workflow` and `PortableWorkflow`.

use super::export::workflow_to_portable;
use super::types::NICKEL_FILE_HEADER;
use super::types::PortableEnvVar;
use super::types::PortableNode;
use super::types::PortableNodeConfig;
use super::types::PortablePort;
use super::types::PortableTrigger;
use super::types::PortableWorkflow;
use super::types::WorkflowFormatError;
use crate::engine::workflow::Workflow;

// r[impl n8nclone.workflow_format.nickel.export]
pub fn try_workflow_to_nickel(workflow: &Workflow) -> Result<String, WorkflowFormatError> {
    try_portable_to_nickel(&workflow_to_portable(workflow))
}

// r[impl n8nclone.workflow_format.nickel.export]
pub fn workflow_to_nickel(workflow: &Workflow) -> String {
    portable_to_nickel(&workflow_to_portable(workflow))
}

pub fn try_portable_to_nickel(portable: &PortableWorkflow) -> Result<String, WorkflowFormatError> {
    let mut output = String::new();
    output.push_str(NICKEL_FILE_HEADER);
    output.push_str("\n\n");
    output.push_str(nickel_contract_prelude());
    let mut contract = "Workflow";
    if has_construction_controls(portable) {
        output.push_str("let WorkflowWithControls = Workflow & { control_dependencies | Array Edge | default = [], construction_profile | Bool | default = false, construction_runtime | optional | Dyn } in\n");
        contract = "WorkflowWithControls";
    }
    if has_temporal_declarations(portable) {
        output.push_str("let SignalSpec = { name | String, required_keys | Array String | default = [], max_payload_bytes | Number } in\nlet ContinueAsNewPolicy = { max_generations | Number, require_operator_approval | Bool } in\n");
        output.push_str(&format!(
            "let WorkflowWithTemporal = {contract} & {{ signals | Array SignalSpec | default = [], continue_as_new | optional | ContinueAsNewPolicy }} in\n"
        ));
        contract = "WorkflowWithTemporal";
    }
    output.push_str("(\n");
    render_portable_workflow(&mut output, portable)?;
    output.push_str(") | ");
    output.push_str(contract);
    output.push('\n');
    Ok(output)
}

pub fn portable_to_nickel(portable: &PortableWorkflow) -> String {
    match try_portable_to_nickel(portable) {
        Ok(rendered) => rendered,
        Err(error) => {
            tracing::error!(?error, "workflow Nickel export serialization failed");
            format!("# Export error: {error}\n")
        }
    }
}

/// Legacy workflows keep the committed export text; only control or v3 facts need the extended
/// contract.
fn has_construction_controls(portable: &PortableWorkflow) -> bool {
    portable.construction_profile
        || portable.construction_runtime.is_some()
        || !portable.control_dependencies.is_empty()
}

fn has_temporal_declarations(portable: &PortableWorkflow) -> bool {
    !portable.signals.is_empty() || portable.continue_as_new.is_some()
}

fn nickel_contract_prelude() -> &'static str {
    "let Port = { id | Number, label | String, type_tag | String } in\nlet Node = { id | Number, label | String, x | Number, y | Number, input_ports | Array Port, output_ports | Array Port } in\nlet Edge = { source | Number, target | Number } in\nlet EnvVar = { key | String, value | String } in\nlet SecretEnvVar = { name | String, provider | String, key | String, field | Array String, value | optional | Dyn } in\nlet ConditionBranch = { label | String, predicate | String } in\nlet SubworkflowInputMapping = { parent_input | String, child_input | String } in\nlet SubworkflowOutputMapping = { child_output | String, parent_output | String } in\nlet ApprovalAuthority = { profile | String, local_actors | Array String, accepted_abilities | Array String, prohibit_self_approval | Bool, delegated_policy_reference | Dyn } in\nlet ApprovalExpiry = { decision_ttl_millis | Number, resume_ttl_millis | Number, approval_must_be_fresh_at_resume | Bool, clock_source | String } in\nlet ApprovalReason = { required | Bool, identity_bound | Bool, max_bytes | Number } in\nlet ApprovalResumeValue = { name | String, type_tag | String } in\nlet ApprovalResume = { values | Array ApprovalResumeValue, credential_bindings | Array String } in\nlet ApprovalTerminal = { on_rejection | String, on_expiry | String } in\nlet ApprovalNodeConfig = { gate_id | String, safe_summary | String, selected_input_ports | Array String, required_artifacts | Array String, authority | ApprovalAuthority, expiry | ApprovalExpiry, reason | ApprovalReason, resume | ApprovalResume, terminal | ApprovalTerminal, required_non_claims | Array String } in\nlet OperationBounds = { timeout_seconds | Number, input_bytes | Number, output_bytes | Number, artifact_bytes | Number } in\nlet OperationField = { name | String, value_type | String, required | Bool, max_bytes | Number } in\nlet OperationRecord = { fields | Array OperationField, deny_unknown_fields | Bool } in\nlet OperationRuntime = { kind | String, key | String, executor_identity | String, executable_path | String, available | Bool, maximum_bounds | OperationBounds } in\nlet OperationBackendResources = { memory_bytes | Number, storage_bytes | Number, cpu_milliseconds | Number, wall_milliseconds | Number } in\nlet OperationExecutionRequirements = { format | String, filesystem | String, network | String, process | String, terminal | String, peripheral | String, persistence | String, isolation | String, resources | OperationBackendResources } in\nlet OperationBackendRoute = { schema | String, planner_cohort | String, planner_schema | String, planner_plan_identity | String, requirement_profile_identity | String, backend_class | String, backend_identity | String, adapter_identity | String, application_host_binding_identity | String, runtime_authority_identity | String, credential_reference_identity | String, effect_permission_identity | String, budget_identity | String, resource_profile_identity | String, enforcement_profile_identity | String, persistence_policy_identity | String, recovery_policy_identity | String, policy_identity | String, resources | OperationBackendResources } in\nlet OperationSecretRef = { provider | String, key | String, field | optional | String } in\nlet OperationPlan = { schema | String, identity | String, catalog_identity | String, type_id | String, type_revision | String, instance_id | String, instance_identity | String, method | String, method_identity | String, arguments | { _ | Dyn }, arguments_identity | String, output_contract | OperationRecord, output_contract_identity | String, runtime | OperationRuntime, execution_requirements | OperationExecutionRequirements, backend_route | OperationBackendRoute, capabilities | Array String, target | { _ | Dyn }, credentials | { _ | OperationSecretRef }, bounds | OperationBounds, side_effect | String | default = \"read_only\", required_non_claims | Array String } in\nlet MantleOperationSpec = { method | String, repository_root | String, arguments | { _ | Dyn } | default = {}, store_dir | optional | String, state_dir | optional | String, allow_mutation | Bool | default = false } in\nlet OperationPackInputBinding = { source_node_id | Number, source_port | String | default = \"result\", json_pointer | optional | String } in\nlet OperationPackNodeConfig = { pack_path | String, lock_path | String, instances_path | String, instance_id | String, method | String, arguments | { _ | Dyn } | default = {}, input_bindings | { _ | OperationPackInputBinding } | default = {}, allow_licenses | Array String | default = [], confirm_trust_local | Bool | default = false, confirm_read_only | Bool | default = false, mutation_approval_digest | optional | String, mutation_approval_binding | optional | OperationPackInputBinding, side_effect | String | default = \"read_only\", timeout_secs | optional | Number, sequence | Number | default = 1, ca_store_path | optional | String } in\nlet NodeConfig = { node_id | Number, kind | String, runtime_kind | String, runtime_key | String, effect_policy | String, cache_policy | String, retry_policy | String, artifact_policy | String, command | String, cwd | Array String, env | Array EnvVar, secret_env | Array SecretEnvVar, http_method | String, url | String, headers | Array EnvVar, body | Array String, file_operation | String, file_path | String, file_content | Array String, overwrite | Bool, allowed_roots | Array String, image_path | String, image_allowed_roots | Array String, image_max_bytes | Number, agent_target | String, agent_prompt | String, agent_prompt_file | Array String, agent_output_mode | String, agent_model_hint | Array String, agent_tool_policy | String, agent_context_refs | Array String, agent_cwd | Array String, agent_session | Array String, condition_branches | Array ConditionBranch | default = [], merge_policy | String | default = \"\", merge_required_inputs | Array String | default = [], subworkflow_name | String | default = \"\", subworkflow_input_mappings | Array SubworkflowInputMapping | default = [], subworkflow_output_mappings | Array SubworkflowOutputMapping | default = [], approval | Array ApprovalNodeConfig | default = [], operation_plan | Array OperationPlan | default = [], mantle_operation | optional | MantleOperationSpec, operation_pack | optional | OperationPackNodeConfig, timeout_secs | Number, pipe_stdin | Bool } in\nlet TriggerInputBinding = { input_label | String, source_kind | String, source_name | String, type_tag | String, required | Bool } in\nlet Trigger = { id | String, workflow_name | String, enabled | Bool, kind | String, webhook_method | String, webhook_path | String, webhook_content_types | Array String, auth_kind | String, auth_provider | String, auth_key | String, auth_field | Array String, auth_header | String, schedule_interval_secs | Number, schedule_next_run_epoch_ms | Number, schedule_missed_run_policy | String, input_bindings | Array TriggerInputBinding, overlap_policy | String, idempotency_policy | String, idempotency_json_pointer | String } in\nlet Meta = { name | String, description | String, created | String, modified | String } in\nlet Workflow = { meta | Meta, nodes | Array Node, edges | Array Edge, configs | Array NodeConfig, triggers | Array Trigger } in\n"
}

fn render_portable_workflow(output: &mut String, portable: &PortableWorkflow) -> Result<(), WorkflowFormatError> {
    output.push_str("{\n");
    output.push_str("  meta = {\n");
    output.push_str(&format!("    name = {},\n", quoted(&portable.meta.name)));
    output.push_str(&format!("    description = {},\n", quoted(&portable.meta.description)));
    output.push_str(&format!("    created = {},\n", quoted(&portable.meta.created)));
    output.push_str(&format!("    modified = {},\n", quoted(&portable.meta.modified)));
    output.push_str("  },\n");
    output.push_str("  nodes = [\n");
    for node in &portable.nodes {
        render_node(output, node);
    }
    output.push_str("  ],\n");
    output.push_str("  edges = [\n");
    for edge in &portable.edges {
        output.push_str(&format!("    {{ source = {}, target = {} }},\n", edge.source, edge.target));
    }
    output.push_str("  ],\n");
    render_construction_sections(output, portable);
    output.push_str("  configs = [\n");
    for config in &portable.configs {
        render_config(output, config)?;
    }
    output.push_str("  ],\n");
    output.push_str("  triggers = [\n");
    for trigger in &portable.triggers {
        render_trigger(output, trigger);
    }
    output.push_str("  ],\n");
    render_temporal_sections(output, portable);
    output.push_str("}\n");
    Ok(())
}

fn render_construction_sections(output: &mut String, portable: &PortableWorkflow) {
    if !portable.control_dependencies.is_empty() {
        output.push_str("  control_dependencies = [\n");
        for edge in &portable.control_dependencies {
            output.push_str(&format!("    {{ source = {}, target = {} }},\n", edge.source, edge.target));
        }
        output.push_str("  ],\n");
    }
    if portable.construction_profile {
        output.push_str("  construction_profile = true,\n");
    }
    if let Some(binding) = &portable.construction_runtime {
        output.push_str("  construction_runtime = {\n");
        output.push_str(&format!("    runtime_artifact = {},\n", quoted(&binding.runtime_artifact)));
        output.push_str(&format!("    shell_path = {},\n", quoted(&binding.shell_path)));
        output.push_str(&format!("    shell_artifact = {},\n", quoted(&binding.shell_artifact)));
        output.push_str(&format!("    shell_implementation = {},\n", quoted(&binding.shell_implementation)));
        output.push_str("  },\n");
    }
}

fn render_temporal_sections(output: &mut String, portable: &PortableWorkflow) {
    if !portable.signals.is_empty() {
        output.push_str("  signals = [\n");
        for signal in &portable.signals {
            output.push_str("    {\n");
            output.push_str(&format!("      name = {},\n", quoted(&signal.name)));
            output.push_str("      required_keys = [");
            for (idx, key) in signal.required_keys.iter().enumerate() {
                if idx > 0 {
                    output.push_str(", ");
                }
                output.push_str(&quoted(key));
            }
            output.push_str("],\n");
            output.push_str(&format!("      max_payload_bytes = {},\n", signal.max_payload_bytes));
            output.push_str("    },\n");
        }
        output.push_str("  ],\n");
    }
    if let Some(policy) = &portable.continue_as_new {
        output.push_str("  continue_as_new = {\n");
        output.push_str(&format!("    max_generations = {},\n", policy.max_generations));
        output.push_str(&format!("    require_operator_approval = {},\n", policy.require_operator_approval));
        output.push_str("  },\n");
    }
}

fn render_node(output: &mut String, node: &PortableNode) {
    output.push_str("    {\n");
    output.push_str(&format!("      id = {},\n", node.id));
    output.push_str(&format!("      label = {},\n", quoted(&node.label)));
    output.push_str(&format!("      x = {},\n", node.x));
    output.push_str(&format!("      y = {},\n", node.y));
    output.push_str("      input_ports = [\n");
    for port in &node.input_ports {
        render_port(output, port);
    }
    output.push_str("      ],\n");
    output.push_str("      output_ports = [\n");
    for port in &node.output_ports {
        render_port(output, port);
    }
    output.push_str("      ],\n");
    output.push_str("    },\n");
}

fn render_port(output: &mut String, port: &PortablePort) {
    output.push_str(&format!(
        "        {{ id = {}, label = {}, type_tag = {} }},\n",
        port.id,
        quoted(&port.label),
        quoted(&port.type_tag),
    ));
}

fn render_inline_string_list(output: &mut String, field: &str, values: &[String]) {
    output.push_str(&format!("      {field} = ["));
    for value in values {
        output.push_str(&format!("{}, ", quoted(value)));
    }
    output.push_str("],\n");
}

fn render_env_var_list(output: &mut String, field: &str, entries: &[PortableEnvVar]) {
    output.push_str(&format!("      {field} = [\n"));
    for entry in entries {
        output.push_str(&format!("        {{ key = {}, value = {} }},\n", quoted(&entry.key), quoted(&entry.value)));
    }
    output.push_str("      ],\n");
}

fn render_config(output: &mut String, config: &PortableNodeConfig) -> Result<(), WorkflowFormatError> {
    output.push_str("    {\n");
    render_config_runner_and_shell(output, config);
    render_config_io_and_agent(output, config);
    render_config_control_and_operations(output, config)?;
    output.push_str(&format!("      timeout_secs = {},\n", config.timeout_secs));
    output.push_str(&format!("      pipe_stdin = {},\n", config.pipe_stdin));
    output.push_str("    },\n");
    Ok(())
}

fn render_config_runner_and_shell(output: &mut String, config: &PortableNodeConfig) {
    output.push_str(&format!("      node_id = {},\n", config.node_id));
    output.push_str(&format!("      kind = {},\n", quoted(&config.kind)));
    output.push_str(&format!("      runtime_kind = {},\n", quoted(&config.runtime_kind)));
    output.push_str(&format!("      runtime_key = {},\n", quoted(&config.runtime_key)));
    output.push_str(&format!("      effect_policy = {},\n", quoted(&config.effect_policy)));
    output.push_str(&format!("      cache_policy = {},\n", quoted(&config.cache_policy)));
    output.push_str(&format!("      retry_policy = {},\n", quoted(&config.retry_policy)));
    output.push_str(&format!("      artifact_policy = {},\n", quoted(&config.artifact_policy)));
    output.push_str(&format!("      command = {},\n", quoted(&config.command)));
    render_inline_string_list(output, "cwd", &config.cwd);
    render_env_var_list(output, "env", &config.env);
    output.push_str("      secret_env = [\n");
    for secret_env in &config.secret_env {
        output.push_str(&format!(
            "        {{ name = {}, provider = {}, key = {}, field = [",
            quoted(&secret_env.name),
            quoted(&secret_env.provider),
            quoted(&secret_env.key),
        ));
        for field in &secret_env.field {
            output.push_str(&format!("{}, ", quoted(field)));
        }
        output.push_str("] },\n");
    }
    output.push_str("      ],\n");
}

fn render_config_io_and_agent(output: &mut String, config: &PortableNodeConfig) {
    output.push_str(&format!("      http_method = {},\n", quoted(&config.http_method)));
    output.push_str(&format!("      url = {},\n", quoted(&config.url)));
    render_env_var_list(output, "headers", &config.headers);
    render_inline_string_list(output, "body", &config.body);
    output.push_str(&format!("      file_operation = {},\n", quoted(&config.file_operation)));
    output.push_str(&format!("      file_path = {},\n", quoted(&config.file_path)));
    render_inline_string_list(output, "file_content", &config.file_content);
    output.push_str(&format!("      overwrite = {},\n", config.overwrite));
    render_inline_string_list(output, "allowed_roots", &config.allowed_roots);
    output.push_str(&format!("      image_path = {},\n", quoted(&config.image_path)));
    render_inline_string_list(output, "image_allowed_roots", &config.image_allowed_roots);
    output.push_str(&format!("      image_max_bytes = {},\n", config.image_max_bytes));
    output.push_str(&format!("      agent_target = {},\n", quoted(&config.agent_target)));
    output.push_str(&format!("      agent_prompt = {},\n", quoted(&config.agent_prompt)));
    render_inline_string_list(output, "agent_prompt_file", &config.agent_prompt_file);
    output.push_str(&format!("      agent_output_mode = {},\n", quoted(&config.agent_output_mode)));
    render_inline_string_list(output, "agent_model_hint", &config.agent_model_hint);
    output.push_str(&format!("      agent_tool_policy = {},\n", quoted(&config.agent_tool_policy)));
    render_inline_string_list(output, "agent_context_refs", &config.agent_context_refs);
    render_inline_string_list(output, "agent_cwd", &config.agent_cwd);
    render_inline_string_list(output, "agent_session", &config.agent_session);
}

fn render_config_control_and_operations(
    output: &mut String,
    config: &PortableNodeConfig,
) -> Result<(), WorkflowFormatError> {
    output.push_str("      condition_branches = [\n");
    for branch in &config.condition_branches {
        output.push_str(&format!(
            "        {{ label = {}, predicate = {} }},\n",
            quoted(&branch.label),
            quoted(&branch.predicate),
        ));
    }
    output.push_str("      ],\n");
    output.push_str(&format!("      merge_policy = {},\n", quoted(&config.merge_policy)));
    render_inline_string_list(output, "merge_required_inputs", &config.merge_required_inputs);
    output.push_str(&format!("      subworkflow_name = {},\n", quoted(&config.subworkflow_name)));
    output.push_str("      subworkflow_input_mappings = [\n");
    for mapping in &config.subworkflow_input_mappings {
        output.push_str(&format!(
            "        {{ parent_input = {}, child_input = {} }},\n",
            quoted(&mapping.parent_input),
            quoted(&mapping.child_input),
        ));
    }
    output.push_str("      ],\n");
    output.push_str("      subworkflow_output_mappings = [\n");
    for mapping in &config.subworkflow_output_mappings {
        output.push_str(&format!(
            "        {{ child_output = {}, parent_output = {} }},\n",
            quoted(&mapping.child_output),
            quoted(&mapping.parent_output),
        ));
    }
    output.push_str("      ],\n");
    output.push_str("      approval = [\n");
    for approval in &config.approval {
        ApprovalRenderer {
            output: &mut *output,
            approval,
        }
        .render();
    }
    output.push_str("      ],\n");
    render_config_operation_literals(output, config)
}

fn render_config_operation_literals(
    output: &mut String,
    config: &PortableNodeConfig,
) -> Result<(), WorkflowFormatError> {
    output.push_str("      operation_plan = [\n");
    for plan in &config.operation_plan {
        let value = serde_json::to_value(plan).map_err(|error| WorkflowFormatError::Json(error.to_string()))?;
        let rendered = crate::nickel::value_literal(&value)
            .map_err(|error| WorkflowFormatError::Nickel(format!("failed to render operation_plan: {error:?}")))?;
        output.push_str("        ");
        output.push_str(&rendered);
        output.push_str(",\n");
    }
    output.push_str("      ],\n");
    if let Some(mantle_op) = &config.mantle_operation {
        let value = serde_json::to_value(mantle_op).map_err(|error| WorkflowFormatError::Json(error.to_string()))?;
        let rendered = crate::nickel::value_literal(&value)
            .map_err(|error| WorkflowFormatError::Nickel(format!("failed to render mantle_operation: {error:?}")))?;
        output.push_str("      mantle_operation = ");
        output.push_str(&rendered);
        output.push_str(",\n");
    }
    if let Some(pack_config) = &config.operation_pack {
        let value = serde_json::to_value(pack_config).map_err(|error| WorkflowFormatError::Json(error.to_string()))?;
        let rendered = crate::nickel::value_literal(&value)
            .map_err(|error| WorkflowFormatError::Nickel(format!("failed to render operation_pack: {error:?}")))?;
        output.push_str("      operation_pack = ");
        output.push_str(&rendered);
        output.push_str(",\n");
    }
    Ok(())
}

const APPROVAL_FIELD_INDENT: usize = 10;
const APPROVAL_NESTED_FIELD_INDENT: usize = 12;

struct ApprovalRenderer<'a> {
    output: &'a mut String,
    approval: &'a crate::workflow::gate::ApprovalNodeConfig,
}

impl ApprovalRenderer<'_> {
    fn render(&mut self) {
        let initial_bytes = self.output.len();
        self.output.push_str("        {\n");
        self.output.push_str(&format!("          gate_id = {},\n", quoted(self.approval.gate_id.as_str())));
        self.output
            .push_str(&format!("          safe_summary = {},\n", quoted(&self.approval.safe_summary)));
        self.render_string_array("selected_input_ports", &self.approval.selected_input_ports, APPROVAL_FIELD_INDENT);
        let artifacts = self.approval.required_artifacts.iter().map(ToString::to_string).collect::<Vec<_>>();
        self.render_string_array("required_artifacts", &artifacts, APPROVAL_FIELD_INDENT);
        self.render_authority();
        self.render_expiry_and_reason();
        self.render_resume();
        self.output.push_str(&format!(
            "          terminal = {{ on_rejection = {}, on_expiry = {} }},\n",
            quoted(terminal_outcome_label(self.approval.terminal.on_rejection)),
            quoted(terminal_outcome_label(self.approval.terminal.on_expiry)),
        ));
        self.render_string_array("required_non_claims", &self.approval.required_non_claims, APPROVAL_FIELD_INDENT);
        self.output.push_str("        },\n");
        debug_assert!(self.output.len() > initial_bytes);
        debug_assert!(self.output.ends_with("        },\n"));
    }

    fn render_authority(&mut self) {
        let initial_bytes = self.output.len();
        self.output.push_str("          authority = {\n");
        self.output.push_str(&format!(
            "            profile = {},\n",
            quoted(match self.approval.authority.profile {
                crate::workflow::gate::AuthorityProfile::LocalOperator => "local_operator",
                crate::workflow::gate::AuthorityProfile::BasaltUcanVerified => "basalt_ucan_verified",
            })
        ));
        let actors = self.approval.authority.local_actors.iter().map(ToString::to_string).collect::<Vec<_>>();
        self.render_string_array("local_actors", &actors, APPROVAL_NESTED_FIELD_INDENT);
        let abilities = self
            .approval
            .authority
            .accepted_abilities
            .iter()
            .map(|ability| match ability {
                crate::workflow::gate::DecisionAbility::Approve => "approve".to_string(),
                crate::workflow::gate::DecisionAbility::Reject => "reject".to_string(),
            })
            .collect::<Vec<_>>();
        self.render_string_array("accepted_abilities", &abilities, APPROVAL_NESTED_FIELD_INDENT);
        self.output.push_str(&format!(
            "            prohibit_self_approval = {},\n",
            self.approval.authority.prohibit_self_approval
        ));
        self.output.push_str("            delegated_policy_reference = ");
        match &self.approval.authority.delegated_policy_reference {
            Some(reference) => self.output.push_str(&quoted(reference)),
            None => self.output.push_str("null"),
        }
        self.output.push_str(",\n          },\n");
        debug_assert!(self.output.len() > initial_bytes);
        debug_assert!(self.output.ends_with(",\n          },\n"));
    }

    fn render_expiry_and_reason(&mut self) {
        self.output.push_str("          expiry = {\n");
        self.output.push_str(&format!(
            "            decision_ttl_millis = {},\n            resume_ttl_millis = {},\n            approval_must_be_fresh_at_resume = {},\n            clock_source = {},\n",
            self.approval.expiry.decision_ttl_millis,
            self.approval.expiry.resume_ttl_millis,
            self.approval.expiry.approval_must_be_fresh_at_resume,
            quoted(match self.approval.expiry.clock_source {
                crate::workflow::gate::ClockSourceClass::UtcWallClock => "utc_wall_clock",
            }),
        ));
        self.output.push_str("          },\n");
        self.output.push_str(&format!(
            "          reason = {{ required = {}, identity_bound = {}, max_bytes = {} }},\n",
            self.approval.reason.required, self.approval.reason.identity_bound, self.approval.reason.max_bytes,
        ));
    }

    fn render_resume(&mut self) {
        let initial_bytes = self.output.len();
        self.output.push_str("          resume = {\n            values = [\n");
        for value in &self.approval.resume.values {
            self.output.push_str(&format!(
                "              {{ name = {}, type_tag = {} }},\n",
                quoted(value.name.as_str()),
                quoted(&value.type_tag),
            ));
        }
        self.output.push_str("            ],\n");
        let credentials = self.approval.resume.credential_bindings.iter().map(ToString::to_string).collect::<Vec<_>>();
        self.render_string_array("credential_bindings", &credentials, APPROVAL_NESTED_FIELD_INDENT);
        self.output.push_str("          },\n");
        debug_assert!(self.output.len() > initial_bytes);
        debug_assert!(self.output.ends_with("          },\n"));
    }

    fn render_string_array(&mut self, field: &str, values: &[String], indent: usize) {
        let padding = " ".repeat(indent);
        self.output.push_str(&format!("{padding}{field} = ["));
        for value in values {
            self.output.push_str(&format!("{}, ", quoted(value)));
        }
        self.output.push_str("],\n");
    }
}

const fn terminal_outcome_label(outcome: crate::workflow::gate::TerminalOutcome) -> &'static str {
    match outcome {
        crate::workflow::gate::TerminalOutcome::FailWorkflow => "fail_workflow",
        crate::workflow::gate::TerminalOutcome::CancelWorkflow => "cancel_workflow",
    }
}

fn render_trigger(output: &mut String, trigger: &PortableTrigger) {
    output.push_str("    {\n");
    output.push_str(&format!("      id = {},\n", quoted(&trigger.id)));
    output.push_str(&format!("      workflow_name = {},\n", quoted(&trigger.workflow_name)));
    output.push_str(&format!("      enabled = {},\n", trigger.enabled));
    output.push_str(&format!("      kind = {},\n", quoted(&trigger.kind)));
    output.push_str(&format!("      webhook_method = {},\n", quoted(&trigger.webhook_method)));
    output.push_str(&format!("      webhook_path = {},\n", quoted(&trigger.webhook_path)));
    render_inline_string_list(output, "webhook_content_types", &trigger.webhook_content_types);
    output.push_str(&format!("      auth_kind = {},\n", quoted(&trigger.auth_kind)));
    output.push_str(&format!("      auth_provider = {},\n", quoted(&trigger.auth_provider)));
    output.push_str(&format!("      auth_key = {},\n", quoted(&trigger.auth_key)));
    render_inline_string_list(output, "auth_field", &trigger.auth_field);
    output.push_str(&format!("      auth_header = {},\n", quoted(&trigger.auth_header)));
    output.push_str(&format!("      schedule_interval_secs = {},\n", trigger.schedule_interval_secs));
    output.push_str(&format!("      schedule_next_run_epoch_ms = {},\n", trigger.schedule_next_run_epoch_ms));
    output.push_str(&format!("      schedule_missed_run_policy = {},\n", quoted(&trigger.schedule_missed_run_policy)));
    output.push_str("      input_bindings = [\n");
    for binding in &trigger.input_bindings {
        output.push_str(&format!(
            "        {{ input_label = {}, source_kind = {}, source_name = {}, type_tag = {}, required = {} }},\n",
            quoted(&binding.input_label),
            quoted(&binding.source_kind),
            quoted(&binding.source_name),
            quoted(&binding.type_tag),
            binding.required,
        ));
    }
    output.push_str("      ],\n");
    output.push_str(&format!("      overlap_policy = {},\n", quoted(&trigger.overlap_policy)));
    output.push_str(&format!("      idempotency_policy = {},\n", quoted(&trigger.idempotency_policy)));
    output.push_str(&format!("      idempotency_json_pointer = {},\n", quoted(&trigger.idempotency_json_pointer)));
    output.push_str("    },\n");
}

fn quoted(value: &str) -> String {
    crate::nickel::string_literal(value)
}
