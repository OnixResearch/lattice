//! Typed Aspen-Iroh remote execution specification (`lattice.aspen-iroh-executor-spec.v1`).
//!
//! Pure `#![no_std]` + `alloc` contract with fail-closed validation and deterministic
//! length-framed BLAKE3 plan digests.

use alloc::string::String;
use core::fmt;

use crate::model::Identity;

/// Canonical schema identifier for Aspen-Iroh remote execution specifications.
pub const ASPEN_IROH_EXECUTOR_SCHEMA: &str = "lattice.aspen-iroh-executor-spec.v1";
/// Domain separator for deterministic BLAKE3 plan digests.
const ASPEN_IROH_PLAN_DIGEST_DOMAIN: &str = "lattice.aspen-iroh-executor-spec.plan-digest.v1";
/// Minimum admitted RAM allocation in MiB.
pub const MIN_ASPEN_IROH_RAM_MIB: u64 = 64;
/// Maximum admitted RAM allocation in MiB (1 TiB).
pub const MAX_ASPEN_IROH_RAM_MIB: u64 = 1_048_576;
/// Minimum admitted TTL in seconds.
pub const MIN_ASPEN_IROH_TTL_SECS: u64 = 1;
/// Maximum admitted TTL in seconds (24 hours).
pub const MAX_ASPEN_IROH_TTL_SECS: u64 = 86_400;
/// Maximum byte length for string fields (`target_host`, `compute_view`, `workspace_cas_root`).
pub const MAX_ASPEN_IROH_FIELD_BYTES: usize = 256;
/// Expected hex digest length for 32-byte BLAKE3 / Iroh EndpointId values.
const HEX_64_LEN: usize = 64;

/// Typed remote execution specification for dispatching Lattice work to an Aspen-Iroh peer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AspenIrohExecutorSpec {
    pub target_host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_peer: Option<String>,
    pub compute_view: String,
    pub ram_mib: u64,
    pub ttl_secs: u64,
    pub workspace_cas_root: String,
    pub fallback_local: bool,
}

/// Fail-closed validation error for [`AspenIrohExecutorSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AspenIrohSpecError {
    EmptyField {
        field: &'static str,
    },
    FieldTooLong {
        field: &'static str,
        len: usize,
        max: usize,
    },
    ForbiddenHomePath {
        field: &'static str,
    },
    ForbiddenShellMetacharacter {
        field: &'static str,
        ch: char,
    },
    PathTraversal {
        field: &'static str,
    },
    InvalidIrohPeer,
    RamOutOfBounds {
        ram_mib: u64,
        min: u64,
        max: u64,
    },
    TtlOutOfBounds {
        ttl_secs: u64,
        min: u64,
        max: u64,
    },
}

impl fmt::Display for AspenIrohSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField { field } => write!(f, "field `{field}` must not be empty"),
            Self::FieldTooLong { field, len, max } => {
                write!(f, "field `{field}` length {len} exceeds maximum {max} bytes")
            }
            Self::ForbiddenHomePath { field } => {
                write!(f, "field `{field}` must not reference a `/home/` or `~/` user path")
            }
            Self::ForbiddenShellMetacharacter { field, ch } => {
                write!(f, "field `{field}` contains forbidden shell metacharacter `{}`", ch.escape_debug())
            }
            Self::PathTraversal { field } => {
                write!(f, "field `{field}` must not contain `..` path traversal segments")
            }
            Self::InvalidIrohPeer => {
                write!(f, "field `iroh_peer` must be a 64-character lowercase hex BLAKE3/EndpointId")
            }
            Self::RamOutOfBounds { ram_mib, min, max } => {
                write!(f, "field `ram_mib` ({ram_mib}) must be within {min}..={max}")
            }
            Self::TtlOutOfBounds { ttl_secs, min, max } => {
                write!(f, "field `ttl_secs` ({ttl_secs}) must be within {min}..={max}")
            }
        }
    }
}

impl core::error::Error for AspenIrohSpecError {}

impl AspenIrohExecutorSpec {
    /// Validate this specification fail-closed.
    pub fn validate(&self) -> Result<(), AspenIrohSpecError> {
        validate_aspen_iroh_spec(self)
    }

    /// Compute the deterministic BLAKE3 plan identity (`b3:<64 hex>`) after fail-closed validation.
    pub fn plan_digest(&self) -> Result<Identity, AspenIrohSpecError> {
        aspen_iroh_plan_digest(self)
    }

    /// Compute the deterministic 64-character lowercase hex BLAKE3 plan digest after validation.
    pub fn plan_digest_hex(&self) -> Result<String, AspenIrohSpecError> {
        self.validate()?;
        Ok(String::from(hash_spec(self).to_hex().as_str()))
    }
}

