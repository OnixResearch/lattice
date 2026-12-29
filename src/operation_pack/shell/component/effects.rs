//! Effect proposals re-enter existing operation authority and durable owners.

use crate::operation_pack::wasm_output::EffectIntent;

struct AdmittedEffect {
    operation: crate::operation::cli::AdmittedPlan,
    authority: crate::operation::shell::LocalReadOnlyAuthorityProvider,
    pack_bindings: Vec<crate::operation::AdmittedPackBinding>,
    effective_timeout_override: Option<u64>,
    storage_key: String,
}

pub(super) struct Failure {
    pub class: super::Class,
    pub run_ids: Vec<u64>,
}

fn execute_single_effect(
    request: &super::super::execution::Request<'_>,
    store: &crate::store::Store,
    process: &crate::process::core::RuntimeConfig,
    effect: &AdmittedEffect,
    run_ids: &mut Vec<u64>,
) -> Result<(), super::Class> {
    let credentials = crate::operation::shell::environment_provider_for_plan(&effect.operation.plan);
    let result = crate::operation::shell::run_direct_with_options(
        crate::operation::shell::DirectRunRequest {
            store,
            plan: &effect.operation.plan,
            authority_provider: &effect.authority,
            process,
            credentials: &credentials,
            clock: &crate::operation::shell::SystemClock,
            cancellation: request.cancellation,
            pack_bindings: &effect.pack_bindings,
        },
        crate::operation::shell::DirectRunOptions {
            storage_key: Some(&effect.storage_key),
            timeout_secs_override: effect.effective_timeout_override,
        },
    )
    .map_err(|_| super::Class::Unknown)?;
    run_ids.push(result.record.run_id.0);
    match result.record.state {
        crate::operation::RunState::Completed => Ok(()),
        crate::operation::RunState::Started | crate::operation::RunState::Unknown => {
            if result.record.diagnostic == "operation process was cancelled" {
                Err(super::Class::Cancelled)
            } else if result.record.diagnostic == "operation process timed out" {
                Err(super::Class::DeadlineExceeded)
            } else {
                Err(super::Class::Unknown)
            }
        }
        crate::operation::RunState::Failed => Err(super::Class::Denied),
    }
}

// r[impl lattice.operation_packs_wasm.effects]
// r[impl lattice.operation_packs_wasm.fallback]
pub(super) fn execute(
    request: &super::super::execution::Request<'_>,
    parent_plan: &crate::operation::InvocationPlan,
    store: &crate::store::Store,
    intents: &[EffectIntent],
) -> Result<Vec<u64>, Failure> {
    // Admit the complete set before the first external effect. A malformed
    // later intent must not cause a partially admitted set to run.
    let process = request.app_config.effective_agent_runtime().local_process;
    let mut admitted = Vec::with_capacity(intents.len());
    for intent in intents {
        let plan = admit(request, parent_plan, &process, intent).map_err(|_| Failure {
            class: super::Class::Denied,
            run_ids: Vec::new(),
        })?;
        admitted.push(plan);
    }
    let mut run_ids = Vec::with_capacity(admitted.len());
    for effect in admitted {
        if let Err(class) = execute_single_effect(request, store, &process, &effect, &mut run_ids) {
            return Err(Failure { class, run_ids });
        }
    }
    Ok(run_ids)
}

fn validate_effect_scope(
    plan: &crate::operation::InvocationPlan,
    parent_plan: &crate::operation::InvocationPlan,
    operation: &crate::operation_pack::model::OperationBinding,
    runtime: &crate::operation_pack::model::RuntimeArtifact,
    intent: &EffectIntent,
) -> Result<(), crate::operation_pack::Error> {
    if plan.type_id != intent.type_id
        || plan.type_revision != intent.type_revision
        || plan.method != intent.method
        || plan.runtime.key != operation.launch_label
        || plan.capabilities.iter().any(|capability| {
            !runtime.capabilities.contains(capability) || !parent_plan.capabilities.contains(capability)
        })
        || plan.bounds.timeout_seconds > runtime.timeout_seconds
        || plan.bounds.input_bytes > runtime.input_bytes
        || plan.bounds.output_bytes > runtime.output_bytes
        || !bounds_fit_within(&plan.bounds, &parent_plan.bounds)
    {
        return Err(crate::operation_pack::Error::Invalid("component effect scope"));
    }
    Ok(())
}

fn bounds_fit_within(child: &crate::operation::Bounds, parent: &crate::operation::Bounds) -> bool {
    child.timeout_seconds <= parent.timeout_seconds
        && child.input_bytes <= parent.input_bytes
        && child.output_bytes <= parent.output_bytes
        && child.artifact_bytes <= parent.artifact_bytes
}

