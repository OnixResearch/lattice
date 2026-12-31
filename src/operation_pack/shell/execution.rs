#![allow(
    unknown_lints,
    assertion_density,
    reason = "runtime and storage failures return typed outcomes instead of terminating the process"
)]
#![allow(
    function_length,
    reason = "the ordered effect sequence remains visible so durable-start and publication boundaries can be audited"
)]
#![allow(
    path_segment_repetition,
    reason = "operation and pack names remain explicit at effect and data publication boundaries"
)]
#![allow(
    compound_condition,
    reason = "the invocation binding predicate is one exact cross-field authority check"
)]
#![allow(
    ambiguous_params,
    too_many_parameters,
    reason = "private analyzer helpers receive one explicit ordered execution context assembled at a single call site"
)]

/// Operation-data outcome of a bounded diagnostic published for a
/// non-success observation; selection by `completed` never returns it.
pub const NON_AUTHORITATIVE_OUTCOME: &str = "non-authoritative-diagnostic";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub pack_identity: String,
    pub lock_identity: String,
    pub invocation_identity: String,
    pub run_id: u64,
    pub operation_state: crate::operation::RunState,
    pub status: Status,
    pub operation_data_version: Option<String>,
    pub analyzer_outcomes: Vec<super::super::analyzer::Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<super::component::Receipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effect_run_ids: Vec<u64>,
    pub output_content_omitted: bool,
    pub credentials_omitted: bool,
    pub private_paths_omitted: bool,
}

/// Combined outcome returned by `execute` / `execute_with_store` so workflow
/// nodes can publish the admitted operation's structured JSON output while
/// preserving the redacted CLI `Report`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionOutcome {
    pub report: Report,
    pub output: Option<serde_json::Value>,
    pub diagnostic: Option<String>,
    pub cancelled: bool,
}

pub struct Request<'a> {
    pub app_config: &'a crate::config::AppConfig,
    pub pack_root: &'a std::path::Path,
    pub admitted: &'a super::super::model::AdmittedPack,
    pub instances_path: &'a std::path::Path,
    pub instance_id: &'a str,
    pub method: &'a str,
    pub arguments_json: &'a str,
    pub sequence: u64,
    pub prohibited_fragments: &'a [String],
    pub cancellation: Option<&'a std::sync::atomic::AtomicBool>,
    pub mutation_approval_digest: Option<&'a str>,
    pub timeout_secs_override: Option<u64>,
    pub execution_attempt_key: Option<&'a str>,
}

pub(super) fn operation_run_storage_key(
    plan: &crate::operation::InvocationPlan,
    execution_attempt_key: Option<&str>,
) -> Result<String, super::super::Error> {
    match execution_attempt_key {
        None => Ok(plan.identity.clone()),
        Some(attempt_key) => {
            if attempt_key.trim().is_empty() {
                return Err(super::super::Error::Invalid("operation execution attempt key"));
            }
            if plan.side_effect != crate::operation::model::SideEffectClass::ReadOnly {
                return Ok(plan.identity.clone());
            }
            let mut input =
                Vec::with_capacity(plan.identity.len().saturating_add(attempt_key.len()).saturating_add(16));
            input.extend_from_slice(&(plan.identity.len() as u64).to_le_bytes());
            input.extend_from_slice(plan.identity.as_bytes());
            input.extend_from_slice(&(attempt_key.len() as u64).to_le_bytes());
            input.extend_from_slice(attempt_key.as_bytes());
            Ok(crate::operation::identity::hash_bytes("lattice.operation-run-attempt.v1", &input))
        }
    }
}

// r[impl lattice.operation_packs.runtime.executable]
// r[impl lattice.operation_packs.registry.offline]
pub fn run(request: Request<'_>) -> Result<Report, super::super::Error> {
    execute(request).map(|outcome| outcome.report)
}

pub fn execute(request: Request<'_>) -> Result<ExecutionOutcome, super::super::Error> {
    execute_with_store(request, None)
}

