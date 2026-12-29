//! Thin Lattice adapter over the canonical Radicle Nickel evaluator.
//!
//! r[impl lattice.nickel_toolchain.boundary]

// Observed evaluator cohort metadata, not a compiled executable identity.
pub(crate) const SOURCE_REVISION: &str = nickel_eval::NICKEL_SOURCE_REVISION;
pub(crate) const LIBRARY_VERSION: &str = nickel_eval::NICKEL_LANG_VERSION;
pub(crate) const CORE_VERSION: &str = nickel_eval::NICKEL_LANG_CORE_VERSION;

pub use nickel_eval::captured::Evaluated;
pub const CAPTURED_PROFILE: &str = nickel_eval::captured::PROFILE;

const MAX_SAFE_DETAIL_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeFailure {
    InvalidRequest,
    FileAccess,
    Evaluation,
    ContractViolation,
    TargetDecode,
    Serialization,
}

impl SafeFailure {
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid request",
            Self::FileAccess => "file access",
            Self::Evaluation => "evaluation error",
            Self::ContractViolation => "contract violation",
            Self::TargetDecode => "decode error",
            Self::Serialization => "serialization error",
        }
    }
}

impl std::fmt::Display for SafeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidRequest => "invalid Nickel evaluation request",
            Self::FileAccess => "Nickel source could not be read",
            Self::Evaluation => "Nickel evaluation failed",
            Self::ContractViolation => "Nickel contract failed",
            Self::TargetDecode => "Nickel result could not be decoded",
            Self::Serialization => "Nickel result could not be serialized",
        };
        formatter.write_str(message)
    }
}

// r[impl lattice.nickel_eval_adoption.boundary]
/// Bounded, secret-redacted Nickel diagnostic error that preserves actionable
/// syntax, contract, field, and line/column details without disclosing host
/// paths or secret values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeError {
    failure: SafeFailure,
    detail: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    contract: Option<String>,
    field: Option<String>,
}

impl SafeError {
    #[must_use]
    pub const fn failure(&self) -> SafeFailure {
        self.failure
    }

    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    #[must_use]
    pub const fn line(&self) -> Option<u32> {
        self.line
    }

    #[must_use]
    pub const fn column(&self) -> Option<u32> {
        self.column
    }

    #[must_use]
    pub fn contract(&self) -> Option<&str> {
        self.contract.as_deref()
    }

    #[must_use]
    pub fn field(&self) -> Option<&str> {
        self.field.as_deref()
    }

    #[must_use]
    pub fn from_nickel_error(error: &nickel_eval::NickelError, source_path: Option<&std::path::Path>) -> Self {
        let failure = classify_failure(error);
        if failure == SafeFailure::FileAccess {
            return Self {
                failure,
                detail: None,
                line: None,
                column: None,
                contract: None,
                field: None,
            };
        }

        let diagnostic = error.diagnostic();
        let explicit_location = match error {
            nickel_eval::NickelError::Evaluation { location, .. }
            | nickel_eval::NickelError::ContractViolation { location, .. } => location.as_ref(),
            nickel_eval::NickelError::Deserialization(_)
            | nickel_eval::NickelError::Io(_)
            | nickel_eval::NickelError::StdlibResolution { .. }
            | nickel_eval::NickelError::TemplateGeneration { .. }
            | nickel_eval::NickelError::InvalidRequest(_)
            | nickel_eval::NickelError::Serialization { .. } => None,
        };
        let sanitized = sanitize_detail(&diagnostic.safe_message, source_path);
        let (line, column) = explicit_location
            .filter(|loc| loc.line > 0)
            .map(|loc| (Some(loc.line), (loc.col > 0).then_some(loc.col)))
            .unwrap_or_else(|| extract_line_col(&sanitized));

        let contract = diagnostic
            .contract_family
            .filter(|value| !value.trim().is_empty())
            .map(|value| sanitize_detail(&value, source_path));
        let field = diagnostic
            .field_context
            .filter(|value| !value.trim().is_empty())
            .map(|value| sanitize_detail(&value, source_path));
        let detail = if sanitized.is_empty() { None } else { Some(sanitized) };

        Self {
            failure,
            detail,
            line,
            column,
            contract,
            field,
        }
    }
}

