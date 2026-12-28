//! Additional validated domain newtypes for verification keys, SBOM project names,
//! and store entry targets in the pure `mantle.workspace` functional core.

const MAX_PROJECT_NAME_BYTES: usize = 128;
const MAX_STORE_PATH_BYTES: usize = 1_024;
const DEFAULT_SBOM_PROJECT_NAME: &str = "workspace";
const MANTLE_STORE_PREFIX: &str = "/mantle/store";

/// Validated lowercase 64-hex Ed25519 public key for `mantle verify --trusted-pubkey`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPubkey(String);

impl TrustedPubkey {
    pub fn parse(raw: &str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        let is_valid_hex =
            raw.len() == super::types::TRUSTED_PUBKEY_HEX_LEN && raw.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !is_valid_hex {
            return Err(super::types::MantleError::InvalidTrustedPubkey);
        }
        let normalized = raw.to_ascii_lowercase();
        debug_assert_eq!(normalized.len(), super::types::TRUSTED_PUBKEY_HEX_LEN);
        debug_assert!(!normalized.starts_with(super::types::FLAG_PREFIX));
        Ok(Self(normalized))
    }

    pub fn parse_list(raw: Option<&serde_json::Value>) -> Result<Vec<Self>, super::types::MantleError> {
        let Some(value) = raw else {
            return Ok(Vec::new());
        };
        let items = value.as_array().ok_or(super::types::MantleError::InvalidArgumentType("trusted_pubkeys"))?;
        if items.len() > super::types::MAX_TRUSTED_PUBKEYS {
            return Err(super::types::MantleError::InvalidTrustedPubkey);
        }
        let mut keys = Vec::with_capacity(items.len());
        for item in items.iter().take(super::types::MAX_TRUSTED_PUBKEYS) {
            let text = item.as_str().ok_or(super::types::MantleError::InvalidTrustedPubkey)?;
            keys.push(Self::parse(text)?);
        }
        debug_assert!(keys.len() <= super::types::MAX_TRUSTED_PUBKEYS);
        Ok(keys)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validated deterministic project name passed to `mantle sbom --name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeProjectName(String);

impl SafeProjectName {
    pub fn parse(raw: &str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.is_empty() {
            return Err(super::types::MantleError::EmptyValue("name"));
        }
        if raw.len() > MAX_PROJECT_NAME_BYTES {
            return Err(super::types::MantleError::ValueTooLong("name"));
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        let is_charset_ok = raw.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !is_charset_ok {
            return Err(super::types::MantleError::InvalidProjectName);
        }
        debug_assert!(!raw.is_empty());
        debug_assert!(!raw.starts_with(super::types::FLAG_PREFIX));
        Ok(Self(raw.to_string()))
    }

    /// Derive a deterministic SBOM project name purely from the admitted relative lockfile path,
    /// independent of the parent host directory or worktree basename.
    pub fn derive_from_lockfile(lockfile: &super::values::SafeRelPath) -> Self {
        let parent = std::path::Path::new(lockfile.as_str()).parent();
        let joined = parent
            .map(|dir| {
                dir.components()
                    .filter_map(|component| match component {
                        std::path::Component::Normal(segment) => segment.to_str(),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("-")
            })
            .unwrap_or_default();
        let sanitized: String = joined
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                    ch
                } else {
                    '-'
                }
            })
            .take(MAX_PROJECT_NAME_BYTES)
            .collect();
        let trimmed = sanitized.trim_start_matches('-');
        let chosen = if trimmed.is_empty() {
            DEFAULT_SBOM_PROJECT_NAME
        } else {
            trimmed
        };
        debug_assert!(!chosen.is_empty());
        debug_assert!(!chosen.starts_with(super::types::FLAG_PREFIX));
        Self(chosen.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validated single store entry name for `mantle store verify`.
///
/// Strictly admits only entries under `store_dir` (when configured) or `/mantle/store`
/// (or a single relative store entry name representing an entry in the store),
/// NEVER arbitrary workspace files inside `repository_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreEntryName(String);

impl StoreEntryName {
    pub fn parse(raw: &str, target: &super::values::MantleTarget) -> Result<Self, super::types::MantleError> {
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
        let entry = if path.is_absolute() {
            extract_store_entry_from_absolute(path, target)?
        } else {
            validate_single_store_entry(raw)?
        };
        debug_assert!(!entry.is_empty());
        debug_assert!(!entry.starts_with(super::types::FLAG_PREFIX));
        debug_assert!(!entry.contains('/'));
        Ok(Self(entry))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn extract_store_entry_from_absolute(
    path: &std::path::Path,
    target: &super::values::MantleTarget,
) -> Result<String, super::types::MantleError> {
    let has_traversal = path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir | std::path::Component::CurDir));
    if has_traversal {
        return Err(super::types::MantleError::PathTraversal);
    }
    let remainder = strip_admitted_store_prefix(path, target)?;
    let mut components = remainder.components();
    let Some(std::path::Component::Normal(segment)) = components.next() else {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    };
    if components.next().is_some() {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    }
    let text = segment.to_str().ok_or(super::types::MantleError::StorePathOutsideAdmittedRoots)?;
    validate_single_store_entry(text)
}

fn strip_admitted_store_prefix<'a>(
    path: &'a std::path::Path,
    target: &super::values::MantleTarget,
) -> Result<&'a std::path::Path, super::types::MantleError> {
    if let Some(store_dir) = &target.store_dir
        && let Ok(stripped) = path.strip_prefix(std::path::Path::new(store_dir.as_str()))
    {
        return Ok(stripped);
    }
    if let Ok(stripped) = path.strip_prefix(std::path::Path::new(MANTLE_STORE_PREFIX)) {
        return Ok(stripped);
    }
    Err(super::types::MantleError::StorePathOutsideAdmittedRoots)
}

fn validate_single_store_entry(raw: &str) -> Result<String, super::types::MantleError> {
    if raw.is_empty() || raw.contains('/') || raw == "." || raw == ".." {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    }
    if raw.starts_with(super::types::FLAG_PREFIX) {
        return Err(super::types::MantleError::FlagInjection);
    }
    let is_safe_entry =
        raw.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'));
    if !is_safe_entry {
        return Err(super::types::MantleError::StorePathOutsideAdmittedRoots);
    }
    Ok(raw.to_string())
}