pub fn execute_with_store(
    request: Request<'_>,
    existing_store: Option<&crate::store::Store>,
) -> Result<ExecutionOutcome, super::super::Error> {
    super::super::admission::validate_lock(&request.admitted.candidate, &request.admitted.lock)?;
    if request.timeout_secs_override == Some(0) {
        return Err(super::super::Error::Invalid("operation pack timeout_secs must be greater than zero"));
    }
    let operation = select_operation(&request)?;
    let runtime = select_runtime(&request, operation)?;
    if runtime.kind == super::super::wasm::RUNTIME_KIND {
        if request.mutation_approval_digest.is_some() {
            return Err(super::super::Error::Invalid("component runtime does not accept mutation approval authority"));
        }
        return super::component::run_with_store(&request, operation, runtime, existing_store);
    }
    if let Some(approval_digest) = request.mutation_approval_digest
        && !crate::operation::identity::validate(approval_digest)
    {
        return Err(super::super::Error::Invalid("mutation approval digest"));
    }
    let effective_timeout_override = request.timeout_secs_override.map(|secs| secs.min(runtime.timeout_seconds));
    let catalog_bytes =
        super::read_content(request.pack_root, &request.admitted.candidate, &operation.catalog_content_id)?;
    let catalog_source =
        std::str::from_utf8(&catalog_bytes).map_err(|_| super::super::Error::Invalid("operation catalog UTF-8"))?;
    let executable_path = super::content_path(request.pack_root, &request.admitted.candidate, &runtime.content_id)?;
    let instances_source = read_external_instances_source(request.instances_path)?;
    let pack_bindings = admitted_pack_bindings_from_source(
        request.pack_root,
        request.admitted,
        &operation.catalog_content_id,
        catalog_source,
    )?;
    let process = request.app_config.effective_agent_runtime().local_process;
    let admitted_plan = crate::operation::cli::admit_for_pack_sources_with_options(
        crate::operation::cli::VerifiedPlanSources {
            catalog_source,
            instances_source: &instances_source,
            instance_id: request.instance_id,
            method: request.method,
            arguments_json: request.arguments_json,
            executable_path: &executable_path,
        },
        &crate::operation::cli::PackAdmissionOptions {
            process_runtime: &process,
            pack_bindings: &pack_bindings,
            allow_mutation: request.mutation_approval_digest.is_some(),
        },
    )?;
    validate_plan_binding(&admitted_plan.plan, operation, runtime, &executable_path, request.method)?;
    let authority = build_authority_provider(
        &admitted_plan,
        &pack_bindings,
        request.mutation_approval_digest,
        effective_timeout_override,
    )?;
    let storage_key = operation_run_storage_key(&admitted_plan.plan, request.execution_attempt_key)?;
    let data_root = absolute_data_root(&request.app_config.data_dir)?;
    std::fs::create_dir_all(&data_root).map_err(|_| super::super::Error::Io("operation pack data directory create"))?;
    let store = match existing_store {
        Some(store) => store.clone(),
        None => {
            let store_path = crate::config::store_path(&data_root);
            crate::store::Store::new(&store_path).map_err(|error| super::super::Error::Diagnostic(error.to_string()))?
        }
    };
    let credentials = crate::operation::shell::environment_provider_for_plan(&admitted_plan.plan);
    let direct = crate::operation::shell::run_direct_with_options(
        crate::operation::shell::DirectRunRequest {
            store: &store,
            plan: &admitted_plan.plan,
            authority_provider: authority.as_ref(),
            process: &process,
            credentials: &credentials,
            clock: &crate::operation::shell::SystemClock,
            cancellation: request.cancellation,
            pack_bindings: &pack_bindings,
        },
        crate::operation::shell::DirectRunOptions {
            storage_key: Some(&storage_key),
            timeout_secs_override: effective_timeout_override,
        },
    )?;
    let run_id = direct.record.run_id.0;
    let operation_state = direct.record.state;
    let diagnostic = direct.record.diagnostic.clone();
    let mut operation_data_version = None;
    let mut references = Vec::new();
    let mut published_output = None;
    if let Some(output) = direct.output {
        let plane = crate::operation_data::Plane::open_with_store(store.clone(), &data_root)
            .map_err(|error| super::super::Error::from(error).post_dispatch())?;
        let retained_output = (operation_state == crate::operation::RunState::Completed).then(|| output.clone());
        let mut draft = operation_record_draft(
            &request.admitted.candidate.pack_identity,
            &admitted_plan.plan,
            run_id,
            request.sequence,
            output,
        );
        if operation_state != crate::operation::RunState::Completed {
            // Only an adapter that returns a bounded diagnostic for a
            // non-success observation reaches this branch; it is never a result.
            draft.outcome = NON_AUTHORITATIVE_OUTCOME.to_string();
        }
        let (metadata, _) = plane
            .publish(&draft, &crate::operation_data::AdmissionPolicy {
                allow_sensitive: false,
                prohibited_fragments: request.prohibited_fragments,
            })
            .map_err(|error| super::super::Error::from(error).post_dispatch())?;
        operation_data_version = Some(metadata.version_identity.clone());
        references.push(super::super::analyzer::DataReference {
            version_identity: metadata.version_identity,
            content_identity: metadata.payload.content_identity,
        });
        published_output = retained_output;
    }
    let analyzers = run_analyzers(&request, &process, run_id, operation_state, &references, &store, &data_root)
        .map_err(super::super::Error::post_dispatch)?;
    let analyzer_outcomes = analyzers.outcomes;
    let cancelled = (operation_state == crate::operation::RunState::Unknown
        && diagnostic == "operation process was cancelled")
        || analyzers.cancelled;
    let is_operation_completed =
        operation_state == crate::operation::RunState::Completed && operation_data_version.is_some();
    let is_parent_completed =
        !analyzers.cancelled && super::super::analyzer::parent_succeeded(is_operation_completed, &analyzer_outcomes);
    let status = if is_parent_completed {
        Status::Completed
    } else if operation_state == crate::operation::RunState::Unknown {
        Status::Unknown
    } else {
        Status::Failed
    };
    let output = (status == Status::Completed).then_some(published_output).flatten();
    Ok(ExecutionOutcome {
        report: Report {
            pack_identity: request.admitted.candidate.pack_identity.clone(),
            lock_identity: request.admitted.lock.identity.clone(),
            invocation_identity: admitted_plan.plan.identity,
            run_id,
            operation_state,
            status,
            operation_data_version,
            analyzer_outcomes,
            component: None,
            effect_run_ids: Vec::new(),
            output_content_omitted: true,
            credentials_omitted: true,
            private_paths_omitted: true,
        },
        output,
        diagnostic: (!diagnostic.is_empty()).then_some(diagnostic),
        cancelled,
    })
}

