//! Closed operation-catalog profile and schema contracts for `mantle.workspace`.

const MANTLE_TIMEOUT_SECONDS: u64 = 300;
const MANTLE_INPUT_BYTES: usize = 8_192;
const MANTLE_OUTPUT_BYTES: usize = 4_194_304;
const MANTLE_ARTIFACT_BYTES: usize = 65_536;

const MANTLE_MEMORY_BYTES: u64 = 536_870_912;
const MANTLE_STORAGE_BYTES: u64 = 1_073_741_824;
const MANTLE_CPU_MILLISECONDS: u64 = 300_000;
const MANTLE_WALL_MILLISECONDS: u64 = 300_000;

const FIELD_MAX_TINY: usize = 16;
const FIELD_MAX_SMALL: usize = 32;
const FIELD_MAX_MEDIUM: usize = 64;
const FIELD_MAX_LABEL: usize = 128;
const FIELD_MAX_PATH: usize = 256;
const FIELD_MAX_STORE_PATH: usize = 1_024;
const FIELD_MAX_PAYLOAD: usize = 65_536;

const PREFLIGHT_CHECKS: [crate::operation::model::PreflightCheck; 4] = [
    crate::operation::model::PreflightCheck::RuntimeAvailable,
    crate::operation::model::PreflightCheck::ExecutableAvailable,
    crate::operation::model::PreflightCheck::RepositoryRootAdmitted,
    crate::operation::model::PreflightCheck::CredentialReferencesValid,
];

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

pub fn catalog(executable: &std::path::Path) -> Result<crate::operation::model::Catalog, crate::operation::Error> {
    let executor_identity = crate::operation::identity::executor_file(executable)?;
    let definition = operation_type(&executor_identity)?;
    Ok(crate::operation::model::Catalog {
        schema: crate::operation::model::CATALOG_SCHEMA.to_string(),
        types: vec![definition],
    })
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
        arguments: argument_contract(method),
        output: output_contract(method),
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

fn field(
    name: &'static str,
    value_type: crate::operation::model::ValueType,
    required: bool,
    max_bytes: usize,
) -> crate::operation::model::FieldContract {
    crate::operation::model::FieldContract {
        name: name.to_string(),
        value_type,
        required,
        max_bytes,
    }
}

fn record(fields: Vec<crate::operation::model::FieldContract>) -> crate::operation::model::RecordContract {
    crate::operation::model::RecordContract {
        fields,
        deny_unknown_fields: true,
    }
}

fn argument_contract(method: super::types::MantleMethod) -> crate::operation::model::RecordContract {
    match method {
        super::types::MantleMethod::Build => record(vec![field(
            "target",
            crate::operation::model::ValueType::String,
            true,
            FIELD_MAX_PATH,
        )]),
        super::types::MantleMethod::Doctor => record(vec![field(
            "profile",
            crate::operation::model::ValueType::String,
            false,
            FIELD_MAX_SMALL,
        )]),
        super::types::MantleMethod::Eval => record(vec![
            field("field", crate::operation::model::ValueType::String, false, FIELD_MAX_LABEL),
            field("path", crate::operation::model::ValueType::String, true, FIELD_MAX_PATH),
        ]),
        super::types::MantleMethod::Sbom => record(vec![
            field("format", crate::operation::model::ValueType::String, false, FIELD_MAX_SMALL),
            field("lockfile", crate::operation::model::ValueType::String, true, FIELD_MAX_PATH),
        ]),
        super::types::MantleMethod::Search => record(vec![
            field("limit", crate::operation::model::ValueType::Integer, false, FIELD_MAX_TINY),
            field("query", crate::operation::model::ValueType::String, true, FIELD_MAX_PATH),
        ]),
        super::types::MantleMethod::Verify => record(vec![
            field("target_kind", crate::operation::model::ValueType::String, true, FIELD_MAX_TINY),
            field("target_path", crate::operation::model::ValueType::String, true, FIELD_MAX_STORE_PATH),
        ]),
    }
}

fn output_contract(method: super::types::MantleMethod) -> crate::operation::model::RecordContract {
    match method {
        super::types::MantleMethod::Build => record(vec![
            field("blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
            field("derivation_digest", crate::operation::model::ValueType::String, true, FIELD_MAX_PATH),
            field("method", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt", crate::operation::model::ValueType::Object, true, FIELD_MAX_PAYLOAD),
            field("receipt_blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
            field("store_path", crate::operation::model::ValueType::String, true, FIELD_MAX_STORE_PATH),
        ]),
        super::types::MantleMethod::Doctor => record(vec![
            field("checks", crate::operation::model::ValueType::Array, true, FIELD_MAX_PAYLOAD),
            field("checks_count", crate::operation::model::ValueType::Integer, true, FIELD_MAX_TINY),
            field("method", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("ok", crate::operation::model::ValueType::Boolean, true, FIELD_MAX_TINY),
            field("profile", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
            field("schema", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
        ]),
        super::types::MantleMethod::Eval => record(vec![
            field("method", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
            field("value", crate::operation::model::ValueType::Object, false, FIELD_MAX_PAYLOAD),
            field("value_bytes", crate::operation::model::ValueType::Integer, true, FIELD_MAX_TINY),
            field("value_kind", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
        ]),
        super::types::MantleMethod::Sbom => record(vec![
            field("component_count", crate::operation::model::ValueType::Integer, true, FIELD_MAX_TINY),
            field("format", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("method", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
            field("spec_version", crate::operation::model::ValueType::String, true, FIELD_MAX_MEDIUM),
        ]),
        super::types::MantleMethod::Search => record(vec![
            field("hit_count", crate::operation::model::ValueType::Integer, true, FIELD_MAX_TINY),
            field("hits", crate::operation::model::ValueType::Array, true, FIELD_MAX_PAYLOAD),
            field("method", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
        ]),
        super::types::MantleMethod::Verify => record(vec![
            field("checked", crate::operation::model::ValueType::Integer, true, FIELD_MAX_TINY),
            field("method", crate::operation::model::ValueType::String, true, FIELD_MAX_SMALL),
            field("mismatches", crate::operation::model::ValueType::Integer, true, FIELD_MAX_TINY),
            field("receipt_blake3", crate::operation::model::ValueType::String, true, FIELD_MAX_LABEL),
            field("target_kind", crate::operation::model::ValueType::String, true, FIELD_MAX_TINY),
            field("verified", crate::operation::model::ValueType::Boolean, true, FIELD_MAX_TINY),
        ]),
    }
}
