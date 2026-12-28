//! Pure domain enums and error types for the `mantle.workspace` runtime.
//!
//! Zero filesystem, environment, clock, or network I/O.

pub const MANTLE_TYPE_ID: &str = "mantle.workspace";
pub const MANTLE_RUNTIME_KIND: &str = "process";
pub const MANTLE_RUNTIME_KEY: &str = "mantle-workspace-v1";
pub const MANTLE_RECEIPT_DOMAIN: &str = "lattice.mantle-operation-receipt.v1";
pub const MANTLE_LOGICAL_EXECUTABLE_PATH: &str = "/mantle/runtime/mantle";
pub const MANTLE_LOGICAL_EXECUTOR_DOMAIN: &str = "lattice.mantle-runtime-logical.v1";
pub const STORE_DIR_TARGET: &str = "store_dir";
pub const STATE_DIR_TARGET: &str = "state_dir";
pub const DEFAULT_BUILD_STORE_SUBDIR: &str = ".mantle/store";
pub const DEFAULT_BUILD_STATE_SUBDIR: &str = ".mantle/state";

pub const DEFAULT_SEARCH_LIMIT: u32 = 25;
pub const MAX_SEARCH_LIMIT: u32 = 200;
pub const MAX_TRUSTED_PUBKEYS: usize = 16;
pub const TRUSTED_PUBKEY_HEX_LEN: usize = 64;
pub(super) const NUL_CHAR: char = '\0';
pub(super) const FLAG_PREFIX: char = '-';
pub(super) const BACKSLASH: char = '\\';

/// Closed set of typed error causes for the `mantle.workspace` runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MantleError {
    UnsupportedMethod,
    MissingArgument(&'static str),
    InvalidArgumentType(&'static str),
    UnknownArgument,
    InvalidTargetKey,
    InvalidRootPath,
    PathTraversal,
    SymlinkEscape,
    FlagInjection,
    NullByteRejected,
    EmptyValue(&'static str),
    ValueTooLong(&'static str),
    InvalidExtension(&'static str),
    InvalidSelector,
    InvalidFieldPath,
    InvalidSbomFormat,
    InvalidProjectName,
    InvalidVerifyTargetKind,
    InvalidTrustedPubkey,
    InvalidDoctorProfile,
    InvalidSearchLimit,
    StorePathOutsideAdmittedRoots,
    StateDirUninitialized,
    PlanAdmissionViolation,
    MutationAuthorityRequired,
    ExecutableNotFound,
    ExecutableNotValid,
    NonZeroExit(Option<i32>),
    MalformedJsonOutput,
    InvalidOutputShape,
    EvalOutputTooLarge,
    ProhibitedOutputField,
    OutputContractViolation,
}

impl std::fmt::Display for MantleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedMethod => write!(formatter, "operation Mantle method is unsupported"),
            Self::MissingArgument(field) => write!(formatter, "operation Mantle argument `{field}` is required"),
            Self::InvalidArgumentType(field) => {
                write!(formatter, "operation Mantle argument `{field}` has invalid type")
            }
            Self::UnknownArgument => write!(formatter, "operation Mantle argument contains an unsupported key"),
            Self::InvalidTargetKey => write!(formatter, "operation Mantle target contains an unsupported key"),
            Self::InvalidRootPath => {
                write!(formatter, "operation Mantle root path must be an absolute normalized path")
            }
            Self::PathTraversal => write!(formatter, "operation Mantle path traversal is rejected"),
            Self::SymlinkEscape => {
                write!(formatter, "operation Mantle target resolved outside its canonical admitted root")
            }
            Self::FlagInjection => write!(formatter, "operation Mantle leading-dash flag injection is rejected"),
            Self::NullByteRejected => write!(formatter, "operation Mantle NUL byte is rejected"),
            Self::EmptyValue(field) => write!(formatter, "operation Mantle `{field}` must not be empty"),
            Self::ValueTooLong(field) => write!(formatter, "operation Mantle `{field}` exceeds its byte bound"),
            Self::InvalidExtension(field) => {
                write!(formatter, "operation Mantle `{field}` has an unsupported file suffix")
            }
            Self::InvalidSelector => write!(formatter, "operation Mantle flake selector is invalid"),
            Self::InvalidFieldPath => write!(formatter, "operation Mantle eval field path is invalid"),
            Self::InvalidSbomFormat => write!(formatter, "operation Mantle SBOM format must be cyclonedx or spdx"),
            Self::InvalidProjectName => write!(formatter, "operation Mantle SBOM project name is invalid"),
            Self::InvalidVerifyTargetKind => {
                write!(formatter, "operation Mantle verify target_kind must be store or binary")
            }
            Self::InvalidTrustedPubkey => {
                write!(formatter, "operation Mantle trusted_pubkeys must be bounded 64-hex Ed25519 keys")
            }
            Self::InvalidDoctorProfile => {
                write!(formatter, "operation Mantle doctor profile must be build or self-build")
            }
            Self::InvalidSearchLimit => write!(formatter, "operation Mantle search limit must be within 1..=200"),
            Self::StorePathOutsideAdmittedRoots => {
                write!(formatter, "operation Mantle store or state path is outside admitted roots")
            }
            Self::StateDirUninitialized => {
                write!(formatter, "operation Mantle read-only store verify requires an existing initialized state_dir")
            }
            Self::PlanAdmissionViolation => {
                write!(formatter, "operation Mantle invocation plan violates the canonical workspace profile")
            }
            Self::MutationAuthorityRequired => {
                write!(formatter, "operation Mantle build requires explicit local mutation authority")
            }
            Self::ExecutableNotFound => write!(formatter, "operation Mantle executable was not found"),
            Self::ExecutableNotValid => {
                write!(formatter, "operation Mantle executable is not a regular executable file")
            }
            Self::NonZeroExit(Some(code)) => write!(formatter, "operation Mantle exited with nonzero status {code}"),
            Self::NonZeroExit(None) => write!(formatter, "operation Mantle exited without a status code"),
            Self::MalformedJsonOutput => write!(formatter, "operation Mantle output is malformed JSON"),
            Self::InvalidOutputShape => write!(formatter, "operation Mantle output does not match expected schema"),
            Self::EvalOutputTooLarge => {
                write!(formatter, "operation Mantle eval output exceeds the bounded payload limit")
            }
            Self::ProhibitedOutputField => {
                write!(formatter, "operation Mantle output contains prohibited secret or overclaim fields")
            }
            Self::OutputContractViolation => {
                write!(formatter, "operation Mantle output violates its declared contract")
            }
        }
    }
}

impl std::error::Error for MantleError {}

/// Exhaustive set of admitted `mantle.workspace` methods in canonical order.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize
)]
#[serde(rename_all = "snake_case")]
pub enum MantleMethod {
    Build,
    Doctor,
    Eval,
    Sbom,
    Search,
    Verify,
}

