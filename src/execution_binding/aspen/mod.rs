//! Live fail-closed Aspen compute allocation port and server over
//! `molten.compute.reservation.v1` and `molten.compute.offer.v1`.
//!
//! Supports Unix domain sockets (with symlink refusal), loopback TCP sockets,
//! and read-only bounded Aspen store files with strict frame/file byte bounds
//! and zero silent fallback to mock or unavailable stubs.

pub mod client;
pub mod server;

pub use client::AspenComputeAllocationPort;
pub use server::AspenComputeServer;
pub use server::AspenHostOffer;
pub use server::AspenLedger;
pub use server::AspenPoolCapacity;
pub use server::AspenServerHandle;

/// Default socket I/O timeout in milliseconds.
pub const DEFAULT_IO_TIMEOUT_MS: u64 = 5_000;
/// Maximum permitted socket I/O timeout in milliseconds.
pub const MAX_IO_TIMEOUT_MS: u64 = 60_000;
/// Hard ceiling for Aspen frame size in bytes.
pub const MAX_FRAME_BYTES: u32 = lattice_core::execution_binding::lifecycle::MAX_LIFECYCLE_FRAME_BYTES;

/// Transport endpoint for a live Aspen compute allocation port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AspenEndpoint {
    #[cfg(unix)]
    UnixSocket(std::path::PathBuf),
    LoopbackTcp(std::net::SocketAddr),
    StoreFile(std::path::PathBuf),
}

/// Validated configuration for [`AspenComputeAllocationPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspenPortConfig {
    pub endpoint: AspenEndpoint,
    pub io_timeout_ms: u64,
    pub max_frame_bytes: u32,
}

impl AspenPortConfig {
    /// Construct a configuration with explicit timeout and frame limits.
    pub fn new(
        endpoint: AspenEndpoint,
        io_timeout_ms: u64,
        max_frame_bytes: u32,
    ) -> Result<Self, super::ComputePortIssue> {
        let config = Self {
            endpoint,
            io_timeout_ms,
            max_frame_bytes,
        };
        config.validate()?;
        Ok(config)
    }

    /// Re-validate all config bounds and endpoint safety invariants fail-closed.
    pub fn validate(&self) -> Result<(), super::ComputePortIssue> {
        if !(1..=MAX_IO_TIMEOUT_MS).contains(&self.io_timeout_ms) {
            return Err(super::ComputePortIssue::new(
                super::PortIssueKind::Transport,
                "aspen io_timeout_ms out of bounds",
            ));
        }
        if self.max_frame_bytes == 0 || self.max_frame_bytes > MAX_FRAME_BYTES {
            return Err(super::ComputePortIssue::new(
                super::PortIssueKind::Transport,
                "aspen max_frame_bytes out of bounds",
            ));
        }
        validate_endpoint(&self.endpoint)
    }

    /// Construct a configuration with standard 5s timeout and 64 KiB frame ceiling.
    pub fn with_defaults(endpoint: AspenEndpoint) -> Result<Self, super::ComputePortIssue> {
        Self::new(endpoint, DEFAULT_IO_TIMEOUT_MS, MAX_FRAME_BYTES)
    }
}

/// Reply for a compute allocation lifecycle mutation (`reserve`, `renew`, `release`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocationLifecycleReply {
    Active(Box<lattice_core::execution_binding::model::ComputeAllocationObservation>),
    Released(Box<lattice_core::execution_binding::model::ComputeAllocationObservation>),
    Rejected {
        reason: lattice_core::execution_binding::lifecycle::MutationRejection,
        detail: String,
    },
    Unavailable {
        reason: super::PortUnavailableReason,
    },
}

/// Validate endpoint safety invariants fail-closed (symlink refusal & loopback-only TCP).
pub(crate) fn validate_endpoint(endpoint: &AspenEndpoint) -> Result<(), super::ComputePortIssue> {
    match endpoint {
        #[cfg(unix)]
        AspenEndpoint::UnixSocket(path) => reject_symlink_path(path),
        AspenEndpoint::LoopbackTcp(addr) => {
            if !addr.ip().is_loopback() {
                return Err(super::ComputePortIssue::new(
                    super::PortIssueKind::Transport,
                    "aspen TCP endpoint must be loopback",
                ));
            }
            Ok(())
        }
        AspenEndpoint::StoreFile(path) => reject_symlink_path(path),
    }
}

/// Refuse symbolic links at `path` or any ancestor directory.
pub(crate) fn reject_symlink_path(path: &std::path::Path) -> Result<(), super::ComputePortIssue> {
    if path.as_os_str().is_empty() {
        return Err(super::ComputePortIssue::new(super::PortIssueKind::Transport, "aspen path must not be empty"));
    }
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(ancestor)
            && meta.file_type().is_symlink()
        {
            return Err(super::ComputePortIssue::new(
                super::PortIssueKind::Transport,
                "aspen symlink path or ancestor refused",
            ));
        }
    }
    Ok(())
}

/// Read at most `max_bytes` from a regular non-symlink file using `O_NOFOLLOW` on Unix.
pub(crate) fn read_bounded_regular_file(
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<Vec<u8>, super::ComputePortIssue> {
    reject_symlink_path(path)?;
    let file = open_regular_no_follow(path)?;
    let meta = file.metadata().map_err(|_| {
        super::ComputePortIssue::new(super::PortIssueKind::Transport, "aspen store file metadata failed")
    })?;
    if !meta.file_type().is_file() {
        return Err(super::ComputePortIssue::new(
            super::PortIssueKind::Transport,
            "aspen store path is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    let limit = max_bytes.saturating_add(1);
    std::io::Read::read_to_end(&mut std::io::Read::take(file, limit), &mut bytes)
        .map_err(|_| super::ComputePortIssue::new(super::PortIssueKind::Transport, "aspen store file read failed"))?;
    let is_bounded = u64::try_from(bytes.len()).is_ok_and(|length_bytes| length_bytes <= max_bytes);
    if !is_bounded {
        return Err(super::ComputePortIssue::new(
            super::PortIssueKind::MalformedReply,
            "aspen store file exceeds observation byte ceiling",
        ));
    }
    debug_assert!(u64::try_from(bytes.len()).is_ok_and(|length_bytes| length_bytes <= max_bytes));
    Ok(bytes)
}

#[cfg(unix)]
fn open_regular_no_follow(path: &std::path::Path) -> Result<std::fs::File, super::ComputePortIssue> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options
        .open(path)
        .map_err(|_| super::ComputePortIssue::new(super::PortIssueKind::Transport, "aspen store file open failed"))
}

#[cfg(not(unix))]
fn open_regular_no_follow(path: &std::path::Path) -> Result<std::fs::File, super::ComputePortIssue> {
    std::fs::File::open(path)
        .map_err(|_| super::ComputePortIssue::new(super::PortIssueKind::Transport, "aspen store file open failed"))
}
