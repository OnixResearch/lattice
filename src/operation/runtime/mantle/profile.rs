//! Closed operation-catalog profile, pure logical runtime identity, and plan admission
//! contracts for `mantle.workspace`.

const MANTLE_TIMEOUT_SECONDS: u64 = 300;
const MANTLE_INPUT_BYTES: usize = 8_192;
const MANTLE_OUTPUT_BYTES: usize = 4_194_304;
const MANTLE_ARTIFACT_BYTES: usize = 65_536;

const MANTLE_MEMORY_BYTES: u64 = 536_870_912;
const MANTLE_STORAGE_BYTES: u64 = 1_073_741_824;
const MANTLE_CPU_MILLISECONDS: u64 = 300_000;
const MANTLE_WALL_MILLISECONDS: u64 = 300_000;

const PREFLIGHT_CHECKS: [crate::operation::model::PreflightCheck; 4] = [
    crate::operation::model::PreflightCheck::RuntimeAvailable,
    crate::operation::model::PreflightCheck::ExecutableAvailable,
    crate::operation::model::PreflightCheck::RepositoryRootAdmitted,
    crate::operation::model::PreflightCheck::CredentialReferencesValid,
];

/// Pure deterministic logical executor identity used at workflow load/lint/plan time
/// (zero host filesystem, PATH, or environment I/O).
pub fn logical_executor_identity() -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(super::types::MANTLE_LOGICAL_EXECUTOR_DOMAIN.as_bytes());
    hasher.update(&[0]);
    hasher.update(super::types::MANTLE_RUNTIME_KEY.as_bytes());
    let identity = format!("{}{}", crate::operation::model::BLAKE3_PREFIX, hasher.finalize().to_hex());
    debug_assert!(crate::operation::identity::validate(&identity));
    identity
}

/// Returns true when `plan` carries the pure logical workflow runtime identity whose
/// concrete `mantle` binary is resolved strictly from the trusted host runtime on execution.
pub fn is_logical_runtime_plan(plan: &crate::operation::model::InvocationPlan) -> bool {
    super::uses_runtime(plan)
        && plan.runtime.executable_path == super::types::MANTLE_LOGICAL_EXECUTABLE_PATH
        && plan.runtime.executor_identity == logical_executor_identity()
}

pub fn requirements() -> crate::operation::backend::ExecutionRequirements {
    crate::operation::backend::ExecutionRequirements {
        format: crate::operation::backend::ExecutionFormat::NativeBinary,
        filesystem: crate::operation::backend::FilesystemSemantics::WritableWorkspace,
        network: crate::operation::backend::NetworkPosture::NetworkDenied,
        process: crate::operation::backend::ProcessModel::ProcessTree,
        terminal: crate::operation::backend::TerminalNeed::NoTerminal,
        peripheral: crate::operation::backend::PeripheralNeed::NoPeripheral,
        persistence: crate::operation::backend::PersistenceNeed::DurableWorkspace,
        isolation: crate::operation::backend::IsolationClaim::GuardedProcessIsolation,
        resources: crate::operation::backend::ResourceRequirements {
            memory_bytes: MANTLE_MEMORY_BYTES,
            storage_bytes: MANTLE_STORAGE_BYTES,
            cpu_milliseconds: MANTLE_CPU_MILLISECONDS,
            wall_milliseconds: MANTLE_WALL_MILLISECONDS,
        },
    }
}

pub const fn default_bounds() -> crate::operation::model::Bounds {
    crate::operation::model::Bounds {
        timeout_seconds: MANTLE_TIMEOUT_SECONDS,
        input_bytes: MANTLE_INPUT_BYTES,
        output_bytes: MANTLE_OUTPUT_BYTES,
        artifact_bytes: MANTLE_ARTIFACT_BYTES,
    }
}

pub fn type_is_supported(definition: &crate::operation::model::OperationType) -> bool {
    let is_identity_exact = definition.id == super::types::MANTLE_TYPE_ID
        && super::is_runtime(&definition.runtime)
        && definition.execution_requirements == requirements();
    let is_policy_exact = definition.credential_bindings.is_empty()
        && definition.capabilities == [crate::operation::model::CapabilityClass::ProcessRead]
        && definition.bounds == default_bounds();
    if !is_identity_exact || !is_policy_exact {
        return false;
    }
    if definition.methods.len() != super::types::MantleMethod::ALL.len() {
        return false;
    }
    definition
        .methods
        .iter()
        .zip(super::types::MantleMethod::ALL.iter().copied())
        .all(|(candidate, expected)| method_matches_profile(candidate, expected))
}

pub fn target_is_supported(target: &std::collections::BTreeMap<String, serde_json::Value>) -> bool {
    super::values::MantleTarget::parse(target).is_ok()
}

