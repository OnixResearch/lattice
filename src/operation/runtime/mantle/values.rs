//! Validated domain newtypes for the pure `mantle.workspace` functional core.

const MIN_SEARCH_LIMIT: u32 = 1;
const MAX_ROOT_PATH_BYTES: usize = 4_096;
const MAX_REL_PATH_BYTES: usize = 256;
const MAX_QUERY_BYTES: usize = 256;
const MAX_FIELD_BYTES: usize = 128;
const MAX_SELECTOR_BYTES: usize = 128;
const MAX_TARGET_KEYS: usize = 3;
const FLAKE_SELECTOR_PREFIX: &str = ".#";

/// Validated absolute normalized root directory path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedRoot(String);

impl AdmittedRoot {
    pub fn parse(raw: &str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        let is_bounded = !raw.is_empty() && raw.len() <= MAX_ROOT_PATH_BYTES && !raw.contains(super::types::BACKSLASH);
        let path = std::path::Path::new(raw);
        if !is_bounded || !path.is_absolute() {
            return Err(super::types::MantleError::InvalidRootPath);
        }
        let has_traversal = path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir | std::path::Component::CurDir));
        if has_traversal {
            return Err(super::types::MantleError::PathTraversal);
        }
        debug_assert!(path.is_absolute());
        debug_assert!(!raw.is_empty());
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn join_relative(&self, rel: &SafeRelPath) -> String {
        self.join_subpath(rel.as_str())
    }

    pub fn join_subpath(&self, subpath: &str) -> String {
        let joined = std::path::Path::new(&self.0).join(subpath);
        debug_assert!(!subpath.is_empty());
        debug_assert!(joined.starts_with(&self.0));
        debug_assert!(joined.is_absolute());
        joined.to_string_lossy().into_owned()
    }
}

/// Validated relative path confined strictly inside an admitted root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeRelPath(String);

impl SafeRelPath {
    pub fn parse(raw: &str, field: &'static str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.is_empty() {
            return Err(super::types::MantleError::EmptyValue(field));
        }
        if raw.len() > MAX_REL_PATH_BYTES {
            return Err(super::types::MantleError::ValueTooLong(field));
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        let path = std::path::Path::new(raw);
        let is_normal_only = !raw.starts_with('/')
            && !raw.contains(super::types::BACKSLASH)
            && path.components().all(|component| matches!(component, std::path::Component::Normal(_)));
        if !is_normal_only {
            return Err(super::types::MantleError::PathTraversal);
        }
        debug_assert!(!path.is_absolute());
        debug_assert!(!raw.starts_with(super::types::FLAG_PREFIX));
        Ok(Self(raw.to_string()))
    }

    pub fn parse_nickel_file(raw: &str, field: &'static str) -> Result<Self, super::types::MantleError> {
        let parsed = Self::parse(raw, field)?;
        if !parsed.0.ends_with(".ncl") {
            return Err(super::types::MantleError::InvalidExtension(field));
        }
        Ok(parsed)
    }

