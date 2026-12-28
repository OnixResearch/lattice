//! Runtime path canonicalization, symlink containment, admitted-root confinement,
//! and read-only preflight enforcement for `mantle.workspace`.
//!
//! Strictly called at execution time (never during pure workflow load/lint/plan/sim).

const PATHINFO_DB_FILENAME: &str = "pathinfo.redb";
const SIGNING_KEY_FILENAME: &str = "signing-key";
const MAX_MISSING_DIR_DEPTH: usize = 16;

pub(super) struct ConfinedExecution {
    pub target: super::values::MantleTarget,
    pub resolved_file: Option<String>,
    pub extra_env: std::collections::BTreeMap<String, String>,
}

/// Canonicalize `repository_root`, confine optional `store_dir`/`state_dir` strictly within
/// admitted roots, reject symlinks resolving outside `canonical_repository_root`, and verify
/// read-only store verify prerequisites so zero files or signing keys are created on disk.
pub(super) fn confine_runtime_invocation(
    method: super::types::MantleMethod,
    invocation: &super::args::MantleInvocation,
    target: &super::values::MantleTarget,
    admitted_roots: &std::collections::BTreeMap<String, std::path::PathBuf>,
) -> Result<ConfinedExecution, super::types::MantleError> {
    let canonical_repo_path = canonicalize_non_symlink_dir(std::path::Path::new(target.repository_root.as_str()))?;
    let mut allowed_roots = vec![canonical_repo_path.clone()];
    for root in admitted_roots.values() {
        if let Ok(canonical_root) = canonicalize_non_symlink_dir(root)
            && !allowed_roots.contains(&canonical_root)
        {
            allowed_roots.push(canonical_root);
        }
    }

    let allow_create = method.is_mutating();
    let canonical_store_dir = match &target.store_dir {
        Some(dir) => Some(confine_optional_dir(dir, &allowed_roots, allow_create)?),
        None if allow_create => Some(confine_default_build_dir(
            &canonical_repo_path,
            super::types::DEFAULT_BUILD_STORE_SUBDIR,
            &allowed_roots,
        )?),
        None => None,
    };
    let canonical_state_dir = match &target.state_dir {
        Some(dir) => Some(confine_optional_dir(dir, &allowed_roots, allow_create)?),
        None if allow_create => Some(confine_default_build_dir(
            &canonical_repo_path,
            super::types::DEFAULT_BUILD_STATE_SUBDIR,
            &allowed_roots,
        )?),
        None => None,
    };

    if matches!(invocation, super::args::MantleInvocation::Verify {
        verify_target: super::args::VerifyTarget::Store(_),
        ..
    }) {
        verify_read_only_store_state(canonical_store_dir.as_ref(), canonical_state_dir.as_ref())?;
    }

    let resolved_file = match invocation {
        super::args::MantleInvocation::Eval { file, .. } => {
            Some(canonicalize_contained_file(&canonical_repo_path, file)?)
        }
        super::args::MantleInvocation::Sbom { lockfile, .. } => {
            Some(canonicalize_contained_file(&canonical_repo_path, lockfile)?)
        }
        super::args::MantleInvocation::Verify {
            verify_target: super::args::VerifyTarget::Binary(rel),
            ..
        } => Some(canonicalize_contained_file(&canonical_repo_path, rel)?),
        super::args::MantleInvocation::Build {
            target: super::values::SafeBuildTarget::NickelFile(rel),
        } => Some(canonicalize_contained_file(&canonical_repo_path, rel)?),
        super::args::MantleInvocation::Build {
            target: super::values::SafeBuildTarget::FlakeSelector(_),
        } => {
            verify_optional_project_manifest(&canonical_repo_path, "crunch.ncl")?;
            verify_optional_project_manifest(&canonical_repo_path, "mantle.ncl")?;
            None
        }
        super::args::MantleInvocation::Search { .. }
        | super::args::MantleInvocation::Doctor { .. }
        | super::args::MantleInvocation::Verify {
            verify_target: super::args::VerifyTarget::Store(_),
            ..
        } => None,
    };

    let repo_root_str = canonical_repo_path.to_str().ok_or(super::types::MantleError::InvalidRootPath)?;
    let confined_target = super::values::MantleTarget {
        repository_root: super::values::AdmittedRoot::parse(repo_root_str)?,
        store_dir: canonical_store_dir,
        state_dir: canonical_state_dir,
    };
    let extra_env = match invocation {
        super::args::MantleInvocation::Search { .. } => read_only_search_env(),
        super::args::MantleInvocation::Eval { .. }
        | super::args::MantleInvocation::Doctor { .. }
        | super::args::MantleInvocation::Sbom { .. }
        | super::args::MantleInvocation::Verify { .. }
        | super::args::MantleInvocation::Build { .. } => std::collections::BTreeMap::new(),
    };
    debug_assert!(std::path::Path::new(confined_target.repository_root.as_str()).is_absolute());
    Ok(ConfinedExecution {
        target: confined_target,
        resolved_file,
        extra_env,
    })
}

