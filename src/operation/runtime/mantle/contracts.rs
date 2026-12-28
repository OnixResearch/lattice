//! Closed argument and output `RecordContract` definitions for `mantle.workspace`.

const FIELD_MAX_TINY: usize = 16;
const FIELD_MAX_SMALL: usize = 32;
const FIELD_MAX_MEDIUM: usize = 64;
const FIELD_MAX_LABEL: usize = 128;
const FIELD_MAX_PATH: usize = 256;
const FIELD_MAX_STORE_PATH: usize = 1_024;
const FIELD_MAX_PUBKEYS: usize = 4_096;
const FIELD_MAX_PAYLOAD: usize = 65_536;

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

pub(super) fn argument_contract(method: super::types::MantleMethod) -> crate::operation::model::RecordContract {
    use crate::operation::model::ValueType;
    match method {
        super::types::MantleMethod::Build => record(vec![field("target", ValueType::String, true, FIELD_MAX_PATH)]),
        super::types::MantleMethod::Doctor => record(vec![field("profile", ValueType::String, false, FIELD_MAX_SMALL)]),
        super::types::MantleMethod::Eval => record(vec![
            field("field", ValueType::String, false, FIELD_MAX_LABEL),
            field("path", ValueType::String, true, FIELD_MAX_PATH),
        ]),
        super::types::MantleMethod::Sbom => record(vec![
            field("format", ValueType::String, false, FIELD_MAX_SMALL),
            field("lockfile", ValueType::String, true, FIELD_MAX_PATH),
            field("name", ValueType::String, false, FIELD_MAX_LABEL),
        ]),
        super::types::MantleMethod::Search => record(vec![
            field("limit", ValueType::Integer, false, FIELD_MAX_TINY),
            field("query", ValueType::String, true, FIELD_MAX_PATH),
        ]),
        super::types::MantleMethod::Verify => record(vec![
            field("target_kind", ValueType::String, true, FIELD_MAX_TINY),
            field("target_path", ValueType::String, true, FIELD_MAX_STORE_PATH),
            field("trusted_pubkeys", ValueType::Array, false, FIELD_MAX_PUBKEYS),
        ]),
    }
}

pub(super) fn output_contract(method: super::types::MantleMethod) -> crate::operation::model::RecordContract {
    use crate::operation::model::ValueType;
    match method {
        super::types::MantleMethod::Build => record(vec![
            field("derivation_digest", ValueType::String, true, FIELD_MAX_PATH),
            field("method", ValueType::String, true, FIELD_MAX_SMALL),
            field("outputs", ValueType::Array, true, FIELD_MAX_PAYLOAD),
            field("receipt", ValueType::Object, true, FIELD_MAX_PAYLOAD),
            field("receipt_blake3", ValueType::String, true, FIELD_MAX_LABEL),
            field("store_path", ValueType::String, true, FIELD_MAX_STORE_PATH),
            field("store_paths", ValueType::Array, true, FIELD_MAX_PAYLOAD),
        ]),
        super::types::MantleMethod::Doctor => record(vec![
            field("checks", ValueType::Array, true, FIELD_MAX_PAYLOAD),
            field("checks_count", ValueType::Integer, true, FIELD_MAX_TINY),
            field("method", ValueType::String, true, FIELD_MAX_SMALL),
            field("ok", ValueType::Boolean, true, FIELD_MAX_TINY),
            field("profile", ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", ValueType::String, true, FIELD_MAX_LABEL),
            field("schema", ValueType::String, true, FIELD_MAX_LABEL),
        ]),
        super::types::MantleMethod::Eval => record(vec![
            field("method", ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", ValueType::String, true, FIELD_MAX_LABEL),
            field("value", ValueType::Object, false, FIELD_MAX_PAYLOAD),
            field("value_bytes", ValueType::Integer, true, FIELD_MAX_TINY),
            field("value_json", ValueType::String, true, FIELD_MAX_PAYLOAD),
            field("value_kind", ValueType::String, true, FIELD_MAX_SMALL),
        ]),
        super::types::MantleMethod::Sbom => record(vec![
            field("component_count", ValueType::Integer, true, FIELD_MAX_TINY),
            field("format", ValueType::String, true, FIELD_MAX_SMALL),
            field("method", ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", ValueType::String, true, FIELD_MAX_LABEL),
            field("spec_version", ValueType::String, true, FIELD_MAX_MEDIUM),
        ]),
        super::types::MantleMethod::Search => record(vec![
            field("hit_count", ValueType::Integer, true, FIELD_MAX_TINY),
            field("hits", ValueType::Array, true, FIELD_MAX_PAYLOAD),
            field("method", ValueType::String, true, FIELD_MAX_SMALL),
            field("receipt_blake3", ValueType::String, true, FIELD_MAX_LABEL),
        ]),
        super::types::MantleMethod::Verify => record(vec![
            field("checked", ValueType::Integer, true, FIELD_MAX_TINY),
            field("method", ValueType::String, true, FIELD_MAX_SMALL),
            field("mismatches", ValueType::Integer, true, FIELD_MAX_TINY),
            field("receipt_blake3", ValueType::String, true, FIELD_MAX_LABEL),
            field("target_kind", ValueType::String, true, FIELD_MAX_TINY),
            field("verified", ValueType::Boolean, true, FIELD_MAX_TINY),
        ]),
    }
}