impl MantleMethod {
    pub const ALL: [Self; 6] = [
        Self::Build,
        Self::Doctor,
        Self::Eval,
        Self::Sbom,
        Self::Search,
        Self::Verify,
    ];

    pub fn parse(raw: &str) -> Result<Self, MantleError> {
        match raw {
            "build" => Ok(Self::Build),
            "doctor" => Ok(Self::Doctor),
            "eval" => Ok(Self::Eval),
            "sbom" => Ok(Self::Sbom),
            "search" => Ok(Self::Search),
            "verify" => Ok(Self::Verify),
            _ => Err(MantleError::UnsupportedMethod),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Doctor => "doctor",
            Self::Eval => "eval",
            Self::Sbom => "sbom",
            Self::Search => "search",
            Self::Verify => "verify",
        }
    }

    pub const fn side_effect(self) -> crate::operation::model::SideEffectClass {
        match self {
            Self::Eval | Self::Search | Self::Doctor | Self::Sbom | Self::Verify => {
                crate::operation::model::SideEffectClass::ReadOnly
            }
            Self::Build => crate::operation::model::SideEffectClass::Mutation,
        }
    }

    pub const fn is_mutating(self) -> bool {
        matches!(self, Self::Build)
    }

    pub const fn required_capabilities(self) -> &'static [crate::operation::model::CapabilityClass] {
        match self {
            Self::Build | Self::Doctor | Self::Eval | Self::Sbom | Self::Search | Self::Verify => {
                &[crate::operation::model::CapabilityClass::ProcessRead]
            }
        }
    }
}

/// Supported deterministic SBOM formats emitted by `mantle sbom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SbomFormat {
    CycloneDx,
    Spdx,
}

impl SbomFormat {
    pub fn parse(raw: &str) -> Result<Self, MantleError> {
        match raw {
            "cyclonedx" => Ok(Self::CycloneDx),
            "spdx" => Ok(Self::Spdx),
            _ => Err(MantleError::InvalidSbomFormat),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CycloneDx => "cyclonedx",
            Self::Spdx => "spdx",
        }
    }
}

/// Explicit discriminator so `mantle store verify` and `mantle verify` can never be confused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyTargetKind {
    Store,
    Binary,
}

impl VerifyTargetKind {
    pub fn parse(raw: &str) -> Result<Self, MantleError> {
        match raw {
            "store" => Ok(Self::Store),
            "binary" => Ok(Self::Binary),
            _ => Err(MantleError::InvalidVerifyTargetKind),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Binary => "binary",
        }
    }
}

/// Supported read-only preflight profiles for `mantle doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DoctorProfile {
    Build,
    SelfBuild,
}

impl DoctorProfile {
    pub fn parse(raw: &str) -> Result<Self, MantleError> {
        match raw {
            "build" => Ok(Self::Build),
            "self-build" => Ok(Self::SelfBuild),
            _ => Err(MantleError::InvalidDoctorProfile),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::SelfBuild => "self-build",
        }
    }
}
