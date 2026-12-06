//! Compile-time validated domain newtypes for `chaoscontrol.explore` route
//! arguments and isolated output paths.
//!
//! Each type owns a private inner representation that can only be constructed
//! through its fallible validator, making unnormalized paths, out-of-range
//! resource bounds, invalid workload names, and malformed BLAKE3 digests
//! unrepresentable inside decoded requests and worker helpers.

/// Lexically normalized, non-root absolute path bounded by [`super::route::MAX_PATH_BYTES`]
/// with no control characters, `.` segments, `..` traversal, trailing slashes, or
/// platform prefixes.
///
/// Direct construction from an unvalidated string does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::NormalizedAbsPath;
///
/// let _ = NormalizedAbsPath("/tmp//unnormalized/./dir/".to_string());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NormalizedAbsPath(String);

impl NormalizedAbsPath {
    /// Parse and lexically normalize an absolute non-root path.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` is empty, exceeds
    /// [`super::route::MAX_PATH_BYTES`], contains control characters, is relative,
    /// refers to the filesystem root alone, contains `..` or a prefix, or is not
    /// valid UTF-8.
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        let is_within_bounds = !raw.is_empty() && raw.len() <= super::route::MAX_PATH_BYTES;
        if !is_within_bounds || raw.chars().any(char::is_control) {
            return Err(super::Error::InvalidArguments);
        }
        let mut has_root = false;
        let mut normalized = String::with_capacity(raw.len());
        for component in std::path::Path::new(raw).components() {
            match component {
                std::path::Component::RootDir => has_root = true,
                std::path::Component::Normal(segment) => {
                    let text = segment.to_str().ok_or(super::Error::InvalidArguments)?;
                    let next_len = normalized.len().saturating_add(1).saturating_add(text.len());
                    if next_len > super::route::MAX_PATH_BYTES {
                        return Err(super::Error::InvalidArguments);
                    }
                    normalized.push('/');
                    normalized.push_str(text);
                }
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir | std::path::Component::Prefix(_) => {
                    return Err(super::Error::InvalidArguments);
                }
            }
        }
        if !has_root || normalized.is_empty() {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(normalized))
    }

    /// Borrow the canonical normalized path string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Borrow the canonical normalized path as a [`std::path::Path`].
    #[must_use]
    pub fn as_path(&self) -> &std::path::Path {
        std::path::Path::new(&self.0)
    }

    /// Consume the wrapper and return the owned canonical normalized path string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for NormalizedAbsPath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for NormalizedAbsPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl AsRef<std::path::Path> for NormalizedAbsPath {
    fn as_ref(&self) -> &std::path::Path {
        self.as_path()
    }
}

impl std::str::FromStr for NormalizedAbsPath {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for NormalizedAbsPath {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for NormalizedAbsPath {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

/// Validated `repeatability_gate` workload identifier (`1..=MAX_WORKLOAD_BYTES`,
/// not `.` or `..`, ASCII alphanumeric plus `.`, `_`, `-`).
///
/// Direct construction from an unvalidated string does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::WorkloadName;
///
/// let _ = WorkloadName("../escape".to_string());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkloadName(String);

impl WorkloadName {
    /// Parse and validate a ChaosControl workload identifier.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` is empty, exceeds
    /// [`super::route::MAX_WORKLOAD_BYTES`], equals `.` or `..`, or contains any
    /// byte outside ASCII alphanumeric and `._-`.
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        let is_within_bounds = !raw.is_empty() && raw.len() <= super::route::MAX_WORKLOAD_BYTES;
        let is_dot_entry = raw == "." || raw == "..";
        let has_only_safe_bytes =
            raw.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !is_within_bounds || is_dot_entry || !has_only_safe_bytes {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(raw.to_string()))
    }

