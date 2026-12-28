//! Pure argument decoding and deterministic CLI argv builder for `mantle.workspace`.

const MAX_STORE_PATH_BYTES: usize = 1_024;
const MAX_ARGV_ITEMS: usize = 16;
const MANTLE_STORE_PREFIX: &str = "/mantle/store";
const NIX_STORE_PREFIX: &str = "/nix/store";

/// Fully validated, typed Mantle invocation ready for deterministic argv emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MantleInvocation {
    Eval {
        file: super::values::SafeRelPath,
        field: Option<super::values::SafeFieldPath>,
    },
    Search {
        query: super::values::SafeQuery,
        limit: super::values::BoundedLimit,
    },
    Doctor {
        profile: super::types::DoctorProfile,
    },
    Sbom {
        lockfile: super::values::SafeRelPath,
        format: super::types::SbomFormat,
    },
    Verify {
        target_kind: super::types::VerifyTargetKind,
        resolved_path: String,
    },
    Build {
        target: super::values::SafeBuildTarget,
    },
}

impl MantleInvocation {
    pub fn decode(
        method: super::types::MantleMethod,
        arguments: &std::collections::BTreeMap<String, serde_json::Value>,
        target: &super::values::MantleTarget,
    ) -> Result<Self, super::types::MantleError> {
        match method {
            super::types::MantleMethod::Eval => decode_eval(arguments),
            super::types::MantleMethod::Search => decode_search(arguments),
            super::types::MantleMethod::Doctor => decode_doctor(arguments),
            super::types::MantleMethod::Sbom => decode_sbom(arguments),
            super::types::MantleMethod::Verify => decode_verify(arguments, target),
            super::types::MantleMethod::Build => decode_build(arguments),
        }
    }

    pub const fn method(&self) -> super::types::MantleMethod {
        match self {
            Self::Eval { .. } => super::types::MantleMethod::Eval,
            Self::Search { .. } => super::types::MantleMethod::Search,
            Self::Doctor { .. } => super::types::MantleMethod::Doctor,
            Self::Sbom { .. } => super::types::MantleMethod::Sbom,
            Self::Verify { .. } => super::types::MantleMethod::Verify,
            Self::Build { .. } => super::types::MantleMethod::Build,
        }
    }

    pub fn build_argv(&self, target: &super::values::MantleTarget) -> Vec<String> {
        let mut argv = Vec::with_capacity(MAX_ARGV_ITEMS);
        match self {
            Self::Eval { file, field } => {
                argv.extend([
                    "eval".into(),
                    target.repository_root.join_relative(file),
                    "--json".into(),
                ]);
                if let Some(field_path) = field {
                    argv.extend(["--field".into(), field_path.as_str().to_string()]);
                }
                push_store_flags(&mut argv, target);
            }
            Self::Search { query, limit } => {
                argv.extend([
                    "search".into(),
                    "--json".into(),
                    "--limit".into(),
                    limit.value().to_string(),
                ]);
                push_store_flags(&mut argv, target);
                argv.extend(["--".into(), query.as_str().to_string()]);
            }
            Self::Doctor { profile } => {
                argv.push("doctor".into());
                if *profile == super::types::DoctorProfile::SelfBuild {
                    argv.extend(["--profile".into(), profile.as_str().to_string()]);
                }
                argv.push("--json".into());
                push_store_flags(&mut argv, target);
            }
            Self::Sbom { lockfile, format } => {
                argv.extend([
                    "sbom".into(),
                    "--lock".into(),
                    target.repository_root.join_relative(lockfile),
                    "--format".into(),
                    format.as_str().to_string(),
                    "--json".into(),
                ]);
                push_store_flags(&mut argv, target);
            }
            Self::Verify {
                target_kind,
                resolved_path,
            } => {
                match target_kind {
                    super::types::VerifyTargetKind::Store => argv.extend(["store".into(), "verify".into()]),
                    super::types::VerifyTargetKind::Binary => argv.push("verify".into()),
                }
                argv.push("--json".into());
                push_store_flags(&mut argv, target);
                argv.push(resolved_path.clone());
            }
            Self::Build { target: build_target } => {
                let rendered = match build_target {
                    super::values::SafeBuildTarget::NickelFile(rel) => target.repository_root.join_relative(rel),
                    super::values::SafeBuildTarget::FlakeSelector(selector) => selector.clone(),
                };
                argv.extend(["build".into(), rendered, "--json".into()]);
                push_store_flags(&mut argv, target);
            }
        }
        debug_assert!(!argv.is_empty());
        debug_assert!(argv.len() <= MAX_ARGV_ITEMS);
        argv
    }
}

fn push_store_flags(argv: &mut Vec<String>, target: &super::values::MantleTarget) {
    if let Some(store_dir) = &target.store_dir {
        argv.extend(["--store".into(), store_dir.as_str().to_string()]);
    }
    if let Some(state_dir) = &target.state_dir {
        argv.extend(["--state-dir".into(), state_dir.as_str().to_string()]);
    }
}

