//! Compile-time validated domain newtypes and receipt enums for
//! `chaoscontrol.explore` route arguments, isolated output paths, and
//! `chaoscontrol.run-summary.v1` / `chaoscontrol.campaign-summary.v1` /
//! `chaoscontrol.explorer-repeatability-gate.v1` observations.
//!
//! Each newtype owns a private inner representation that can only be
//! constructed through its fallible validator (including validating
//! `serde::Deserialize`), making unnormalized paths, malformed kernel cmdlines,
//! out-of-range resource bounds, invalid workload names, forged schema tags,
//! and malformed BLAKE3 digests unrepresentable inside decoded requests and
//! observed receipts.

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

    /// Return `true` when `self` is strictly nested inside `parent` by path
    /// component boundary (rejecting equal paths and naive string-prefix matches
    /// such as `/tmp/out2` against `/tmp/out`).
    #[must_use]
    pub fn is_strictly_within(&self, parent: &Self) -> bool {
        self != parent && self.as_path().starts_with(parent.as_path())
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

impl serde::Serialize for NormalizedAbsPath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for NormalizedAbsPath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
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

impl serde::Serialize for WorkloadName {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for WorkloadName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated non-empty extra kernel command line bounded by
/// [`super::route::MAX_EXTRA_CMDLINE_BYTES`] with no NUL, CR, LF, or other
/// control characters.
///
/// Direct construction from an unvalidated string does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::ValidatedExtraCmdline;
///
/// let _ = ValidatedExtraCmdline("quiet\ninjected".to_string());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ValidatedExtraCmdline(String);

impl ValidatedExtraCmdline {
    /// Parse and validate an extra guest kernel command line.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` is empty or
    /// whitespace-only, exceeds [`super::route::MAX_EXTRA_CMDLINE_BYTES`], or
    /// contains NUL, CR, LF, or any other control character.
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        let is_within_bounds = !raw.trim().is_empty() && raw.len() <= super::route::MAX_EXTRA_CMDLINE_BYTES;
        if !is_within_bounds || raw.chars().any(char::is_control) {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(raw.to_string()))
    }

    /// Borrow the validated extra kernel command line.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper and return the owned extra kernel command line.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for ValidatedExtraCmdline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for ValidatedExtraCmdline {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for ValidatedExtraCmdline {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for ValidatedExtraCmdline {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for ValidatedExtraCmdline {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl serde::Serialize for ValidatedExtraCmdline {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for ValidatedExtraCmdline {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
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

impl serde::Serialize for BoundedMemoryMb {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BoundedMemoryMb {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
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

impl serde::Serialize for BoundedMaxFrontier {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BoundedMaxFrontier {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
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

impl serde::Serialize for BoundedVmCount {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BoundedVmCount {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Validated 64-character lowercase hexadecimal BLAKE3 digest (`[0-9a-f]{64}`).
///
/// Direct construction from an unvalidated string does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::Blake3Hex;
///
/// let _ = Blake3Hex("not-a-64-char-hex-digest".to_string());
/// ```
///
/// Bare hex digests and prefixed `b3:` content identities are distinct nominal
/// types and cannot be substituted for one another at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::Blake3Hex;
/// use lattice::chaoscontrol::route::PinnedBlake3Identity;
///
/// fn takes_pinned(_: PinnedBlake3Identity) {}
///
/// let hex = Blake3Hex::parse(&"a".repeat(64)).unwrap();
/// takes_pinned(hex);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Blake3Hex(String);

impl Blake3Hex {
    /// Parse and validate a 64-character lowercase hexadecimal BLAKE3 digest.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` is not exactly
    /// [`crate::operation::model::BLAKE3_HEX_LENGTH`] lowercase hex characters.
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        let is_valid_hex = raw.len() == crate::operation::model::BLAKE3_HEX_LENGTH
            && raw.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if !is_valid_hex {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(raw.to_string()))
    }

    /// Borrow the lowercase hexadecimal BLAKE3 digest string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper and return the owned lowercase hexadecimal digest.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Display for Blake3Hex {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for Blake3Hex {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for Blake3Hex {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for Blake3Hex {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for Blake3Hex {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl serde::Serialize for Blake3Hex {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Blake3Hex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Canonical pinned BLAKE3 content identity (`b3:<64 lowercase hex chars>`)
/// composed over a validated [`Blake3Hex`] digest.
///
/// Direct construction from an unvalidated digest string does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::PinnedBlake3Identity;
///
/// let _ = PinnedBlake3Identity("sha256:not-blake3".to_string());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinnedBlake3Identity {
    canonical: String,
    digest: Blake3Hex,
}

impl PinnedBlake3Identity {
    /// Parse and validate a canonical `b3:<64 lowercase hex>` identity string.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` lacks the `b3:`
    /// prefix or its suffix is not a valid [`Blake3Hex`].
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        let hex = raw.strip_prefix(crate::operation::model::BLAKE3_PREFIX).ok_or(super::Error::InvalidArguments)?;
        let digest = Blake3Hex::parse(hex)?;
        debug_assert!(crate::operation::identity::validate(raw));
        Ok(Self {
            canonical: raw.to_string(),
            digest,
        })
    }

    /// Construct a canonical `b3:` content identity from a validated [`Blake3Hex`].
    #[must_use]
    pub fn from_digest(digest: Blake3Hex) -> Self {
        let canonical = format!("{}{}", crate::operation::model::BLAKE3_PREFIX, digest.as_str());
        debug_assert!(crate::operation::identity::validate(&canonical));
        Self { canonical, digest }
    }

    /// Borrow the underlying validated 64-character lowercase hex digest.
    #[must_use]
    pub fn digest(&self) -> &Blake3Hex {
        &self.digest
    }

    /// Borrow the canonical `b3:<hex>` BLAKE3 identity string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Consume the wrapper and return the owned canonical `b3:<hex>` string.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.canonical
    }
}

impl std::fmt::Display for PinnedBlake3Identity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical)
    }
}

impl AsRef<str> for PinnedBlake3Identity {
    fn as_ref(&self) -> &str {
        &self.canonical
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

impl serde::Serialize for PinnedBlake3Identity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.canonical)
    }
}

impl<'de> serde::Deserialize<'de> for PinnedBlake3Identity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated witness for the exact `chaoscontrol.run-summary.v1` receipt schema.
///
/// Direct construction without parsing does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::RunSummarySchemaV1;
///
/// let _ = RunSummarySchemaV1(());
/// ```
///
/// Distinct receipt schema witnesses are not interchangeable at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::RepeatabilityGateSchemaV1;
/// use lattice::chaoscontrol::worker::RunSummarySchemaV1;
///
/// fn takes_run_schema(_: RunSummarySchemaV1) {}
///
/// let gate = RepeatabilityGateSchemaV1::parse("chaoscontrol.explorer-repeatability-gate.v1").unwrap();
/// takes_run_schema(gate);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunSummarySchemaV1(());

impl RunSummarySchemaV1 {
    /// Parse and validate the exact `chaoscontrol.run-summary.v1` schema string.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` does not equal
    /// [`super::route::SUMMARY_SCHEMA`].
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        if raw != super::route::SUMMARY_SCHEMA {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(()))
    }

    /// Borrow the canonical `chaoscontrol.run-summary.v1` schema string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        super::route::SUMMARY_SCHEMA
    }
}