pub(crate) fn preview_method_side_effect(
    pack_root: &std::path::Path,
    admitted: &super::super::model::AdmittedPack,
    method_name: &str,
) -> Result<crate::operation::model::SideEffectClass, super::super::Error> {
    super::super::admission::validate_lock(&admitted.candidate, &admitted.lock)?;
    let matches = admitted
        .candidate
        .manifest
        .operations
        .iter()
        .filter(|operation| operation.methods.iter().any(|method| method == method_name))
        .collect::<Vec<_>>();
    let operation = match matches.as_slice() {
        [operation] => *operation,
        [] => return Err(super::super::Error::Invalid("pack operation method")),
        [_, ..] => return Err(super::super::Error::Invalid("pack operation method ambiguity")),
    };
    let catalog_bytes = super::read_content(pack_root, &admitted.candidate, &operation.catalog_content_id)?;
    let catalog_source =
        std::str::from_utf8(&catalog_bytes).map_err(|_| super::super::Error::Invalid("operation catalog UTF-8"))?;
    let pack_bindings =
        admitted_pack_bindings_from_source(pack_root, admitted, &operation.catalog_content_id, catalog_source)?;
    let catalog = crate::operation::format::load_catalog_for_pack_from_source(catalog_source, &pack_bindings)?;
    let operation_type =
        catalog.types.get(&operation.type_id).ok_or(super::super::Error::Invalid("pack operation type"))?;
    let method = operation_type
        .definition
        .methods
        .iter()
        .find(|method| method.name == method_name)
        .ok_or(super::super::Error::Invalid("pack operation method"))?;
    Ok(method.side_effect)
}