impl PartialEq<SafeFailure> for SafeError {
    fn eq(&self, other: &SafeFailure) -> bool {
        self.failure == *other
    }
}

impl PartialEq<SafeError> for SafeFailure {
    fn eq(&self, other: &SafeError) -> bool {
        *self == other.failure
    }
}

impl std::fmt::Display for SafeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Some(detail) = self.detail.as_deref() else {
            return self.failure.fmt(formatter);
        };
        formatter.write_str(self.failure.short_label())?;
        if let Some(contract) = self.contract.as_deref() {
            write!(formatter, " [contract={contract}]")?;
        }
        if let Some(field) = self.field.as_deref() {
            write!(formatter, " [field={field}]")?;
        }
        if let Some(line) = self.line {
            if let Some(column) = self.column {
                write!(formatter, " (line {line}, col {column})")?;
            } else {
                write!(formatter, " (line {line})")?;
            }
        }
        write!(formatter, ": {detail}")
    }
}

impl std::error::Error for SafeError {}

fn sanitize_detail(raw: &str, source_path: Option<&std::path::Path>) -> String {
    let mut text = raw.to_string();
    if let Some(path) = source_path {
        let full = path.to_string_lossy();
        if !full.is_empty() {
            text = text.replace(full.as_ref(), "<source>");
        }
        if let Some(parent) = path.parent() {
            let parent_str = parent.to_string_lossy();
            if parent_str.len() > 1 {
                text = text.replace(parent_str.as_ref(), "<dir>");
            }
        }
    }

    let cleaned = text.split_whitespace().map(redact_extra_sensitive_word).collect::<Vec<_>>().join(" ");

    if cleaned.chars().count() > MAX_SAFE_DETAIL_CHARS {
        let mut truncated: String = cleaned.chars().take(MAX_SAFE_DETAIL_CHARS).collect();
        truncated.push_str("...");
        truncated
    } else {
        cleaned
    }
}

fn redact_extra_sensitive_word(word: &str) -> String {
    let lower = word.to_ascii_lowercase();
    let sensitive = lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("private_key")
        || lower.contains("authorization")
        || lower.contains("bearer");
    if !sensitive {
        return word.to_string();
    }
    if let Some((key, _)) = word.split_once('=') {
        let trimmed = key.trim_matches('"').trim_matches('\'');
        return format!("{trimmed}=[redacted]");
    }
    "[redacted]".to_string()
}

fn extract_line_col(text: &str) -> (Option<u32>, Option<u32>) {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|ch: char| matches!(ch, '[' | ']' | '(' | ')' | ',' | ';' | ':'));
        let mut parts = cleaned.rsplitn(3, ':');
        let Some(col_str) = parts.next() else {
            continue;
        };
        let Some(line_str) = parts.next() else {
            continue;
        };
        let Some(prefix) = parts.next() else {
            continue;
        };
        if prefix.is_empty() {
            continue;
        }
        if let (Ok(line), Ok(col)) = (line_str.parse::<u32>(), col_str.parse::<u32>())
            && line > 0
            && col > 0
        {
            return (Some(line), Some(col));
        }
    }
    (None, None)
}

#[must_use]
pub const fn classify_failure(error: &nickel_eval::NickelError) -> SafeFailure {
    match error.category() {
        nickel_eval::NickelErrorCategory::InvalidRequest => SafeFailure::InvalidRequest,
        nickel_eval::NickelErrorCategory::Io => SafeFailure::FileAccess,
        nickel_eval::NickelErrorCategory::Evaluation => SafeFailure::Evaluation,
        nickel_eval::NickelErrorCategory::ContractViolation => SafeFailure::ContractViolation,
        nickel_eval::NickelErrorCategory::Deserialization => SafeFailure::TargetDecode,
        nickel_eval::NickelErrorCategory::Serialization
        | nickel_eval::NickelErrorCategory::StdlibResolution
        | nickel_eval::NickelErrorCategory::TemplateGeneration => SafeFailure::Serialization,
    }
}