impl std::fmt::Display for RunSummarySchemaV1 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl AsRef<str> for RunSummarySchemaV1 {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::str::FromStr for RunSummarySchemaV1 {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for RunSummarySchemaV1 {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for RunSummarySchemaV1 {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl serde::Serialize for RunSummarySchemaV1 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for RunSummarySchemaV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated witness for the exact `chaoscontrol.explorer-repeatability-gate.v1`
/// receipt schema.
///
/// Direct construction without parsing does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::RepeatabilityGateSchemaV1;
///
/// let _ = RepeatabilityGateSchemaV1(());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepeatabilityGateSchemaV1(());

impl RepeatabilityGateSchemaV1 {
    /// Parse and validate the exact `chaoscontrol.explorer-repeatability-gate.v1`
    /// schema string.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` does not equal
    /// [`super::route::REPEATABILITY_GATE_SCHEMA`].
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        if raw != super::route::REPEATABILITY_GATE_SCHEMA {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(()))
    }

    /// Borrow the canonical `chaoscontrol.explorer-repeatability-gate.v1` schema string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        super::route::REPEATABILITY_GATE_SCHEMA
    }
}

impl std::fmt::Display for RepeatabilityGateSchemaV1 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl AsRef<str> for RepeatabilityGateSchemaV1 {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::str::FromStr for RepeatabilityGateSchemaV1 {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for RepeatabilityGateSchemaV1 {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for RepeatabilityGateSchemaV1 {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl serde::Serialize for RepeatabilityGateSchemaV1 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for RepeatabilityGateSchemaV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Closed exploration strategy accepted by `chaoscontrol-explore run --mode`
/// and emitted in `chaoscontrol.run-summary.v1` and repeatability receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExplorationMode {
    FaultSchedule,
    InputTree,
    Hybrid,
}

impl ExplorationMode {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "fault-schedule" => Some(Self::FaultSchedule),
            "input-tree" => Some(Self::InputTree),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FaultSchedule => "fault-schedule",
            Self::InputTree => "input-tree",
            Self::Hybrid => "hybrid",
        }
    }
}

impl std::fmt::Display for ExplorationMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Closed outcome classification emitted in `chaoscontrol.run-summary.v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplorationOutcome {
    Clean,
    BugsFound,
    AssertionFloorFailed,
}

impl ExplorationOutcome {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "clean" => Some(Self::Clean),
            "bugs_found" => Some(Self::BugsFound),
            "assertion_floor_failed" => Some(Self::AssertionFloorFailed),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::BugsFound => "bugs_found",
            Self::AssertionFloorFailed => "assertion_floor_failed",
        }
    }
}

impl std::fmt::Display for ExplorationOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Closed assertion catalog validation status emitted in `chaoscontrol.run-summary.v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssertionCatalogStatus {
    Pending,
    Accepted,
    LegacyAmbiguous,
    FatalConflict,
}

impl AssertionCatalogStatus {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "accepted" => Some(Self::Accepted),
            "legacy_ambiguous" => Some(Self::LegacyAmbiguous),
            "fatal_conflict" => Some(Self::FatalConflict),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::LegacyAmbiguous => "legacy_ambiguous",
            Self::FatalConflict => "fatal_conflict",
        }
    }
}

impl std::fmt::Display for AssertionCatalogStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Closed frontier policy emitted in `chaoscontrol.run-summary.v1` and
/// `chaoscontrol.campaign-summary.v1`.
///
/// Only [`Self::Campaign`] is release-eligible; [`Self::LegacyDiagnostic`] and
/// [`Self::RewardUcb`] are diagnostic-only policies whose outputs fail closed
/// during observation.
///
/// Raw strings cannot be passed where [`FrontierPolicy`] is expected:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::FrontierPolicy;
///
/// fn takes_policy(_: FrontierPolicy) {}
/// takes_policy("campaign");
/// ```
///
/// Pattern matches over [`FrontierPolicy`] must be exhaustive:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::FrontierPolicy;
///
/// fn incomplete(policy: FrontierPolicy) -> bool {
///     match policy {
///         FrontierPolicy::Campaign => true,
///         FrontierPolicy::LegacyDiagnostic => false,
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierPolicy {
    /// Campaign-backed frontier with a durable selection journal (sole release-eligible policy).
    Campaign,
    /// Retired legacy in-process frontier retained only as explicit diagnostic rollback; never release-eligible.
    LegacyDiagnostic,
    /// Diagnostic integer reward-UCB pilot; never release-eligible.
    RewardUcb,
}

impl FrontierPolicy {
    /// Parse a canonical kebab-case frontier policy name.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "campaign" => Some(Self::Campaign),
            "legacy-diagnostic" => Some(Self::LegacyDiagnostic),
            "reward-ucb" => Some(Self::RewardUcb),
            _ => None,
        }
    }

    /// Borrow the canonical kebab-case frontier policy name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Campaign => "campaign",
            Self::LegacyDiagnostic => "legacy-diagnostic",
            Self::RewardUcb => "reward-ucb",
        }
    }

    /// Whether exploration outputs produced under this policy are eligible to
    /// pass fail-closed observation and release gates.
    #[must_use]
    pub const fn is_release_eligible(self) -> bool {
        match self {
            Self::Campaign => true,
            Self::LegacyDiagnostic | Self::RewardUcb => false,
        }
    }
}