fn effective_timeout_override(
    request_override: Option<u64>,
    runtime_timeout_seconds: u64,
    parent_timeout_seconds: u64,
) -> Option<u64> {
    match request_override {
        Some(secs) => Some(secs.min(runtime_timeout_seconds).min(parent_timeout_seconds)),
        None if parent_timeout_seconds < runtime_timeout_seconds => Some(parent_timeout_seconds),
        None => None,
    }
}

fn admit(
    request: &super::super::execution::Request<'_>,
    parent_plan: &crate::operation::InvocationPlan,
    process: &crate::process::core::RuntimeConfig,
    intent: &EffectIntent,
) -> Result<AdmittedEffect, crate::operation_pack::Error> {
    let operation = request
        .admitted
        .candidate
        .manifest
        .operations
        .iter()
        .find(|operation| {
            operation.type_id == intent.type_id
                && operation.type_revision == intent.type_revision
                && operation.methods.contains(&intent.method)
        })
        .ok_or(crate::operation_pack::Error::Invalid("component effect operation"))?;
    let runtime = request
        .admitted
        .candidate
        .manifest
        .runtimes
        .iter()
        .find(|runtime| {
            runtime.id == operation.runtime_id && runtime.kind == "bounded_process" && runtime.wasm.is_none()
        })
        .ok_or(crate::operation_pack::Error::Invalid("component recursive or alternate effect runtime"))?;
    let effective_timeout_override = effective_timeout_override(
        request.timeout_secs_override,
        runtime.timeout_seconds,
        parent_plan.bounds.timeout_seconds,
    );
    let catalog_bytes =
        super::super::read_content(request.pack_root, &request.admitted.candidate, &operation.catalog_content_id)?;
    let catalog_source = std::str::from_utf8(&catalog_bytes)
        .map_err(|_| crate::operation_pack::Error::Invalid("operation catalog UTF-8"))?;
    let instances_source = super::super::execution::read_external_instances_source(request.instances_path)?;
    let executable = super::super::content_path(request.pack_root, &request.admitted.candidate, &runtime.content_id)?;
    let pack_bindings = super::super::execution::admitted_pack_bindings_from_source(
        request.pack_root,
        request.admitted,
        &operation.catalog_content_id,
        catalog_source,
    )?;
    let arguments = serde_json::to_string(&intent.arguments).map_err(|_| crate::operation_pack::Error::Encoding)?;
    let admitted = crate::operation::cli::admit_for_pack_sources_with_options(
        crate::operation::cli::VerifiedPlanSources {
            catalog_source,
            instances_source: &instances_source,
            instance_id: &intent.instance_id,
            method: &intent.method,
            arguments_json: &arguments,
            executable_path: &executable,
        },
        &crate::operation::cli::PackAdmissionOptions {
            process_runtime: process,
            pack_bindings: &pack_bindings,
            allow_mutation: false,
        },
    )?;
    validate_effect_scope(&admitted.plan, parent_plan, operation, runtime, intent)?;
    let authority = crate::operation::shell::LocalReadOnlyAuthorityProvider::new_for_pack_with_timeout(
        &admitted.catalog,
        &admitted.instance,
        &admitted.plan,
        &pack_bindings,
        effective_timeout_override,
    )?;
    let storage_key =
        super::super::execution::operation_run_storage_key(&admitted.plan, request.execution_attempt_key)?;
    Ok(AdmittedEffect {
        operation: admitted,
        authority,
        pack_bindings,
        effective_timeout_override,
        storage_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(timeout_seconds: u64) -> crate::operation::Bounds {
        crate::operation::Bounds {
            timeout_seconds,
            input_bytes: 4_096,
            output_bytes: 4_096,
            artifact_bytes: 4_096,
        }
    }

    #[test]
    fn effect_timeout_is_capped_by_parent_plan_bounds() {
        assert_eq!(effective_timeout_override(None, 60, 2), Some(2));
        assert_eq!(effective_timeout_override(None, 1, 60), None);
        assert_eq!(effective_timeout_override(Some(30), 60, 2), Some(2));
        assert_eq!(effective_timeout_override(Some(30), 10, 60), Some(10));
        assert_eq!(effective_timeout_override(Some(3), 10, 60), Some(3));
    }

    #[test]
    fn effect_bounds_cannot_expand_parent_plan_bounds() {
        assert!(bounds_fit_within(&bounds(1), &bounds(1)));
        assert!(!bounds_fit_within(&bounds(2), &bounds(1)));
        let mut wider_input = bounds(1);
        wider_input.input_bytes = 8_192;
        assert!(!bounds_fit_within(&wider_input, &bounds(1)));
        let mut wider_output = bounds(1);
        wider_output.output_bytes = 8_192;
        assert!(!bounds_fit_within(&wider_output, &bounds(1)));
        let mut wider_artifact = bounds(1);
        wider_artifact.artifact_bytes = 8_192;
        assert!(!bounds_fit_within(&wider_artifact, &bounds(1)));
    }
}