fn require_string<'a>(
    arguments: &'a std::collections::BTreeMap<String, serde_json::Value>,
    field: &'static str,
) -> Result<&'a str, super::types::MantleError> {
    let value = arguments.get(field).ok_or(super::types::MantleError::MissingArgument(field))?;
    value.as_str().ok_or(super::types::MantleError::InvalidArgumentType(field))
}

fn optional_string<'a>(
    arguments: &'a std::collections::BTreeMap<String, serde_json::Value>,
    field: &'static str,
) -> Result<Option<&'a str>, super::types::MantleError> {
    match arguments.get(field) {
        None => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or(super::types::MantleError::InvalidArgumentType(field)),
    }
}

fn decode_eval(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    let file = super::values::SafeRelPath::parse_nickel_file(require_string(arguments, "path")?, "path")?;
    let field = match optional_string(arguments, "field")? {
        Some(raw_field) => Some(super::values::SafeFieldPath::parse(raw_field)?),
        None => None,
    };
    Ok(MantleInvocation::Eval { file, field })
}

fn decode_search(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    let query = super::values::SafeQuery::parse(require_string(arguments, "query")?)?;
    let limit = super::values::BoundedLimit::parse(arguments.get("limit"))?;
    Ok(MantleInvocation::Search { query, limit })
}

fn decode_doctor(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    let profile = match optional_string(arguments, "profile")? {
        Some(raw_profile) => super::types::DoctorProfile::parse(raw_profile)?,
        None => super::types::DoctorProfile::Build,
    };
    Ok(MantleInvocation::Doctor { profile })
}

fn decode_sbom(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    let lockfile = super::values::SafeRelPath::parse_lockfile(require_string(arguments, "lockfile")?, "lockfile")?;
    let format = match optional_string(arguments, "format")? {
        Some(raw_format) => super::types::SbomFormat::parse(raw_format)?,
        None => super::types::SbomFormat::CycloneDx,
    };
    Ok(MantleInvocation::Sbom { lockfile, format })
}

fn decode_verify(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    target: &super::values::MantleTarget,
) -> Result<MantleInvocation, super::types::MantleError> {
    let target_kind = super::types::VerifyTargetKind::parse(require_string(arguments, "target_kind")?)?;
    let raw_path = require_string(arguments, "target_path")?;
    let resolved_path = match target_kind {
        super::types::VerifyTargetKind::Binary => {
            target.repository_root.join_relative(&super::values::SafeRelPath::parse(raw_path, "target_path")?)
        }
        super::types::VerifyTargetKind::Store => resolve_store_verify_path(raw_path, target)?,
    };
    Ok(MantleInvocation::Verify {
        target_kind,
        resolved_path,
    })
}

fn resolve_store_verify_path(
    raw: &str,
    target: &super::values::MantleTarget,
) -> Result<String, super::types::MantleError> {
    if raw.contains(super::types::NUL_CHAR) {
        return Err(super::types::MantleError::NullByteRejected);
    }
    if raw.is_empty() {
        return Err(super::types::MantleError::EmptyValue("target_path"));
    }
    if raw.len() > MAX_STORE_PATH_BYTES {
        return Err(super::types::MantleError::ValueTooLong("target_path"));
    }
    if raw.starts_with(super::types::FLAG_PREFIX) {
        return Err(super::types::MantleError::FlagInjection);
    }
    if raw.contains(super::types::BACKSLASH) {
        return Err(super::types::MantleError::PathTraversal);
    }
    let path = std::path::Path::new(raw);
    if !path.is_absolute() {
        let rel = super::values::SafeRelPath::parse(raw, "target_path")?;
        let base = target.store_dir.as_ref().unwrap_or(&target.repository_root);
        return Ok(base.join_relative(&rel));
    }
    let has_traversal = path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir | std::path::Component::CurDir));
    if has_traversal {
        return Err(super::types::MantleError::PathTraversal);
    }
    if !is_admitted_store_prefix(path, target) {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    }
    debug_assert!(path.is_absolute());
    debug_assert!(!raw.starts_with(super::types::FLAG_PREFIX));
    Ok(raw.to_string())
}

fn is_admitted_store_prefix(path: &std::path::Path, target: &super::values::MantleTarget) -> bool {
    let is_in_store_dir =
        target.store_dir.as_ref().is_some_and(|dir| path.starts_with(std::path::Path::new(dir.as_str())));
    let is_in_repo = path.starts_with(std::path::Path::new(target.repository_root.as_str()));
    let is_in_mantle = path.starts_with(std::path::Path::new(MANTLE_STORE_PREFIX));
    let is_in_nix = path.starts_with(std::path::Path::new(NIX_STORE_PREFIX));
    is_in_store_dir || is_in_repo || is_in_mantle || is_in_nix
}

fn decode_build(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    Ok(MantleInvocation::Build {
        target: super::values::SafeBuildTarget::parse(require_string(arguments, "target")?)?,
    })
}