impl std::fmt::Display for FrontierPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Validated campaign seed count (`MIN_CAMPAIGN_SEEDS..=MAX_CAMPAIGN_SEEDS`, i.e. `1..=1024`).
///
/// Direct construction with an unchecked integer does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedCampaignSeeds;
///
/// let _ = BoundedCampaignSeeds(0);
/// ```
///
/// Distinct bounded numeric roles are not interchangeable at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedCampaignSeeds;
/// use lattice::chaoscontrol::route::BoundedVmCount;
///
/// fn takes_vms(_: BoundedVmCount) {}
///
/// let seeds = BoundedCampaignSeeds::new(4).unwrap();
/// takes_vms(seeds);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedCampaignSeeds(u64);

impl BoundedCampaignSeeds {
    /// Validate that `value` lies within
    /// [`super::route::MIN_CAMPAIGN_SEEDS`]..=[`super::route::MAX_CAMPAIGN_SEEDS`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `value` is outside `1..=1024`.
    pub const fn new(value: u64) -> Result<Self, super::Error> {
        const { assert!(super::route::MIN_CAMPAIGN_SEEDS <= super::route::MAX_CAMPAIGN_SEEDS) };
        let is_in_range =
            value >= super::route::MIN_CAMPAIGN_SEEDS && value <= super::route::MAX_CAMPAIGN_SEEDS;
        if !is_in_range {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(value))
    }

