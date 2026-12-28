//! Pure argument decoding and deterministic CLI argv builder for `mantle.workspace`.

const MAX_ARGV_ITEMS: usize = 64;

/// Typed verify target separating workspace binary paths from admitted store entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyTarget {
    Binary(super::values::SafeRelPath),
    Store(super::verify_values::StoreEntryName),
}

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
        project_name: super::verify_values::SafeProjectName,
    },
    Verify {
        target_kind: super::types::VerifyTargetKind,
        verify_target: VerifyTarget,
        trusted_pubkeys: Vec<super::verify_values::TrustedPubkey>,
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
        self.build_argv_with_resolved_file(target, None)
    }

    pub fn build_argv_with_resolved_file(
        &self,
        target: &super::values::MantleTarget,
        resolved_file: Option<&str>,
    ) -> Vec<String> {
        let mut argv = Vec::with_capacity(MAX_ARGV_ITEMS);
        match self {
            Self::Eval { file, field } => {
                let file_arg =
                    resolved_file.map_or_else(|| target.repository_root.join_relative(file), ToString::to_string);
                argv.extend([
                    "eval".into(),
                    file_arg,
                    "--json".into(),
                    "--allow-root".into(),
                    target.repository_root.as_str().to_string(),
                    "--no-cache".into(),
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
            Self::Sbom {
                lockfile,
                format,
                project_name,
            } => {
                let lock_arg =
                    resolved_file.map_or_else(|| target.repository_root.join_relative(lockfile), ToString::to_string);
                argv.extend([
                    "sbom".into(),
                    "--lock".into(),
                    lock_arg,
                    "--format".into(),
                    format.as_str().to_string(),
                    "--name".into(),
                    project_name.as_str().to_string(),
                    "--json".into(),
                ]);
                push_store_flags(&mut argv, target);
            }
            Self::Verify {
                verify_target,
                trusted_pubkeys,
                ..
            } => match verify_target {
                VerifyTarget::Store(entry) => {
                    argv.extend(["store".into(), "verify".into(), "--json".into()]);
                    push_store_flags(&mut argv, target);
                    argv.push(entry.as_str().to_string());
                }
                VerifyTarget::Binary(rel_path) => {
                    let bin_arg = resolved_file
                        .map_or_else(|| target.repository_root.join_relative(rel_path), ToString::to_string);
                    argv.extend(["verify".into(), "--json".into()]);
                    for key in trusted_pubkeys {
                        argv.extend(["--trusted-pubkey".into(), key.as_str().to_string()]);
                    }
                    push_store_flags(&mut argv, target);
                    argv.push(bin_arg);
                }
            },
            Self::Build { target: build_target } => {
                let rendered = match build_target {
                    super::values::SafeBuildTarget::NickelFile(rel) => {
                        resolved_file.map_or_else(|| target.repository_root.join_relative(rel), ToString::to_string)
                    }
                    super::values::SafeBuildTarget::FlakeSelector(selector) => selector.clone(),
                };
                argv.extend(["build".into(), rendered, "--json".into()]);
                argv.extend(["--store".into(), target.effective_build_store_dir()]);
                argv.extend(["--state-dir".into(), target.effective_build_state_dir()]);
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

fn ensure_known_arguments(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    allowed: &[&str],
) -> Result<(), super::types::MantleError> {
    if arguments.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(super::types::MantleError::UnknownArgument);
    }
    Ok(())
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
    ensure_known_arguments(arguments, &["path", "field"])?;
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
    ensure_known_arguments(arguments, &["query", "limit"])?;
    let query = super::values::SafeQuery::parse(require_string(arguments, "query")?)?;
    let limit = super::values::BoundedLimit::parse(arguments.get("limit"))?;
    Ok(MantleInvocation::Search { query, limit })
}

fn decode_doctor(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    ensure_known_arguments(arguments, &["profile"])?;
    let profile = match optional_string(arguments, "profile")? {
        Some(raw_profile) => super::types::DoctorProfile::parse(raw_profile)?,
        None => super::types::DoctorProfile::Build,
    };
    Ok(MantleInvocation::Doctor { profile })
}

fn decode_sbom(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    ensure_known_arguments(arguments, &["lockfile", "format", "name"])?;
    let lockfile = super::values::SafeRelPath::parse_lockfile(require_string(arguments, "lockfile")?, "lockfile")?;
    let format = match optional_string(arguments, "format")? {
        Some(raw_format) => super::types::SbomFormat::parse(raw_format)?,
        None => super::types::SbomFormat::CycloneDx,
    };
    let project_name = match optional_string(arguments, "name")? {
        Some(raw_name) => super::verify_values::SafeProjectName::parse(raw_name)?,
        None => super::verify_values::SafeProjectName::derive_from_lockfile(&lockfile),
    };
    Ok(MantleInvocation::Sbom {
        lockfile,
        format,
        project_name,
    })
}

fn decode_verify(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
    target: &super::values::MantleTarget,
) -> Result<MantleInvocation, super::types::MantleError> {
    ensure_known_arguments(arguments, &["target_kind", "target_path", "trusted_pubkeys"])?;
    let target_kind = super::types::VerifyTargetKind::parse(require_string(arguments, "target_kind")?)?;
    let raw_path = require_string(arguments, "target_path")?;
    let trusted_pubkeys = super::verify_values::TrustedPubkey::parse_list(arguments.get("trusted_pubkeys"))?;
    let verify_target = match target_kind {
        super::types::VerifyTargetKind::Binary => {
            VerifyTarget::Binary(super::values::SafeRelPath::parse(raw_path, "target_path")?)
        }
        super::types::VerifyTargetKind::Store => {
            if !trusted_pubkeys.is_empty() {
                return Err(super::types::MantleError::InvalidArgumentType("trusted_pubkeys"));
            }
            VerifyTarget::Store(super::verify_values::StoreEntryName::parse(raw_path, target)?)
        }
    };
    Ok(MantleInvocation::Verify {
        target_kind,
        verify_target,
        trusted_pubkeys,
    })
}

fn decode_build(
    arguments: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<MantleInvocation, super::types::MantleError> {
    ensure_known_arguments(arguments, &["target"])?;
    Ok(MantleInvocation::Build {
        target: super::values::SafeBuildTarget::parse(require_string(arguments, "target")?)?,
    })
}