pub(crate) fn string_literal(value: &str) -> String {
    nickel_eval::serialize::render_native_string(value)
}

pub(crate) fn value_literal(value: &serde_json::Value) -> Result<String, SafeFailure> {
    nickel_eval::serialize::render_native_value(value).map_err(|error| classify_failure(&error))
}

/// The worker executable is an explicitly selected local artifact, never a PATH lookup.
/// Its bytes are bound separately from the native evaluator cohort.
pub fn captured_worker() -> Result<(std::path::PathBuf, String), SafeFailure> {
    let path = crate::config::read_path_env("LATTICE_CLOSED_EVAL_WORKER")
        .map_err(|()| SafeFailure::InvalidRequest)?
        .or_else(|| option_env!("LATTICE_CLOSED_EVAL_WORKER_DEFAULT").map(std::path::PathBuf::from))
        .ok_or(SafeFailure::InvalidRequest)?;
    if !path.is_absolute() {
        return Err(SafeFailure::InvalidRequest);
    }
    let artifact =
        crate::authoring::construction::store::immutable_executable(&path).map_err(|_| SafeFailure::FileAccess)?;
    Ok((path, artifact))
}

pub const CAPTURED_LIMITS: nickel_eval::captured::Limits = nickel_eval::captured::Limits {
    input_bytes: 5_242_880,
    module_count: 128,
    name_depth: 16,
    resolution_edges: 1024,
    output_bytes: 1_048_576,
    response_bytes: 4_194_304,
    memory_bytes: 2_147_483_648,
    execution_millis: 5_000,
};

fn captured_modules(
    files: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<Vec<nickel_eval::captured::Module<'_>>, SafeFailure> {
    files
        .iter()
        .map(|(name, bytes)| {
            std::str::from_utf8(bytes)
                .map(|source| nickel_eval::captured::Module { name, source })
                .map_err(|_| SafeFailure::InvalidRequest)
        })
        .collect()
}

/// Admits captured modules under the reviewed cohort, policy and Lattice limits.
fn admit_captured<'a>(
    entry: &'a str,
    modules: &'a [nickel_eval::captured::Module<'a>],
) -> Result<nickel_eval::captured::Admitted<'a>, SafeFailure> {
    nickel_eval::captured::admit(nickel_eval::captured::Request {
        entry,
        modules,
        cohort: nickel_eval::captured::reviewed_cohort(),
        policy: nickel_eval::captured::POLICY,
        limits: CAPTURED_LIMITS,
    })
    .map_err(|_| SafeFailure::InvalidRequest)
}

pub(crate) fn validate_captured_response(
    entry: &str,
    files: &std::collections::BTreeMap<String, Vec<u8>>,
    evaluated: &Evaluated,
) -> Result<(), SafeFailure> {
    let modules = captured_modules(files)?;
    let admitted = admit_captured(entry, &modules)?;
    nickel_eval::captured::validate_response(&admitted, evaluated.clone())
        .map(|_| ())
        .map_err(|_| SafeFailure::Evaluation)
}