    /// Return the validated campaign seed count.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for BoundedCampaignSeeds {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl TryFrom<u64> for BoundedCampaignSeeds {
    type Error = super::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BoundedCampaignSeeds> for u64 {
    fn from(value: BoundedCampaignSeeds) -> Self {
        value.0
    }
}

impl serde::Serialize for BoundedCampaignSeeds {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BoundedCampaignSeeds {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Closed helical scenario family accepted by `chaoscontrol-explore --scenario`
/// and emitted in `chaoscontrol.campaign-summary.v1`.
///
/// Raw strings cannot be passed where [`ScenarioFamily`] is expected:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::ScenarioFamily;
///
/// fn takes_scenario(_: ScenarioFamily) {}
/// takes_scenario("network-ring");
/// ```
///
/// Pattern matches over [`ScenarioFamily`] must be exhaustive:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::ScenarioFamily;
///
/// fn incomplete(family: ScenarioFamily) -> &'static str {
///     match family {
///         ScenarioFamily::NetworkRing => "network-ring",
///         ScenarioFamily::VolatileWriteRing => "volatile-write-ring",
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScenarioFamily {
    NetworkRing,
    VolatileWriteRing,
    DegradedIoRing,
}

impl ScenarioFamily {
    /// Parse a canonical kebab-case helical scenario family name.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "network-ring" => Some(Self::NetworkRing),
            "volatile-write-ring" => Some(Self::VolatileWriteRing),
            "degraded-io-ring" => Some(Self::DegradedIoRing),
            _ => None,
        }
    }

    /// Borrow the canonical kebab-case helical scenario family name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NetworkRing => "network-ring",
            Self::VolatileWriteRing => "volatile-write-ring",
            Self::DegradedIoRing => "degraded-io-ring",
        }
    }
}

impl std::fmt::Display for ScenarioFamily {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Validated non-empty, duplicate-free campaign seed list bounded to
/// `1..=MAX_CAMPAIGN_SEEDS` (`1..=1024`).
///
/// Direct construction from an unchecked `Vec<u64>` does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::ValidatedSeedSet;
///
/// let _ = ValidatedSeedSet(vec![]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ValidatedSeedSet(Vec<u64>);

impl ValidatedSeedSet {
    /// Validate a non-empty, duplicate-free seed list bounded by
    /// [`super::route::MAX_CAMPAIGN_SEEDS`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `seeds` is empty, exceeds
    /// [`super::route::MAX_CAMPAIGN_SEEDS`], or contains duplicate seeds.
    pub fn new(seeds: Vec<u64>) -> Result<Self, super::Error> {
        let max_len = usize::try_from(super::route::MAX_CAMPAIGN_SEEDS)
            .map_err(|_| super::Error::InvalidArguments)?;
        if seeds.is_empty() || seeds.len() > max_len {
            return Err(super::Error::InvalidArguments);
        }
        let mut seen = std::collections::BTreeSet::new();
        for &seed in &seeds {
            if !seen.insert(seed) {
                return Err(super::Error::InvalidArguments);
            }
        }
        Ok(Self(seeds))
    }