fn canonicalize_non_symlink_dir(path: &std::path::Path) -> Result<std::path::PathBuf, super::types::MantleError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| super::types::MantleError::InvalidRootPath)?;
    if metadata.file_type().is_symlink() {
        return Err(super::types::MantleError::SymlinkEscape);
    }
    if !metadata.is_dir() {
        return Err(super::types::MantleError::InvalidRootPath);
    }
    std::fs::canonicalize(path).map_err(|_| super::types::MantleError::InvalidRootPath)
}

fn confine_default_build_dir(
    canonical_repo: &std::path::Path,
    subpath: &str,
    allowed_roots: &[std::path::PathBuf],
) -> Result<super::values::AdmittedRoot, super::types::MantleError> {
    let candidate = canonical_repo.join(subpath);
    let candidate_str = candidate.to_str().ok_or(super::types::MantleError::StorePathOutsideAdmittedRoots)?;
    let parsed = super::values::AdmittedRoot::parse(candidate_str)?;
    confine_optional_dir(&parsed, allowed_roots, true)
}

fn confine_optional_dir(
    dir: &super::values::AdmittedRoot,
    allowed_roots: &[std::path::PathBuf],
    allow_create: bool,
) -> Result<super::values::AdmittedRoot, super::types::MantleError> {
    let raw_path = std::path::Path::new(dir.as_str());
    let canonical = if allow_create {
        resolve_creatable_dir(raw_path)?
    } else {
        canonicalize_existing_dir(raw_path)?
    };
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    }
    let canonical_str = canonical.to_str().ok_or(super::types::MantleError::StorePathOutsideAdmittedRoots)?;
    super::values::AdmittedRoot::parse(canonical_str)
}

pub(super) fn canonicalize_existing_dir(
    raw_path: &std::path::Path,
) -> Result<std::path::PathBuf, super::types::MantleError> {
    let metadata =
        std::fs::symlink_metadata(raw_path).map_err(|_| super::types::MantleError::StorePathOutsideAdmittedRoots)?;
    if metadata.file_type().is_symlink() {
        return Err(super::types::MantleError::SymlinkEscape);
    }
    if !metadata.is_dir() {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    }
    std::fs::canonicalize(raw_path).map_err(|_| super::types::MantleError::StorePathOutsideAdmittedRoots)
}