/// Captured modules are admitted and evaluated only by the isolated native worker.
pub fn evaluate_captured(
    entry: &str,
    files: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<(Evaluated, String), SafeFailure> {
    let modules = captured_modules(files)?;
    let admitted = admit_captured(entry, &modules)?;
    let (worker, artifact) = captured_worker()?;
    let evaluated =
        nickel_eval::captured::evaluate_isolated(&admitted, &worker).map_err(|_| SafeFailure::Evaluation)?;
    let evaluated =
        nickel_eval::captured::validate_response(&admitted, evaluated).map_err(|_| SafeFailure::Evaluation)?;
    let (_, after) = captured_worker()?;
    if artifact != after {
        return Err(SafeFailure::Evaluation);
    }
    Ok((evaluated, artifact))
}

/// Render a serializable value as Nickel through the central evaluator adapter.
pub fn render_value<T: serde::Serialize>(value: &T) -> Result<String, SafeError> {
    nickel_eval::to_nickel(value).map_err(|error| SafeError::from_nickel_error(&error, None))
}

pub fn evaluate_file(path: &std::path::Path) -> Result<serde_json::Value, SafeError> {
    nickel_eval::evaluate_to_json(path).map_err(|error| SafeError::from_nickel_error(&error, Some(path)))
}

/// Evaluate an already captured UTF-8 Nickel source without reopening a path.
pub fn evaluate_source(source: &str) -> Result<serde_json::Value, SafeError> {
    nickel_eval::evaluate_to_json_str(source).map_err(|error| SafeError::from_nickel_error(&error, None))
}

fn format_core_error(
    files: &mut nickel_lang_core::files::Files,
    error: nickel_lang_core::error::Error,
    strip_root: Option<&std::path::Path>,
) -> String {
    let mut rendered =
        nickel_lang_core::error::report::report_as_str(files, error, nickel_lang_core::error::report::ColorOpt::Never);
    if let Some(root) = strip_root {
        let root_str = root.to_string_lossy();
        if !root_str.is_empty() {
            let with_slash = format!("{}/", root_str.trim_end_matches('/'));
            rendered = rendered.replace(&with_slash, "");
            rendered = rendered.replace(root_str.as_ref(), ".");
        }
    }
    rendered.trim().to_owned()
}

/// Typecheck a Nickel file in-process using `nickel-lang-core` (`TypecheckMode::Walk`),
/// matching `nickel typecheck` semantics for contract libraries and typed modules.
pub fn typecheck_file(path: &std::path::Path, strip_root: Option<&std::path::Path>) -> Result<(), String> {
    use nickel_lang_core::eval::cache::CacheImpl;
    use nickel_lang_core::program::Program;
    use nickel_lang_core::program::ProgramBuilder;
    use nickel_lang_core::typecheck::TypecheckMode;

    let mut program: Program<CacheImpl> = ProgramBuilder::new()
        .add_path(path)
        .build()
        .map_err(|err| format!("failed to load Nickel file: {err:?}"))?;
    program.typecheck(TypecheckMode::Walk).map_err(|err| {
        let mut files = program.files();
        format_core_error(&mut files, err, strip_root)
    })
}

/// Fully evaluate a Nickel file in-process using `nickel-lang-core` (`Program::eval_full`),
/// matching `nickel eval` semantics (evaluating all fields, relative imports, and contracts).
pub fn eval_file_full(path: &std::path::Path, strip_root: Option<&std::path::Path>) -> Result<(), String> {
    use nickel_lang_core::eval::cache::CacheImpl;
    use nickel_lang_core::program::Program;
    use nickel_lang_core::program::ProgramBuilder;

    let mut program: Program<CacheImpl> = ProgramBuilder::new()
        .add_path(path)
        .build()
        .map_err(|err| format!("failed to load Nickel file: {err:?}"))?;
    program.eval_full().map(|_| ()).map_err(|err| {
        let mut files = program.files();
        format_core_error(&mut files, err, strip_root)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_evaluates_valid_source() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("config.ncl");
        std::fs::write(&path, "{ enabled = true }").expect("fixture writes");

        let value = evaluate_file(&path).expect("valid Nickel evaluates");

        assert_eq!(value["enabled"], true);
    }

    // r[verify lattice.nickel_toolchain.boundary]
    // r[verify lattice.nickel_toolchain.compatibility]
    #[test]
    fn adapter_evaluates_captured_source() {
        let value = evaluate_source("{ enabled = true }").expect("captured Nickel evaluates");

        assert_eq!(value["enabled"], true);
    }

    #[test]
    fn adapter_rejects_invalid_captured_source() {
        let error = evaluate_source("let x = in").expect_err("invalid captured Nickel fails");

        assert_eq!(error, SafeFailure::Evaluation);
        assert!(error.detail().is_some());
        assert!(!error.to_string().contains("Nickel evaluation failed"));
    }

    #[test]
    fn adapter_returns_bounded_categories_for_invalid_source() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("config.ncl");
        std::fs::write(&path, "let x = in").expect("fixture writes");

        let error = evaluate_file(&path).expect_err("invalid Nickel fails");

        // r[verify lattice.nickel_eval_adoption.compatibility.scenario.differ]
        assert_eq!(error, SafeFailure::Evaluation);
        assert!(error.detail().is_some());
        let rendered = error.to_string();
        assert!(rendered.contains("evaluation error"));
        assert!(!rendered.contains(path.to_string_lossy().as_ref()));
        // Pinned `nickel-eval` intentionally suppresses raw upstream spans on default
        // `evaluate_to_json` calls to prevent source disclosure; if a location is
        // reported, it must remain strictly 1-based.
        if let Some(line) = error.line() {
            assert!(line > 0);
        }
        if let Some(col) = error.column() {
            assert!(col > 0);
        }
    }

    #[test]
    fn safe_error_preserves_explicit_location_and_redacts_paths_and_secrets() {
        let path = std::path::Path::new("/private/tenant/config.ncl");
        let raw = nickel_eval::NickelError::Evaluation {
            message: "syntax error in /private/tenant/config.ncl near api_key=canary_999".to_string(),
            location: Some(nickel_eval::SourceLocation {
                file: Some(path.display().to_string()),
                line: 12,
                col: 7,
            }),
            diagnostic_context: None,
        };

        let error = SafeError::from_nickel_error(&raw, Some(path));
        assert_eq!(error, SafeFailure::Evaluation);
        assert_eq!(error.line(), Some(12));
        assert_eq!(error.column(), Some(7));
        let rendered = error.to_string();
        assert!(rendered.contains("(line 12, col 7)"), "rendered: {rendered}");
        assert!(rendered.contains("<source>"), "rendered: {rendered}");
        assert!(rendered.contains("api_key=[redacted]"), "rendered: {rendered}");
        assert!(!rendered.contains("/private/tenant"), "host path leaked: {rendered}");
        assert!(!rendered.contains("canary_999"), "api_key value leaked: {rendered}");
    }

    #[test]
    fn safe_error_extracts_line_and_column_from_sanitized_message_and_bounds_detail() {
        let path = std::path::Path::new("/private/tenant/workflow.ncl");
        let padding = "x".repeat(MAX_SAFE_DETAIL_CHARS + 64);
        let raw = nickel_eval::NickelError::ContractViolation {
            message: format!("contract failed at ({}:4:9): bearer=canary_42 {padding}", path.display()),
            contract: "WorkflowContract".to_string(),
            location: None,
            diagnostic_context: Some(Box::new(
                nickel_eval::NickelDiagnosticContext::default()
                    .with_contract_family("WorkflowContract")
                    .with_field_context("nodes.build"),
            )),
        };

        let error = SafeError::from_nickel_error(&raw, Some(path));
        assert_eq!(error, SafeFailure::ContractViolation);
        assert_eq!(error.line(), Some(4));
        assert_eq!(error.column(), Some(9));
        assert_eq!(error.contract(), Some("WorkflowContract"));
        assert_eq!(error.field(), Some("nodes.build"));
        let detail = error.detail().expect("bounded detail present");
        assert!(detail.ends_with("..."), "detail should be bounded with ellipsis: {detail}");
        assert!(detail.chars().count() <= MAX_SAFE_DETAIL_CHARS + 3);
        let rendered = error.to_string();
        assert!(rendered.contains("[contract=WorkflowContract]"), "rendered: {rendered}");
        assert!(rendered.contains("[field=nodes.build]"), "rendered: {rendered}");
        assert!(rendered.contains("(line 4, col 9)"), "rendered: {rendered}");
        assert!(rendered.contains("bearer=[redacted]"), "rendered: {rendered}");
        assert!(!rendered.contains("/private/tenant"), "host path leaked: {rendered}");
        assert!(!rendered.contains("canary_42"), "bearer value leaked: {rendered}");
    }

    #[test]
    fn adapter_rejects_missing_files_without_path_disclosure() {
        let path = std::path::Path::new("/private/token=secret/config.ncl");

        let error = evaluate_file(path).expect_err("missing file fails");

        // r[verify lattice.nickel_eval_adoption.compatibility.scenario.differ]
        assert_eq!(error, SafeFailure::FileAccess);
        assert!(!error.to_string().contains("secret"));
    }

    // r[verify lattice.nickel_import_merge.values]
    // r[verify lattice.nickel_import_merge.values.scenario.nested]
    #[test]
    fn imported_json_merge_preserves_nested_values_in_both_orders() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(
            directory.path().join("identity.json"),
            r#"{"machine":{"id":"machine-1"},"grants":[{"operation":"shell","allowed":true}]}"#,
        )
        .expect("JSON fixture writes");
        let path = directory.path().join("profile.ncl");
        let expected = serde_json::json!({
            "machine": {"id": "machine-1", "reviewed": true},
            "grants": [{"operation": "shell", "allowed": true}],
            "expires": 1234
        });

        let import_path =
            serde_json::to_string(&directory.path().join("identity.json")).expect("absolute import path encodes");
        for expression in [
            "identity & { machine.reviewed = true, expires = 1234 }",
            "{ machine.reviewed = true, expires = 1234 } & identity",
        ] {
            let source = format!("let identity = import \"identity.json\" in {expression}");
            std::fs::write(&path, &source).expect("Nickel fixture writes");
            assert_eq!(evaluate_file(&path).expect("imported JSON merge evaluates"), expected);
            let captured = format!("let identity = import {import_path} in {expression}");
            assert_eq!(evaluate_source(&captured).expect("captured imported JSON merge evaluates"), expected);
        }
    }

    // r[verify lattice.nickel_import_merge.values.scenario.recursive]
    #[test]
    fn imported_json_merge_preserves_recursive_overrides_and_contracts() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(
            directory.path().join("defaults.json"),
            r#"{"base":3,"nested":{"answer":42},"items":[{"enabled":true}]}"#,
        )
        .expect("JSON fixture writes");
        let path = directory.path().join("profile.ncl");
        std::fs::write(
            &path,
            r#"
            let defaults = import "defaults.json" in
            ({ base | Number | default = 1, derived = base + 1 } & defaults)
              & { base | force = 5, nested.extra = "retained" }
            "#,
        )
        .expect("Nickel fixture writes");

        assert_eq!(
            evaluate_file(&path).expect("recursive imported JSON merge evaluates"),
            serde_json::json!({
                "base": 5,
                "derived": 6,
                "nested": {"answer": 42, "extra": "retained"},
                "items": [{"enabled": true}]
            })
        );
    }

    // r[verify lattice.nickel_import_merge.boundary]
    // r[verify lattice.nickel_import_merge.boundary.scenario.invalid]
    #[test]
    fn imported_json_merge_rejects_invalid_imports_and_contracts_safely() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("malformed.json"), r#"{"token":"secret-sentinel","#)
            .expect("malformed JSON fixture writes");
        std::fs::write(directory.path().join("invalid.json"), r#"{"count":"secret-sentinel"}"#)
            .expect("invalid contract fixture writes");
        let path = directory.path().join("private-profile.ncl");

        for (source, expected) in [
            (r#"(import "missing-secret-sentinel.json") & { enabled = true }"#, SafeFailure::Evaluation),
            (r#"(import "malformed.json") & { enabled = true }"#, SafeFailure::Evaluation),
            (r#"(import "invalid.json") & { count | Number }"#, SafeFailure::ContractViolation),
        ] {
            std::fs::write(&path, source).expect("Nickel fixture writes");
            let error = evaluate_file(&path).expect_err("invalid imported merge fails");
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("secret-sentinel"));
            assert!(!error.to_string().contains(path.to_string_lossy().as_ref()));
        }
    }
}