    /// Parse a comma-separated list of unique unsigned 64-bit seeds (e.g. `"42,43,44"`).
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` is empty, contains
    /// empty segments, whitespace, signs, non-digit bytes, overflowing `u64`
    /// values, duplicate seeds, or more than [`super::route::MAX_CAMPAIGN_SEEDS`] entries.
    pub fn parse_csv(raw: &str) -> Result<Self, super::Error> {
        if raw.is_empty() || raw.len() > super::route::MAX_SEEDS_CSV_BYTES {
            return Err(super::Error::InvalidArguments);
        }
        let max_len = usize::try_from(super::route::MAX_CAMPAIGN_SEEDS)
            .map_err(|_| super::Error::InvalidArguments)?;
        let mut seeds = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for segment in raw.split(',') {
            let is_canonical_digits = !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit());
            if !is_canonical_digits || seeds.len() >= max_len {
                return Err(super::Error::InvalidArguments);
            }
            let value = segment.parse::<u64>().map_err(|_| super::Error::InvalidArguments)?;
            if !seen.insert(value) {
                return Err(super::Error::InvalidArguments);
            }
            seeds.push(value);
        }
        if seeds.is_empty() {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(seeds))
    }

    /// Render the seed set as a canonical comma-separated list for `--seeds`.
    #[must_use]
    pub fn to_csv(&self) -> String {
        self.0.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
    }

    /// Borrow the validated seeds in their canonical order.
    #[must_use]
    pub fn as_slice(&self) -> &[u64] {
        &self.0
    }

    /// Return the number of seeds in this validated set (`1..=1024`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always `false` because [`ValidatedSeedSet`] is non-empty by construction.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Consume the wrapper and return the owned seed vector.
    #[must_use]
    pub fn into_inner(self) -> Vec<u64> {
        self.0
    }
}

impl std::fmt::Display for ValidatedSeedSet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.to_csv())
    }
}

impl std::str::FromStr for ValidatedSeedSet {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse_csv(raw)
    }
}

impl TryFrom<Vec<u64>> for ValidatedSeedSet {
    type Error = super::Error;

    fn try_from(seeds: Vec<u64>) -> Result<Self, Self::Error> {
        Self::new(seeds)
    }
}

impl serde::Serialize for ValidatedSeedSet {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        <Vec<u64> as serde::Serialize>::serialize(&self.0, serializer)
    }
}

impl<'de> serde::Deserialize<'de> for ValidatedSeedSet {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SeedSetVisitor;

        impl<'de> serde::de::Visitor<'de> for SeedSetVisitor {
            type Value = ValidatedSeedSet;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a non-empty unique array of u64 seeds or comma-separated seed string")
            }

            fn visit_str<E>(self, raw: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                ValidatedSeedSet::parse_csv(raw).map_err(serde::de::Error::custom)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let max_len = usize::try_from(super::route::MAX_CAMPAIGN_SEEDS)
                    .map_err(serde::de::Error::custom)?;
                let mut seeds = Vec::new();
                while let Some(seed) = seq.next_element::<u64>()? {
                    if seeds.len() >= max_len {
                        return Err(serde::de::Error::custom(super::Error::InvalidArguments));
                    }
                    seeds.push(seed);
                }
                ValidatedSeedSet::new(seeds).map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_any(SeedSetVisitor)
    }
}

/// Validated witness for the exact `chaoscontrol.campaign-summary.v1` receipt schema.
///
/// Direct construction without parsing does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::CampaignSummarySchemaV1;
///
/// let _ = CampaignSummarySchemaV1(());
/// ```
///
/// Distinct receipt schema witnesses are not interchangeable at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::CampaignSummarySchemaV1;
/// use lattice::chaoscontrol::worker::RunSummarySchemaV1;
///
/// fn takes_run_schema(_: RunSummarySchemaV1) {}
///
/// let campaign = CampaignSummarySchemaV1::parse("chaoscontrol.campaign-summary.v1").unwrap();
/// takes_run_schema(campaign);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CampaignSummarySchemaV1(());

impl CampaignSummarySchemaV1 {
    /// Parse and validate the exact `chaoscontrol.campaign-summary.v1` schema string.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `raw` does not equal
    /// [`super::route::CAMPAIGN_SUMMARY_SCHEMA`].
    pub fn parse(raw: &str) -> Result<Self, super::Error> {
        if raw != super::route::CAMPAIGN_SUMMARY_SCHEMA {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(()))
    }