pub(super) fn admitted_pack_bindings_from_source(
    pack_root: &std::path::Path,
    admitted: &super::super::model::AdmittedPack,
    catalog_content_id: &str,
    catalog_source: &str,
) -> Result<Vec<crate::operation::AdmittedPackBinding>, super::super::Error> {
    super::validate_path_no_symlinks(pack_root, true)?;
    let canonical_pack_root =
        std::fs::canonicalize(pack_root).map_err(|_| super::super::Error::Io("pack root canonicalization"))?;
    let pack_root_text =
        canonical_pack_root.to_str().ok_or(super::super::Error::Invalid("pack root path"))?.to_string();
    let decoded_catalog = crate::operation::format::decode_catalog_from_source(catalog_source)?;
    let manifest = &admitted.candidate.manifest;
    let mut bindings = Vec::with_capacity(manifest.operations.len());
    for binding in &manifest.operations {
        if binding.catalog_content_id != catalog_content_id {
            continue;
        }
        let runtime = manifest
            .runtimes
            .iter()
            .find(|runtime| runtime.id == binding.runtime_id)
            .ok_or(super::super::Error::Invalid("pack operation runtime"))?;
        if runtime.kind != crate::operation::runtime::BOUNDED_PROCESS_RUNTIME_KIND
            || runtime.wasm.is_some()
            || !runtime.platforms.contains(&admitted.lock.platform)
            || crate::operation::runtime::pack::is_builtin_runtime_key(&binding.launch_label)
        {
            continue;
        }
        let executable_path = super::content_path(pack_root, &admitted.candidate, &runtime.content_id)?;
        let executor_identity = crate::operation::identity::executor_file(&executable_path)?;
        let executable_text = executable_path
            .to_str()
            .ok_or(super::super::Error::Invalid("pack runtime executable path"))?
            .to_string();
        let mut method_side_effects = std::collections::BTreeMap::new();
        if let Some(op_type) = decoded_catalog
            .types
            .iter()
            .find(|op_type| op_type.id == binding.type_id && op_type.revision == binding.type_revision)
        {
            for method in &op_type.methods {
                if binding.methods.iter().any(|declared| declared == &method.name) {
                    method_side_effects.insert(method.name.clone(), method.side_effect);
                }
            }
        }
        bindings.push(crate::operation::AdmittedPackBinding {
            type_id: binding.type_id.clone(),
            type_revision: binding.type_revision.clone(),
            launch_label: binding.launch_label.clone(),
            pack_root: pack_root_text.clone(),
            executable_path: executable_text,
            executor_identity,
            methods: binding.methods.clone(),
            method_side_effects,
            capabilities: runtime.capabilities.clone(),
            timeout_secs: runtime.timeout_seconds,
            input_bytes: runtime.input_bytes,
            output_bytes: runtime.output_bytes,
        });
    }
    Ok(bindings)
}

fn build_authority_provider(
    admitted_plan: &crate::operation::cli::AdmittedPlan,
    pack_bindings: &[crate::operation::AdmittedPackBinding],
    mutation_approval_digest: Option<&str>,
    timeout_secs_override: Option<u64>,
) -> Result<Box<dyn crate::engine::effect::execution::RunContextProvider>, super::super::Error> {
    let operation_type = admitted_plan
        .catalog
        .types
        .get(&admitted_plan.plan.type_id)
        .ok_or(super::super::Error::Invalid("pack operation type"))?;
    let method = operation_type
        .definition
        .methods
        .iter()
        .find(|method| method.name == admitted_plan.plan.method)
        .ok_or(super::super::Error::Invalid("pack operation method"))?;
    match (method.side_effect, mutation_approval_digest) {
        (crate::operation::model::SideEffectClass::ReadOnly, None) => {
            Ok(Box::new(crate::operation::shell::LocalReadOnlyAuthorityProvider::new_for_pack_with_timeout(
                &admitted_plan.catalog,
                &admitted_plan.instance,
                &admitted_plan.plan,
                pack_bindings,
                timeout_secs_override,
            )?))
        }
        (crate::operation::model::SideEffectClass::Mutation, Some(approval_digest)) => {
            Ok(Box::new(crate::operation::shell::ApprovalBoundMutationAuthorityProvider::new_with_timeout(
                &admitted_plan.catalog,
                &admitted_plan.instance,
                &admitted_plan.plan,
                pack_bindings,
                approval_digest,
                timeout_secs_override,
            )?))
        }
        (crate::operation::model::SideEffectClass::Mutation, None) => Err(super::super::Error::Invalid(
            "mutating pack operation requires an explicit mutation approval digest",
        )),
        (crate::operation::model::SideEffectClass::ReadOnly, Some(_)) => {
            Err(super::super::Error::Invalid("read-only pack operation does not accept a mutation approval digest"))
        }
    }
}

fn select_operation<'a>(
    request: &'a Request<'_>,
) -> Result<&'a super::super::model::OperationBinding, super::super::Error> {
    let matches = request
        .admitted
        .candidate
        .manifest
        .operations
        .iter()
        .filter(|operation| operation.methods.iter().any(|method| method == request.method))
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [operation] => Ok(operation),
        [] => Err(super::super::Error::Invalid("pack operation method")),
        [_, ..] => Err(super::super::Error::Invalid("pack operation method ambiguity")),
    }
}