/// Validate an [`AspenIrohExecutorSpec`] fail-closed.
pub fn validate_aspen_iroh_spec(spec: &AspenIrohExecutorSpec) -> Result<(), AspenIrohSpecError> {
    validate_clean_field("target_host", &spec.target_host)?;
    validate_clean_field("compute_view", &spec.compute_view)?;
    validate_clean_field("workspace_cas_root", &spec.workspace_cas_root)?;
    if has_path_traversal(&spec.workspace_cas_root) {
        return Err(AspenIrohSpecError::PathTraversal {
            field: "workspace_cas_root",
        });
    }
    if let Some(peer) = spec.iroh_peer.as_deref()
        && !is_lower_hex_64(peer)
    {
        return Err(AspenIrohSpecError::InvalidIrohPeer);
    }
    if !(MIN_ASPEN_IROH_RAM_MIB..=MAX_ASPEN_IROH_RAM_MIB).contains(&spec.ram_mib) {
        return Err(AspenIrohSpecError::RamOutOfBounds {
            ram_mib: spec.ram_mib,
            min: MIN_ASPEN_IROH_RAM_MIB,
            max: MAX_ASPEN_IROH_RAM_MIB,
        });
    }
    if !(MIN_ASPEN_IROH_TTL_SECS..=MAX_ASPEN_IROH_TTL_SECS).contains(&spec.ttl_secs) {
        return Err(AspenIrohSpecError::TtlOutOfBounds {
            ttl_secs: spec.ttl_secs,
            min: MIN_ASPEN_IROH_TTL_SECS,
            max: MAX_ASPEN_IROH_TTL_SECS,
        });
    }
    Ok(())
}

/// Compute the deterministic length-framed BLAKE3 plan identity (`b3:<64 hex>`) for a valid spec.
pub fn aspen_iroh_plan_digest(spec: &AspenIrohExecutorSpec) -> Result<Identity, AspenIrohSpecError> {
    validate_aspen_iroh_spec(spec)?;
    Ok(Identity::from_digest(hash_spec(spec)))
}

fn hash_spec(spec: &AspenIrohExecutorSpec) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", ASPEN_IROH_PLAN_DIGEST_DOMAIN.as_bytes());
    update_framed(&mut hasher, b"schema", ASPEN_IROH_EXECUTOR_SCHEMA.as_bytes());
    update_framed(&mut hasher, b"target_host", spec.target_host.as_bytes());
    match spec.iroh_peer.as_deref() {
        Some(peer) => {
            update_framed(&mut hasher, b"iroh_peer_present", &[1]);
            update_framed(&mut hasher, b"iroh_peer", peer.as_bytes());
        }
        None => {
            update_framed(&mut hasher, b"iroh_peer_present", &[0]);
        }
    }
    update_framed(&mut hasher, b"compute_view", spec.compute_view.as_bytes());
    update_framed(&mut hasher, b"ram_mib", &spec.ram_mib.to_le_bytes());
    update_framed(&mut hasher, b"ttl_secs", &spec.ttl_secs.to_le_bytes());
    update_framed(&mut hasher, b"workspace_cas_root", spec.workspace_cas_root.as_bytes());
    update_framed(&mut hasher, b"fallback_local", &[u8::from(spec.fallback_local)]);
    hasher.finalize()
}

fn update_framed(hasher: &mut blake3::Hasher, label: &[u8], value: &[u8]) {
    let label_len = u64::try_from(label.len()).unwrap_or(u64::MAX);
    hasher.update(&label_len.to_le_bytes());
    hasher.update(label);
    let value_len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&value_len.to_le_bytes());
    hasher.update(value);
}

fn validate_clean_field(field: &'static str, value: &str) -> Result<(), AspenIrohSpecError> {
    if value.is_empty() {
        return Err(AspenIrohSpecError::EmptyField { field });
    }
    if value.len() > MAX_ASPEN_IROH_FIELD_BYTES {
        return Err(AspenIrohSpecError::FieldTooLong {
            field,
            len: value.len(),
            max: MAX_ASPEN_IROH_FIELD_BYTES,
        });
    }
    if contains_home_path(value) {
        return Err(AspenIrohSpecError::ForbiddenHomePath { field });
    }
    if let Some(ch) = value.chars().find(|ch| is_shell_metacharacter(*ch)) {
        return Err(AspenIrohSpecError::ForbiddenShellMetacharacter { field, ch });
    }
    Ok(())
}

fn contains_home_path(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    lowered.contains("/home/") || lowered == "/home" || lowered.starts_with("~/") || lowered == "~"
}

fn has_path_traversal(value: &str) -> bool {
    value.split('/').any(|segment| segment == "..")
}

fn is_shell_metacharacter(ch: char) -> bool {
    ch.is_control()
        || ch.is_whitespace()
        || matches!(
            ch,
            ';' | '&'
                | '|'
                | '$'
                | '`'
                | '('
                | ')'
                | '{'
                | '}'
                | '<'
                | '>'
                | '\\'
                | '\''
                | '"'
                | '*'
                | '?'
                | '!'
                | '#'
                | '~'
        )
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == HEX_64_LEN && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