    /// Borrow the canonical `chaoscontrol.campaign-summary.v1` schema string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        super::route::CAMPAIGN_SUMMARY_SCHEMA
    }
}

impl std::fmt::Display for CampaignSummarySchemaV1 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl AsRef<str> for CampaignSummarySchemaV1 {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::str::FromStr for CampaignSummarySchemaV1 {
    type Err = super::Error;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for CampaignSummarySchemaV1 {
    type Error = super::Error;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for CampaignSummarySchemaV1 {
    type Error = super::Error;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
    }
}

impl serde::Serialize for CampaignSummarySchemaV1 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for CampaignSummarySchemaV1 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated per-invocation process timeout budget in seconds (`60..=1800`, default `600`).
///
/// Direct construction with an unchecked integer does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedTimeoutSecs;
///
/// let _ = BoundedTimeoutSecs(0);
/// ```
///
/// Distinct bounded numeric roles are not interchangeable at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedMemoryMb;
/// use lattice::chaoscontrol::route::BoundedTimeoutSecs;
///
/// fn takes_memory(_: BoundedMemoryMb) {}
///
/// let timeout = BoundedTimeoutSecs::new(600).unwrap();
/// takes_memory(timeout);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedTimeoutSecs(u64);

impl BoundedTimeoutSecs {
    /// Minimum admitted ChaosControl process timeout in seconds (1 minute).
    pub const MIN_TIMEOUT_SECS: u64 = 60;
    /// Maximum admitted ChaosControl process timeout in seconds (30 minutes).
    pub const MAX_TIMEOUT_SECS: u64 = 1_800;
    /// Default ChaosControl process timeout in seconds (10 minutes).
    pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

    /// Validate that `value` lies within
    /// [`Self::MIN_TIMEOUT_SECS`]..=[`Self::MAX_TIMEOUT_SECS`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `value` is outside `60..=1800`.
    pub const fn new(value: u64) -> Result<Self, super::Error> {
        const { assert!(Self::MIN_TIMEOUT_SECS <= Self::MAX_TIMEOUT_SECS) };
        let is_in_range = value >= Self::MIN_TIMEOUT_SECS && value <= Self::MAX_TIMEOUT_SECS;
        if !is_in_range {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(value))
    }

    /// Return the validated process timeout in seconds.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl Default for BoundedTimeoutSecs {
    fn default() -> Self {
        const {
            assert!(Self::DEFAULT_TIMEOUT_SECS >= Self::MIN_TIMEOUT_SECS);
            assert!(Self::DEFAULT_TIMEOUT_SECS <= Self::MAX_TIMEOUT_SECS);
        };
        Self(Self::DEFAULT_TIMEOUT_SECS)
    }
}

impl std::fmt::Display for BoundedTimeoutSecs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl TryFrom<u64> for BoundedTimeoutSecs {
    type Error = super::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BoundedTimeoutSecs> for u64 {
    fn from(value: BoundedTimeoutSecs) -> Self {
        value.0
    }
}

impl serde::Serialize for BoundedTimeoutSecs {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BoundedTimeoutSecs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Validated parallel worker count per campaign seed (`1..=64`).
///
/// Direct construction with an unchecked integer does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedWorkersPerSeed;
///
/// let _ = BoundedWorkersPerSeed(0);
/// ```
///
/// Distinct bounded numeric roles are not interchangeable at compile time:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::BoundedVmCount;
/// use lattice::chaoscontrol::route::BoundedWorkersPerSeed;
///
/// fn takes_vms(_: BoundedVmCount) {}
///
/// let workers = BoundedWorkersPerSeed::new(4).unwrap();
/// takes_vms(workers);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedWorkersPerSeed(u64);

impl BoundedWorkersPerSeed {
    /// Minimum admitted parallel workers per seed.
    pub const MIN_WORKERS_PER_SEED: u64 = 1;
    /// Maximum admitted parallel workers per seed.
    pub const MAX_WORKERS_PER_SEED: u64 = 64;

    /// Validate that `value` lies within
    /// [`Self::MIN_WORKERS_PER_SEED`]..=[`Self::MAX_WORKERS_PER_SEED`].
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `value` is outside `1..=64`.
    pub const fn new(value: u64) -> Result<Self, super::Error> {
        const { assert!(Self::MIN_WORKERS_PER_SEED <= Self::MAX_WORKERS_PER_SEED) };
        let is_in_range = value >= Self::MIN_WORKERS_PER_SEED && value <= Self::MAX_WORKERS_PER_SEED;
        if !is_in_range {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(value))
    }

