fn validate_type_shape(
    definition: &super::model::OperationType,
    pack_bindings: &[super::model::AdmittedPackBinding],
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    if !super::identity::valid_identifier(&definition.id) {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::InvalidValue,
            format!("{path}.id"),
            "operation type id is not canonical",
        ));
    }
    if definition.schema_version != super::model::TYPE_SCHEMA_VERSION {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::Schema,
            format!("{path}.schema_version"),
            "operation type schema version is unsupported",
        ));
    }
    if definition.description.is_empty() || definition.description.len() > super::model::MAXIMUM_DESCRIPTION_BYTES {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::Limit,
            format!("{path}.description"),
            "operation type description is outside the admitted bounds",
        ));
    }
    if !super::identity::validate(&definition.revision) {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::InvalidIdentity,
            format!("{path}.revision"),
            "operation type revision is not a canonical BLAKE3 identity",
        ));
    }
    validate_ordered_identifiers(&definition.tags, super::model::MAXIMUM_TAGS, &format!("{path}.tags"), diagnostics);
    validate_methods(definition, path, diagnostics);
    let pack_binding = find_admitted_pack_binding(definition, pack_bindings);
    validate_runtime(&definition.runtime, pack_binding.is_some(), path, diagnostics);
    validate_execution_requirements(definition, path, diagnostics);
    validate_capabilities(&definition.capabilities, &format!("{path}.capabilities"), diagnostics);
    validate_credentials(&definition.credential_bindings, path, diagnostics);
    validate_runtime_profile(definition, pack_binding, path, diagnostics);
    validate_bounds(definition.bounds, path, diagnostics);
    if definition.required_non_claims
        != super::model::REQUIRED_NON_CLAIMS.iter().map(|claim| (*claim).to_string()).collect::<Vec<_>>()
    {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::InvalidValue,
            format!("{path}.required_non_claims"),
            "operation type does not contain the exact required non-claims",
        ));
    }
}

fn find_admitted_pack_binding<'a>(
    definition: &super::model::OperationType,
    pack_bindings: &'a [super::model::AdmittedPackBinding],
) -> Option<&'a super::model::AdmittedPackBinding> {
    if !super::runtime::pack::is_generic_pack_runtime(&definition.runtime) {
        return None;
    }
    pack_bindings.iter().find(|binding| {
        binding.type_id == definition.id
            && binding.type_revision == definition.revision
            && binding.launch_label == definition.runtime.key
            && binding.executor_identity == definition.runtime.executor_identity
    })
}

fn validate_runtime_profile(
    definition: &super::model::OperationType,
    pack_binding: Option<&super::model::AdmittedPackBinding>,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    if super::runtime::component::runtime_is_component(&definition.runtime) {
        if !super::runtime::component::type_is_supported(definition) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::RuntimeUnavailable,
                format!("{path}.runtime"),
                "component operation exceeds the import-free adapter profile",
            ));
        }
    } else if crate::render::operation::is_runtime(&definition.runtime) {
        if !crate::render::operation::type_is_supported(definition) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::RuntimeUnavailable,
                format!("{path}.runtime"),
                "render operation differs from the exact artifact-bound consumer profile",
            ));
        }
    } else if crate::inet::route::is_runtime(&definition.runtime) {
        diagnostics.extend(crate::inet::route::type_diagnostic(definition, path));
    } else if crate::chaoscontrol::route::is_runtime(&definition.runtime) {
        diagnostics.extend(crate::chaoscontrol::route::type_diagnostic(definition, path));
    } else if super::runtime::mantle::is_runtime(&definition.runtime) {
        if !super::runtime::mantle::type_is_supported(definition) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::RuntimeUnavailable,
                format!("{path}.runtime"),
                "mantle operation differs from the closed mantle.workspace adapter profile",
            ));
        }
    } else if let Some(binding) = pack_binding {
        validate_admitted_pack_profile(definition, binding, path, diagnostics);
    } else {
        validate_cairn_profile(definition, path, diagnostics);
    }
}