    pub fn parse_lockfile(raw: &str, field: &'static str) -> Result<Self, super::types::MantleError> {
        let parsed = Self::parse(raw, field)?;
        if !parsed.0.ends_with(".lock") {
            return Err(super::types::MantleError::InvalidExtension(field));
        }
        Ok(parsed)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validated search query for `mantle search`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeQuery(String);

impl SafeQuery {
    pub fn parse(raw: &str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.trim().is_empty() {
            return Err(super::types::MantleError::EmptyValue("query"));
        }
        if raw.len() > MAX_QUERY_BYTES {
            return Err(super::types::MantleError::ValueTooLong("query"));
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        if raw.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(super::types::MantleError::InvalidArgumentType("query"));
        }
        debug_assert!(!raw.trim().is_empty());
        debug_assert!(!raw.starts_with(super::types::FLAG_PREFIX));
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Bounded result limit for `mantle search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundedLimit(u32);

impl BoundedLimit {
    pub fn parse(raw: Option<&serde_json::Value>) -> Result<Self, super::types::MantleError> {
        let Some(value) = raw else {
            return Ok(Self(super::types::DEFAULT_SEARCH_LIMIT));
        };
        let count = value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .ok_or(super::types::MantleError::InvalidSearchLimit)?;
        if !(MIN_SEARCH_LIMIT..=super::types::MAX_SEARCH_LIMIT).contains(&count) {
            return Err(super::types::MantleError::InvalidSearchLimit);
        }
        debug_assert!(count >= MIN_SEARCH_LIMIT);
        debug_assert!(count <= super::types::MAX_SEARCH_LIMIT);
        Ok(Self(count))
    }

    pub const fn value(self) -> u32 {
        self.0
    }
}

/// Validated optional Nickel attribute path for `mantle eval --field`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeFieldPath(String);

impl SafeFieldPath {
    pub fn parse(raw: &str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        let is_len_ok = !raw.is_empty() && raw.len() <= MAX_FIELD_BYTES;
        let is_charset_ok = raw.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        let has_bad_dot = raw.starts_with('.') || raw.ends_with('.') || raw.contains("..");
        if !is_len_ok || !is_charset_ok || has_bad_dot {
            return Err(super::types::MantleError::InvalidFieldPath);
        }
        debug_assert!(!raw.is_empty());
        debug_assert!(!raw.contains(".."));
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validated build selector: either an admitted `.ncl` file or a `.#<name>` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafeBuildTarget {
    NickelFile(SafeRelPath),
    FlakeSelector(String),
}

impl SafeBuildTarget {
    pub fn parse(raw: &str) -> Result<Self, super::types::MantleError> {
        if raw.contains(super::types::NUL_CHAR) {
            return Err(super::types::MantleError::NullByteRejected);
        }
        if raw.is_empty() {
            return Err(super::types::MantleError::EmptyValue("target"));
        }
        if raw.starts_with(super::types::FLAG_PREFIX) {
            return Err(super::types::MantleError::FlagInjection);
        }
        let Some(selector) = raw.strip_prefix(FLAKE_SELECTOR_PREFIX) else {
            return Ok(Self::NickelFile(SafeRelPath::parse_nickel_file(raw, "target")?));
        };
        let is_len_ok = !selector.is_empty() && selector.len() <= MAX_SELECTOR_BYTES;
        let is_charset_ok =
            selector.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
        let has_unsafe_dot = selector.starts_with('.') || selector.starts_with('-') || selector.contains("..");
        if !is_len_ok || !is_charset_ok || has_unsafe_dot {
            return Err(super::types::MantleError::InvalidSelector);
        }
        debug_assert!(raw.starts_with(FLAKE_SELECTOR_PREFIX));
        debug_assert!(!selector.is_empty());
        Ok(Self::FlakeSelector(raw.to_string()))
    }
}

/// Validated target map for a `mantle.workspace` instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MantleTarget {
    pub repository_root: AdmittedRoot,
    pub store_dir: Option<AdmittedRoot>,
    pub state_dir: Option<AdmittedRoot>,
}

impl MantleTarget {
    pub fn parse(
        target: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<Self, super::types::MantleError> {
        if target.is_empty() || target.len() > MAX_TARGET_KEYS {
            return Err(super::types::MantleError::InvalidTargetKey);
        }
        for key in target.keys().take(MAX_TARGET_KEYS) {
            let is_admitted = matches!(
                key.as_str(),
                super::super::REPOSITORY_ROOT_TARGET | super::types::STORE_DIR_TARGET | super::types::STATE_DIR_TARGET
            );
            if !is_admitted {
                return Err(super::types::MantleError::InvalidTargetKey);
            }
        }
        let repo_raw = target
            .get(super::super::REPOSITORY_ROOT_TARGET)
            .and_then(serde_json::Value::as_str)
            .ok_or(super::types::MantleError::InvalidRootPath)?;
        let repository_root = AdmittedRoot::parse(repo_raw)?;
        let store_dir = parse_optional_root(target.get(super::types::STORE_DIR_TARGET))?;
        let state_dir = parse_optional_root(target.get(super::types::STATE_DIR_TARGET))?;
        debug_assert!(std::path::Path::new(repository_root.as_str()).is_absolute());
        debug_assert!(target.len() <= MAX_TARGET_KEYS);
        Ok(Self {
            repository_root,
            store_dir,
            state_dir,
        })
    }

    pub fn effective_build_store_dir(&self) -> String {
        self.store_dir.as_ref().map_or_else(
            || self.repository_root.join_subpath(super::types::DEFAULT_BUILD_STORE_SUBDIR),
            |dir| dir.as_str().to_string(),
        )
    }

    pub fn effective_build_state_dir(&self) -> String {
        self.state_dir.as_ref().map_or_else(
            || self.repository_root.join_subpath(super::types::DEFAULT_BUILD_STATE_SUBDIR),
            |dir| dir.as_str().to_string(),
        )
    }
}

fn parse_optional_root(raw: Option<&serde_json::Value>) -> Result<Option<AdmittedRoot>, super::types::MantleError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let text = value.as_str().ok_or(super::types::MantleError::InvalidRootPath)?;
            Ok(Some(AdmittedRoot::parse(text)?))
        }
    }
}