    /// Return the validated parallel worker count per seed.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for BoundedWorkersPerSeed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl TryFrom<u64> for BoundedWorkersPerSeed {
    type Error = super::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BoundedWorkersPerSeed> for u64 {
    fn from(value: BoundedWorkersPerSeed) -> Self {
        value.0
    }
}

impl serde::Serialize for BoundedWorkersPerSeed {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BoundedWorkersPerSeed {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <u64 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// Validated non-empty list of non-empty, trimmed, printable non-claim
/// statements carried by `chaoscontrol.run-summary.v1`,
/// `chaoscontrol.campaign-summary.v1`, and
/// `chaoscontrol.explorer-repeatability-gate.v1` receipts.
///
/// Direct construction from an unchecked `Vec<String>` does not compile:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::NonEmptyNonClaims;
///
/// let _ = NonEmptyNonClaims(vec![]);
/// ```
///
/// Raw `Vec<String>` values cannot be passed where [`NonEmptyNonClaims`] is expected:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::NonEmptyNonClaims;
///
/// fn takes_non_claims(_: NonEmptyNonClaims) {}
///
/// takes_non_claims(vec!["raw non-claim".to_string()]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NonEmptyNonClaims(Vec<String>);

impl NonEmptyNonClaims {
    /// Maximum admitted non-claim entries in one receipt.
    pub const MAX_ENTRIES: usize = 64;
    /// Maximum byte length of a single non-claim entry.
    pub const MAX_ENTRY_BYTES: usize = 1_024;

    fn is_valid_entry(entry: &str) -> bool {
        let is_within_bounds = !entry.is_empty() && entry.len() <= Self::MAX_ENTRY_BYTES;
        let is_clean_trimmed = entry.trim() == entry && !entry.chars().any(char::is_control);
        is_within_bounds && is_clean_trimmed
    }

    /// Validate a non-empty list of non-empty, trimmed, printable non-claim strings.
    ///
    /// # Errors
    ///
    /// Returns [`super::Error::InvalidArguments`] if `claims` is empty, exceeds
    /// [`Self::MAX_ENTRIES`], or contains any empty, blank, untrimmed, overlong,
    /// or control-character string.
    pub fn new(claims: Vec<String>) -> Result<Self, super::Error> {
        if claims.is_empty() || claims.len() > Self::MAX_ENTRIES {
            return Err(super::Error::InvalidArguments);
        }
        if !claims.iter().all(|entry| Self::is_valid_entry(entry)) {
            return Err(super::Error::InvalidArguments);
        }
        Ok(Self(claims))
    }

    /// Borrow the validated non-claim statements.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    /// Return the number of non-claim statements (`1..=MAX_ENTRIES`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always `false` because [`NonEmptyNonClaims`] is non-empty by construction.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Consume the wrapper and return the owned non-claim statements.
    #[must_use]
    pub fn into_inner(self) -> Vec<String> {
        self.0
    }
}

impl TryFrom<Vec<String>> for NonEmptyNonClaims {
    type Error = super::Error;

    fn try_from(claims: Vec<String>) -> Result<Self, Self::Error> {
        Self::new(claims)
    }
}

impl serde::Serialize for NonEmptyNonClaims {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        <Vec<String> as serde::Serialize>::serialize(&self.0, serializer)
    }
}

impl<'de> serde::Deserialize<'de> for NonEmptyNonClaims {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct NonClaimsVisitor;

        impl<'de> serde::de::Visitor<'de> for NonClaimsVisitor {
            type Value = NonEmptyNonClaims;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a non-empty JSON array of non-empty trimmed non-claim strings")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut claims = Vec::new();
                while let Some(entry) = seq.next_element::<String>()? {
                    if claims.len() >= NonEmptyNonClaims::MAX_ENTRIES {
                        return Err(serde::de::Error::custom(super::Error::InvalidArguments));
                    }
                    if !NonEmptyNonClaims::is_valid_entry(&entry) {
                        return Err(serde::de::Error::custom(super::Error::InvalidArguments));
                    }
                    claims.push(entry);
                }
                NonEmptyNonClaims::new(claims).map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_seq(NonClaimsVisitor)
    }
}