pub(super) fn resolve_creatable_dir(
    raw_path: &std::path::Path,
) -> Result<std::path::PathBuf, super::types::MantleError> {
    let mut cursor = raw_path;
    let mut missing = Vec::new();
    for _ in 0..=MAX_MISSING_DIR_DEPTH {
        match std::fs::symlink_metadata(cursor) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(super::types::MantleError::SymlinkEscape);
                }
                if !metadata.is_dir() {
                    return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
                }
                let mut canonical = std::fs::canonicalize(cursor)
                    .map_err(|_| super::types::MantleError::StorePathOutsideAdmittedRoots)?;
                for component in missing.into_iter().rev() {
                    canonical.push(component);
                }
                debug_assert!(canonical.is_absolute());
                return Ok(canonical);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = cursor.file_name().ok_or(super::types::MantleError::StorePathOutsideAdmittedRoots)?;
                let parent = cursor.parent().ok_or(super::types::MantleError::StorePathOutsideAdmittedRoots)?;
                missing.push(name.to_os_string());
                cursor = parent;
            }
            Err(_) => return Err(super::types::MantleError::StorePathOutsideAdmittedRoots),
        }
    }
    Err(super::types::MantleError::StorePathOutsideAdmittedRoots)
}

/// Require an existing, already-initialized `store_dir` and `state_dir` (with `pathinfo.redb`
/// and `signing-key` present as regular non-symlink files) for read-only `mantle store verify`,
/// preventing fallback to `/tmp/.local/state/crunch` or Ed25519 private key generation.
fn verify_read_only_store_state(
    store_dir: Option<&super::values::AdmittedRoot>,
    state_dir: Option<&super::values::AdmittedRoot>,
) -> Result<(), super::types::MantleError> {
    let (Some(_store), Some(state)) = (store_dir, state_dir) else {
        return Err(super::types::MantleError::StateDirUninitialized);
    };
    let state_path = std::path::Path::new(state.as_str());
    for required_file in [PATHINFO_DB_FILENAME, SIGNING_KEY_FILENAME] {
        let candidate = state_path.join(required_file);
        let metadata =
            std::fs::symlink_metadata(&candidate).map_err(|_| super::types::MantleError::StateDirUninitialized)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(super::types::MantleError::StateDirUninitialized);
        }
    }
    Ok(())
}

fn canonicalize_contained_file(
    canonical_repo: &std::path::Path,
    rel: &super::values::SafeRelPath,
) -> Result<String, super::types::MantleError> {
    let joined = canonical_repo.join(rel.as_str());
    let canonical = std::fs::canonicalize(&joined).map_err(|_| super::types::MantleError::SymlinkEscape)?;
    if !canonical.starts_with(canonical_repo) {
        return Err(super::types::MantleError::SymlinkEscape);
    }
    let metadata = std::fs::metadata(&canonical).map_err(|_| super::types::MantleError::SymlinkEscape)?;
    if !metadata.is_file() {
        return Err(super::types::MantleError::SymlinkEscape);
    }
    let text = canonical.to_str().ok_or(super::types::MantleError::SymlinkEscape)?;
    debug_assert!(canonical.starts_with(canonical_repo));
    Ok(text.to_string())
}

fn verify_optional_project_manifest(
    canonical_repo: &std::path::Path,
    file_name: &str,
) -> Result<(), super::types::MantleError> {
    let candidate = canonical_repo.join(file_name);
    if std::fs::symlink_metadata(&candidate).is_ok() {
        let canonical = std::fs::canonicalize(&candidate).map_err(|_| super::types::MantleError::SymlinkEscape)?;
        if !canonical.starts_with(canonical_repo) {
            return Err(super::types::MantleError::SymlinkEscape);
        }
    }
    Ok(())
}

/// Expose only existing read-only XDG cache/data paths for `mantle search` (`nix-index` and
/// `user-store` lookup) without passing arbitrary ambient environment variables or secrets.
fn read_only_search_env() -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::new();
    let cache_dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| home::home_dir().map(|home| home.join(".cache")));
    if let Some(dir) = cache_dir
        && dir.is_absolute()
        && dir.is_dir()
        && let Some(text) = dir.to_str()
    {
        env.insert("XDG_CACHE_HOME".to_string(), text.to_string());
    }
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| home::home_dir().map(|home| home.join(".local/share")));
    if let Some(dir) = data_dir
        && dir.is_absolute()
        && dir.is_dir()
        && let Some(text) = dir.to_str()
    {
        env.insert("XDG_DATA_HOME".to_string(), text.to_string());
    }
    env
}