pub fn operation_type(
    executor_identity: &str,
) -> Result<crate::operation::model::OperationType, crate::operation::Error> {
    let methods = super::types::MantleMethod::ALL.into_iter().map(method_definition).collect::<Vec<_>>();
    let mut definition = crate::operation::model::OperationType {
        id: super::types::MANTLE_TYPE_ID.to_string(),
        schema_version: crate::operation::model::TYPE_SCHEMA_VERSION,
        revision: String::new(),
        description: "Typed, authority-audited Mantle hermetic workspace operations".to_string(),
        tags: vec!["build".to_string(), "hermetic".to_string(), "mantle".to_string()],
        methods,
        runtime: crate::operation::model::RuntimeRequirement {
            kind: super::types::MANTLE_RUNTIME_KIND.to_string(),
            key: super::types::MANTLE_RUNTIME_KEY.to_string(),
            executor_identity: executor_identity.to_string(),
        },
        execution_requirements: requirements(),
        capabilities: vec![crate::operation::model::CapabilityClass::ProcessRead],
        credential_bindings: Vec::new(),
        bounds: default_bounds(),
        required_non_claims: crate::operation::model::REQUIRED_NON_CLAIMS
            .iter()
            .map(|claim| (*claim).to_string())
            .collect(),
    };
    definition.revision = crate::operation::identity::type_revision(&definition)?;
    debug_assert!(crate::operation::identity::validate(&definition.revision));
    debug_assert!(type_is_supported(&definition));
    Ok(definition)
}

/// Pure, zero-I/O catalog builder for an explicit BLAKE3 executor identity.
pub fn catalog_for_identity(
    executor_identity: &str,
) -> Result<crate::operation::model::Catalog, crate::operation::Error> {
    let definition = operation_type(executor_identity)?;
    Ok(crate::operation::model::Catalog {
        schema: crate::operation::model::CATALOG_SCHEMA.to_string(),
        types: vec![definition],
    })
}

pub fn catalog(executable: &std::path::Path) -> Result<crate::operation::model::Catalog, crate::operation::Error> {
    let executor_identity = crate::operation::identity::executor_file(executable)?;
    catalog_for_identity(&executor_identity)
}

pub fn instance(
    catalog: &crate::operation::model::Catalog,
    target: &super::values::MantleTarget,
) -> Result<crate::operation::model::InstanceFile, crate::operation::Error> {
    let operation =
        catalog.types.iter().find(|entry| entry.id == super::types::MANTLE_TYPE_ID).ok_or_else(|| {
            crate::operation::Error::Invalid("mantle.workspace type missing from catalog".to_string())
        })?;
    let mut target_map = std::collections::BTreeMap::new();
    target_map.insert(
        super::super::REPOSITORY_ROOT_TARGET.to_string(),
        serde_json::Value::String(target.repository_root.as_str().to_string()),
    );
    if let Some(store_dir) = &target.store_dir {
        target_map.insert(
            super::types::STORE_DIR_TARGET.to_string(),
            serde_json::Value::String(store_dir.as_str().to_string()),
        );
    }
    if let Some(state_dir) = &target.state_dir {
        target_map.insert(
            super::types::STATE_DIR_TARGET.to_string(),
            serde_json::Value::String(state_dir.as_str().to_string()),
        );
    }
    Ok(crate::operation::model::InstanceFile {
        schema: crate::operation::model::INSTANCE_SCHEMA.to_string(),
        instances: vec![crate::operation::model::OperationInstance {
            id: "mantle-local-workspace".to_string(),
            display_alias: "Local Mantle workspace".to_string(),
            type_id: super::types::MANTLE_TYPE_ID.to_string(),
            type_revision: operation.revision.clone(),
            target: target_map,
            tags: std::collections::BTreeMap::from([("runtime".to_string(), "mantle".to_string())]),
            method_defaults: std::collections::BTreeMap::new(),
            credentials: std::collections::BTreeMap::new(),
        }],
    })
}