fn validate_admitted_pack_profile(
    definition: &super::model::OperationType,
    binding: &super::model::AdmittedPackBinding,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    use super::backend::ExecutionFormat;
    use super::backend::FilesystemSemantics;
    use super::backend::IsolationClaim;
    use super::backend::PeripheralNeed;
    use super::backend::PersistenceNeed;
    use super::backend::ProcessModel;
    use super::backend::TerminalNeed;
    let req = &definition.execution_requirements;
    let is_all_read_only = definition
        .methods
        .iter()
        .all(|method| method.side_effect == super::model::SideEffectClass::ReadOnly);
    let side_effect_consistent = !is_all_read_only
        || (req.filesystem != FilesystemSemantics::WritableWorkspace
            && req.persistence != PersistenceNeed::DurableWorkspace);
    let execution_ok = req.format == ExecutionFormat::NativeBinary
        && matches!(req.process, ProcessModel::SingleProcess | ProcessModel::ProcessTree)
        && req.isolation == IsolationClaim::GuardedProcessIsolation
        && req.terminal == TerminalNeed::NoTerminal
        && req.peripheral == PeripheralNeed::NoPeripheral
        && side_effect_consistent;
    let capabilities_ok = definition.capabilities.iter().all(|cap| binding.capabilities.contains(cap));
    let binding_bounds_ok = binding.timeout_secs >= super::model::MINIMUM_POSITIVE_BOUND
        && binding.timeout_secs <= super::model::MAXIMUM_TIMEOUT_SECONDS
        && binding.input_bytes > 0
        && binding.input_bytes <= super::model::MAXIMUM_OPERATION_BYTES
        && binding.output_bytes > 0
        && binding.output_bytes <= super::model::MAXIMUM_OPERATION_BYTES;
    let bounds_ok = binding_bounds_ok
        && definition.bounds.timeout_seconds <= binding.timeout_secs
        && definition.bounds.input_bytes <= binding.input_bytes
        && definition.bounds.output_bytes <= binding.output_bytes;
    let pack_root_ok = super::runtime::is_clean_absolute_path(&binding.pack_root);
    let methods_ok = definition.methods.iter().all(|method| {
        if !super::runtime::pack::valid_pack_identifier(&method.name)
            || !binding.methods.iter().any(|declared| declared == &method.name)
            || binding.method_side_effect(&method.name) != Some(method.side_effect)
        {
            return false;
        }
        if method.side_effect == super::model::SideEffectClass::Mutation {
            let approval_field_count = method
                .arguments
                .fields
                .iter()
                .filter(|field| super::schema::is_approval_digest_key(&field.name))
                .count();
            let valid_approval_field = method.arguments.fields.iter().any(|field| {
                field.required && super::schema::field_is_valid_mutation_approval_digest(field)
            });
            method.arguments.deny_unknown_fields && approval_field_count == 1 && valid_approval_field
        } else {
            true
        }
    });
    if !execution_ok || !capabilities_ok || !bounds_ok || !pack_root_ok || !methods_ok {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::RuntimeUnavailable,
            format!("{path}.runtime"),
            "admitted pack operation exceeds bounded process execution, capability, approval, or resource bounds",
        ));
    }
}

fn validate_methods(
    definition: &super::model::OperationType,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    if definition.methods.is_empty() || definition.methods.len() > super::model::MAXIMUM_TYPE_METHODS {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::Limit,
            format!("{path}.methods"),
            "operation method count is outside the admitted bounds",
        ));
    }
    let mut names = BTreeSet::new();
    let mut previous = None;
    for method in definition.methods.iter().take(super::model::MAXIMUM_TYPE_METHODS) {
        let method_path = format!("{path}.methods.{}", method.name);
        if !super::identity::valid_identifier(&method.name) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::InvalidValue,
                &method_path,
                "operation method name is not canonical",
            ));
        }
        if !names.insert(method.name.as_str()) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::Duplicate,
                &method_path,
                "operation method name is duplicated",
            ));
        }
        if previous.is_some_and(|value: &str| value >= method.name.as_str()) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::InvalidValue,
                format!("{path}.methods"),
                "operation methods must be ordered by canonical name",
            ));
        }
        previous = Some(method.name.as_str());
        if method.description.is_empty() || method.description.len() > super::model::MAXIMUM_DESCRIPTION_BYTES {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::Limit,
                format!("{method_path}.description"),
                "operation method description is outside the admitted bounds",
            ));
        }
        diagnostics.extend(super::schema::validate_contract_for_side_effect(
            &method.arguments,
            &format!("{method_path}.arguments"),
            method.side_effect == super::model::SideEffectClass::Mutation,
        ));
        diagnostics.extend(super::schema::validate_contract(&method.output, &format!("{method_path}.output")));
        validate_sorted_unique(
            &method.preflight,
            super::model::MAXIMUM_PREFLIGHT_CHECKS,
            &format!("{method_path}.preflight"),
            diagnostics,
        );
        validate_capabilities(&method.capabilities, &format!("{method_path}.capabilities"), diagnostics);
        if method.capabilities.iter().any(|capability| !definition.capabilities.contains(capability)) {
            diagnostics.push(super::diagnostic(
                super::model::DiagnosticCode::CapabilityDenied,
                format!("{method_path}.capabilities"),
                "method capability is not declared by its operation type",
            ));
        }
    }
}