fn select_runtime<'a>(
    request: &'a Request<'_>,
    operation: &super::super::model::OperationBinding,
) -> Result<&'a super::super::model::RuntimeArtifact, super::super::Error> {
    let runtime = request
        .admitted
        .candidate
        .manifest
        .runtimes
        .iter()
        .find(|runtime| runtime.id == operation.runtime_id)
        .ok_or(super::super::Error::Invalid("pack operation runtime"))?;
    if !runtime.platforms.contains(&request.admitted.lock.platform)
        || !matches!(runtime.kind.as_str(), "bounded_process" | "wasm-component")
    {
        return Err(super::super::Error::Invalid("pack runtime platform or class"));
    }
    Ok(runtime)
}

fn validate_plan_binding(
    plan: &crate::operation::InvocationPlan,
    operation: &super::super::model::OperationBinding,
    runtime: &super::super::model::RuntimeArtifact,
    executable_path: &std::path::Path,
    method: &str,
) -> Result<(), super::super::Error> {
    let expected_executable =
        executable_path.to_str().ok_or(super::super::Error::Invalid("pack runtime executable path"))?;
    let expected_executor_identity = crate::operation::identity::executor_file(executable_path)?;
    if plan.type_id != operation.type_id
        || plan.type_revision != operation.type_revision
        || plan.method != method
        || !operation.methods.iter().any(|declared| declared == method)
        || !crate::operation::runtime::pack::is_generic_pack_runtime_kind(&plan.runtime.kind)
        || plan.runtime.key != operation.launch_label
        || plan.runtime.executable_path != expected_executable
        || plan.runtime.executor_identity != expected_executor_identity
        || plan.capabilities.iter().any(|capability| !runtime.capabilities.contains(capability))
        || plan.bounds.timeout_seconds > runtime.timeout_seconds
        || plan.bounds.input_bytes > runtime.input_bytes
        || plan.bounds.output_bytes > runtime.output_bytes
    {
        return Err(super::super::Error::Invalid("pack invocation binding"));
    }
    Ok(())
}

pub(super) fn absolute_data_root(path: &std::path::Path) -> Result<std::path::PathBuf, super::super::Error> {
    if !path.is_absolute() {
        return Err(super::super::Error::Invalid("operation pack data root"));
    }
    Ok(path.to_path_buf())
}

pub(super) fn read_external_instances_source(path: &std::path::Path) -> Result<String, super::super::Error> {
    super::validate_path_no_symlinks(path, false)?;
    let bytes = super::read_bounded_regular(path, super::super::model::MAXIMUM_MANIFEST_BYTES)?;
    String::from_utf8(bytes).map_err(|_| super::super::Error::Invalid("operation instances UTF-8"))
}

pub(super) fn operation_record_draft(
    pack_identity: &str,
    plan: &crate::operation::InvocationPlan,
    run_id: u64,
    sequence: u64,
    output: serde_json::Value,
) -> crate::operation_data::RecordDraft {
    let selectable_paths = match &output {
        serde_json::Value::Object(object) => object.keys().map(|key| vec![key.clone()]).collect(),
        _ => Vec::new(),
    };
    let mut tags = std::collections::BTreeMap::new();
    tags.insert("pack_identity".to_string(), pack_identity.to_string());
    crate::operation_data::RecordDraft {
        logical_key: format!("pack.{}.{}.{}", plan.type_id, plan.instance_id, plan.method),
        sequence,
        producer: crate::operation_data::Producer {
            operation_type: plan.type_id.clone(),
            type_revision: plan.type_revision.clone(),
            instance: plan.instance_id.clone(),
            method: plan.method.clone(),
            invocation: plan.identity.clone(),
            run_id,
            node: "operation-pack".to_string(),
            workflow_revision: plan.identity.clone(),
        },
        output_name: "result".to_string(),
        output_contract_identity: plan.output_contract_identity.clone(),
        tags,
        sensitivity: crate::operation_data::SensitivityClass::Internal,
        lifetime: crate::operation_data::Lifetime::Retained,
        retention: crate::operation_data::RetentionPolicy {
            identity: super::super::identity::content_identity(format!("retained:{pack_identity}").as_bytes()),
            maximum_versions: None,
        },
        outcome: "completed".to_string(),
        payload: crate::operation_data::PayloadDraft::Resource {
            schema_identity: plan.output_contract_identity.clone(),
            selectable_paths,
            value: output,
        },
        required_non_claims: crate::operation_data::REQUIRED_NON_CLAIMS.map(str::to_string).to_vec(),
    }
}

include!("execution/analyzers.rs");