/// Strictly validate a `mantle.workspace` `InvocationPlan` against the canonical profile,
/// closing direct `NodeConfig::Operation` bypasses of schema, bounds, capabilities, and
/// untrusted workflow executable selection.
pub fn validate_plan_profile(
    plan: &crate::operation::model::InvocationPlan,
    require_logical_runtime: bool,
) -> Result<(super::types::MantleMethod, super::values::MantleTarget), super::types::MantleError> {
    if plan.type_id != super::types::MANTLE_TYPE_ID || !super::uses_runtime(plan) {
        return Err(super::types::MantleError::PlanAdmissionViolation);
    }
    if require_logical_runtime && !is_logical_runtime_plan(plan) {
        return Err(super::types::MantleError::PlanAdmissionViolation);
    }
    crate::operation::planning::validate_plan_identity(plan)
        .map_err(|_| super::types::MantleError::PlanAdmissionViolation)?;
    let method = super::types::MantleMethod::parse(&plan.method)?;
    let target = super::values::MantleTarget::parse(&plan.target)?;
    let _ = super::args::MantleInvocation::decode(method, &plan.arguments, &target)?;
    let raw_catalog = catalog_for_identity(&plan.runtime.executor_identity)
        .map_err(|_| super::types::MantleError::PlanAdmissionViolation)?;
    let validated_catalog = crate::operation::catalog::validate(raw_catalog)
        .map_err(|_| super::types::MantleError::PlanAdmissionViolation)?;
    let validated_type = validated_catalog
        .types
        .get(super::types::MANTLE_TYPE_ID)
        .ok_or(super::types::MantleError::PlanAdmissionViolation)?;
    let canonical_method = validated_type
        .definition
        .methods
        .iter()
        .find(|entry| entry.name == method.as_str())
        .ok_or(super::types::MantleError::PlanAdmissionViolation)?;
    let expected_method_id = validated_type.method_identities.get(method.as_str()).map(String::as_str);
    let expected_output_id = validated_type.output_schema_identities.get(method.as_str()).map(String::as_str);
    let is_profile_exact = type_is_supported(&validated_type.definition)
        && plan.type_revision == validated_type.definition.revision
        && expected_method_id == Some(plan.method_identity.as_str())
        && expected_output_id == Some(plan.output_contract_identity.as_str())
        && plan.output_contract == canonical_method.output
        && plan.execution_requirements == validated_type.definition.execution_requirements
        && plan.capabilities == canonical_method.capabilities
        && plan.bounds == validated_type.definition.bounds
        && plan.side_effect == canonical_method.side_effect
        && plan.required_non_claims == validated_type.definition.required_non_claims
        && plan.credentials.is_empty();
    let is_runtime_exact = plan.runtime.available
        && std::path::Path::new(&plan.runtime.executable_path).is_absolute()
        && plan.runtime.maximum_bounds.timeout_seconds >= plan.bounds.timeout_seconds
        && plan.runtime.maximum_bounds.input_bytes >= plan.bounds.input_bytes
        && plan.runtime.maximum_bounds.output_bytes >= plan.bounds.output_bytes
        && plan.runtime.maximum_bounds.artifact_bytes >= plan.bounds.artifact_bytes;
    let arg_diags = crate::operation::schema::validate_value(
        &canonical_method.arguments,
        &serde_json::Value::Object(plan.arguments.clone().into_iter().collect()),
        "plan.arguments",
        crate::operation::model::DiagnosticCode::InvalidValue,
    );
    let arg_bytes_ok = serde_json::to_vec(&plan.arguments).is_ok_and(|bytes| bytes.len() <= plan.bounds.input_bytes);
    if !is_profile_exact || !is_runtime_exact || !arg_diags.is_empty() || !arg_bytes_ok {
        return Err(super::types::MantleError::PlanAdmissionViolation);
    }
    Ok((method, target))
}

fn method_matches_profile(
    candidate: &crate::operation::model::Method,
    expected_method: super::types::MantleMethod,
) -> bool {
    let expected = method_definition(expected_method);
    let is_contract_exact = candidate.name == expected.name
        && candidate.arguments == expected.arguments
        && candidate.output == expected.output;
    let is_authority_exact = candidate.preflight == expected.preflight
        && candidate.capabilities == expected.capabilities
        && candidate.side_effect == expected.side_effect;
    is_contract_exact && is_authority_exact
}

fn method_definition(method: super::types::MantleMethod) -> crate::operation::model::Method {
    crate::operation::model::Method {
        name: method.as_str().to_string(),
        description: method_description(method).to_string(),
        arguments: super::contracts::argument_contract(method),
        output: super::contracts::output_contract(method),
        preflight: PREFLIGHT_CHECKS.to_vec(),
        capabilities: method.required_capabilities().to_vec(),
        side_effect: method.side_effect(),
    }
}

const fn method_description(method: super::types::MantleMethod) -> &'static str {
    match method {
        super::types::MantleMethod::Build => "Build a Mantle target with explicit local mutation authority",
        super::types::MantleMethod::Doctor => "Run read-only Mantle operator preflight diagnostics",
        super::types::MantleMethod::Eval => "Evaluate an admitted Nickel file in-process via Mantle",
        super::types::MantleMethod::Sbom => "Generate a deterministic CycloneDX or SPDX SBOM from an admitted lockfile",
        super::types::MantleMethod::Search => "Search local Mantle store paths and indexed binaries without mutation",
        super::types::MantleMethod::Verify => "Verify an admitted Mantle store path or binary provenance offline",
    }
}