fn validate_runtime(
    runtime: &super::model::RuntimeRequirement,
    is_admitted_pack_runtime: bool,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    if !super::identity::valid_identifier(&runtime.kind) || !super::identity::valid_identifier(&runtime.key) {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::InvalidValue,
            format!("{path}.runtime"),
            "runtime kind or key is not canonical",
        ));
    }
    let is_cairn =
        runtime.kind == super::runtime::CAIRN_RUNTIME_KIND && runtime.key == super::runtime::CAIRN_RUNTIME_KEY;
    let is_profile_runtime = crate::render::operation::is_runtime(runtime)
        || crate::inet::route::is_runtime(runtime)
        || crate::chaoscontrol::route::is_runtime(runtime)
        || super::runtime::mantle::is_runtime(runtime);
    if !is_cairn
        && !super::runtime::component::runtime_is_component(runtime)
        && !is_profile_runtime
        && !is_admitted_pack_runtime
    {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::RuntimeUnavailable,
            format!("{path}.runtime"),
            "operation runtime binding is not present in the closed runtime registry",
        ));
    }
    if !super::identity::validate(&runtime.executor_identity) {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::InvalidIdentity,
            format!("{path}.runtime.executor_identity"),
            "runtime executor identity is not canonical",
        ));
    }
}

fn validate_execution_requirements(
    definition: &super::model::OperationType,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    if definition.execution_requirements.validate().is_err() {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::BackendDenied,
            format!("{path}.execution_requirements"),
            "operation execution requirements are incomplete or unbounded",
        ));
    }
}

fn validate_cairn_profile(
    definition: &super::model::OperationType,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    let method_names = definition
        .methods
        .iter()
        .take(super::model::MAXIMUM_TYPE_METHODS)
        .map(|method| method.name.as_str())
        .collect::<Vec<_>>();
    let is_method_set_exact = method_names == CAIRN_PILOT_METHODS;
    let is_method_contract_set_exact =
        definition.methods.iter().take(super::model::MAXIMUM_TYPE_METHODS).all(|method| {
            method.arguments.fields.is_empty()
                && method.arguments.deny_unknown_fields
                && method.preflight == CAIRN_PILOT_PREFLIGHT
                && method.capabilities == CAIRN_PILOT_CAPABILITIES
                && method.side_effect == super::model::SideEffectClass::ReadOnly
        });
    let is_type_contract_exact = definition.id == super::readiness::CAIRN_PILOT_TYPE_ID
        && definition.capabilities == CAIRN_PILOT_CAPABILITIES
        && definition.credential_bindings.is_empty()
        && definition.execution_requirements == super::backend::ExecutionRequirements::cairn_read_only();
    if !is_method_set_exact || !is_method_contract_set_exact || !is_type_contract_exact {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::RuntimeUnavailable,
            format!("{path}.runtime"),
            "operation type does not match the closed Cairn read-only adapter profile",
        ));
    }
}

fn validate_credentials(
    bindings: &[super::model::CredentialBinding],
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    if bindings.len() > super::model::MAXIMUM_CREDENTIAL_BINDINGS {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::Limit,
            format!("{path}.credential_bindings"),
            "credential binding count exceeds the admitted limit",
        ));
    }
    let names = bindings
        .iter()
        .take(super::model::MAXIMUM_CREDENTIAL_BINDINGS)
        .map(|binding| binding.name.clone())
        .collect::<Vec<_>>();
    validate_ordered_identifiers(
        &names,
        super::model::MAXIMUM_CREDENTIAL_BINDINGS,
        &format!("{path}.credential_bindings"),
        diagnostics,
    );
}

pub(crate) fn validate_bounds(
    bounds: super::model::Bounds,
    path: &str,
    diagnostics: &mut Vec<super::model::Diagnostic>,
) {
    let is_timeout_valid = bounds.timeout_seconds >= super::model::MINIMUM_POSITIVE_BOUND
        && bounds.timeout_seconds <= super::model::MAXIMUM_TIMEOUT_SECONDS;
    let is_byte_bound_set_valid = [bounds.input_bytes, bounds.output_bytes, bounds.artifact_bytes]
        .into_iter()
        .all(|bound| bound > 0 && bound <= super::model::MAXIMUM_OPERATION_BYTES);
    if !is_timeout_valid || !is_byte_bound_set_valid {
        diagnostics.push(super::diagnostic(
            super::model::DiagnosticCode::Limit,
            format!("{path}.bounds"),
            "operation bounds are not positive and bounded",
        ));
    }
}