    /// Borrow the validated workload identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper and return the owned workload identifier.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for WorkloadName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for WorkloadName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for WorkloadName {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for WorkloadName {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for WorkloadName {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

/// Validated guest VM memory budget in MiB (`MIN_MEMORY_MB..=MAX_MEMORY_MB`).
///
/// Direct construction with an unchecked integer does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedMemoryMb;
///
/// let _ = BoundedMemoryMb(0);
/// ```
///
/// Distinct bounded numeric roles are not interchangeable at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedMaxFrontier;
/// use lattice::chaoscontrol::route::BoundedMemoryMb;
///
/// fn takes_frontier(_: BoundedMaxFrontier) {}
///
/// let mem = BoundedMemoryMb::new(256).unwrap();
/// takes_frontier(mem);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedMemoryMb(u64);

impl BoundedMemoryMb {
    /// Validate that `value` lies within
    /// [`super::route::MIN_MEMORY_MB`]..=[`super::route::MAX_MEMORY_MB`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `value` is outside the closed range.
    pub const fn new(value: u64) -> Result<Self, super::Error> {
        const { assert!(super::route::MIN_MEMORY_MB <= super::route::MAX_MEMORY_MB) };
        let is_in_range = value >= super::route::MIN_MEMORY_MB && value <= super::route::MAX_MEMORY_MB;
        if !is_in_range {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(value))
    }

    /// Return the validated memory limit in MiB.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for BoundedMemoryMb {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl TryFrom<u64> for BoundedMemoryMb {
    type Error = super::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BoundedMemoryMb> for u64 {
    fn from(value: BoundedMemoryMb) -> Self {
        value.0
    }
}

/// Validated explorer frontier size cap (`MIN_MAX_FRONTIER..=MAX_MAX_FRONTIER`).
///
/// Direct construction with an unchecked integer does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedMaxFrontier;
///
/// let _ = BoundedMaxFrontier(0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedMaxFrontier(u64);

impl BoundedMaxFrontier {
    /// Validate that `value` lies within
    /// [`super::route::MIN_MAX_FRONTIER`]..=[`super::route::MAX_MAX_FRONTIER`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `value` is outside the closed range.
    pub const fn new(value: u64) -> Result<Self, super::Error> {
        const { assert!(super::route::MIN_MAX_FRONTIER <= super::route::MAX_MAX_FRONTIER) };
        let is_in_range = value >= super::route::MIN_MAX_FRONTIER && value <= super::route::MAX_MAX_FRONTIER;
        if !is_in_range {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(value))
    }

    /// Return the validated frontier cap.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for BoundedMaxFrontier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl TryFrom<u64> for BoundedMaxFrontier {
    type Error = super::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BoundedMaxFrontier> for u64 {
    fn from(value: BoundedMaxFrontier) -> Self {
        value.0
    }
}

/// Validated guest VM cluster size (`MIN_VMS..=MAX_VMS`).
///
/// Direct construction with an unchecked integer does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedVmCount;
///
/// let _ = BoundedVmCount(0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedVmCount(u64);

impl BoundedVmCount {
    /// Validate that `value` lies within [`super::route::MIN_VMS`]..=[`super::route::MAX_VMS`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `value` is outside the closed range.
    pub const fn new(value: u64) -> Result<Self, super::Error> {
        const { assert!(super::route::MIN_VMS <= super::route::MAX_VMS) };
        let is_in_range = value >= super::route::MIN_VMS && value <= super::route::MAX_VMS;
        if !is_in_range {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(value))
    }

    /// Return the validated VM count.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for BoundedVmCount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl TryFrom<u64> for BoundedVmCount {
    type Error = super::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BoundedVmCount> for u64 {
    fn from(value: BoundedVmCount) -> Self {
        value.0
    }
}

/// Canonical pinned BLAKE3 content identity validated via
/// [`crate::operation::identity::validate`] (`b3:<64 lowercase hex chars>`).
///
/// Direct construction from an unvalidated digest string does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::PinnedBlake3Identity;
///
/// let _ = PinnedBlake3Identity("sha256:not-blake3".to_string());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinnedBlake3Identity(String);

impl PinnedBlake3Identity {
    /// Parse and validate a canonical `b3:<64 lowercase hex>` identity string.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` does not satisfy
    /// [`crate::operation::identity::validate`].
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        if !crate::operation::identity::validate(raw) {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(raw.to_string()))
    }

    /// Borrow the canonical BLAKE3 identity string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper and return the owned canonical BLAKE3 identity string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for PinnedBlake3Identity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for PinnedBlake3Identity {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for PinnedBlake3Identity {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for PinnedBlake3Identity {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for PinnedBlake3Identity {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}
