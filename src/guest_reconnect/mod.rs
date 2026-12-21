//! Live epoch-fenced guest reconnect client and server transport
//! (`lattice.guest-reconnect.v1`) over bounded Unix domain or loopback TCP
//! sockets.

pub mod client;
pub mod protocol;
pub mod server;

/// Pure epoch-scoped reconnect state machine re-exported from `lattice-core`.
pub mod core {
    pub use lattice_core::guest_reconnect::*;
}

pub use client::GuestReconnectPort;
pub use client::LatticeGuestReconnectPort;
pub use protocol::ConfirmHandoffParams;
pub use protocol::ReconnectCommand;
pub use protocol::ReconnectReply;
pub use protocol::ReconnectTransportError;
pub use protocol::RegisterSessionParams;
pub use protocol::WireRefusal;
pub use server::GuestReconnectCoordinator;
pub use server::GuestReconnectServer;
pub use server::GuestReconnectServerHandle;

/// Default socket I/O timeout in milliseconds.
pub const DEFAULT_IO_TIMEOUT_MS: u64 = 5_000;
/// Maximum socket I/O timeout in milliseconds.
pub const MAX_IO_TIMEOUT_MS: u64 = 60_000;
/// Maximum frame size in bytes on live guest reconnect sockets.
pub const MAX_FRAME_BYTES: u32 = lattice_core::guest_reconnect::MAX_RECONNECT_FRAME_BYTES;

/// Transport endpoint for a live guest reconnect client/server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectEndpoint {
    #[cfg(unix)]
    UnixSocket(std::path::PathBuf),
    LoopbackTcp(std::net::SocketAddr),
}

/// Validated configuration for [`LatticeGuestReconnectPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPortConfig {
    pub endpoint: ReconnectEndpoint,
    pub io_timeout_ms: u64,
    pub max_frame_bytes: u32,
}

impl ReconnectPortConfig {
    /// Construct a validated guest reconnect port configuration.
    pub fn new(
        endpoint: ReconnectEndpoint,
        io_timeout_ms: u64,
        max_frame_bytes: u32,
    ) -> Result<Self, ReconnectTransportError> {
        let config = Self {
            endpoint,
            io_timeout_ms,
            max_frame_bytes,
        };
        config.validate()?;
        Ok(config)
    }

    /// Re-validate all timeout, frame ceiling, and endpoint invariants fail-closed.
    pub fn validate(&self) -> Result<(), ReconnectTransportError> {
        if !(1..=MAX_IO_TIMEOUT_MS).contains(&self.io_timeout_ms) {
            return Err(ReconnectTransportError::InvalidConfig("guest reconnect io_timeout_ms out of bounds".into()));
        }
        if self.max_frame_bytes == 0 || self.max_frame_bytes > MAX_FRAME_BYTES {
            return Err(ReconnectTransportError::InvalidConfig("guest reconnect max_frame_bytes out of bounds".into()));
        }
        validate_endpoint(&self.endpoint)
    }

    /// Construct a configuration with standard 5s timeout and 64 KiB frame ceiling.
    pub fn with_defaults(endpoint: ReconnectEndpoint) -> Result<Self, ReconnectTransportError> {
        Self::new(endpoint, DEFAULT_IO_TIMEOUT_MS, MAX_FRAME_BYTES)
    }
}

pub(crate) fn validate_endpoint(endpoint: &ReconnectEndpoint) -> Result<(), ReconnectTransportError> {
    match endpoint {
        #[cfg(unix)]
        ReconnectEndpoint::UnixSocket(path) => reject_symlink_path(path),
        ReconnectEndpoint::LoopbackTcp(addr) => {
            if !addr.ip().is_loopback() {
                return Err(ReconnectTransportError::InvalidConfig(
                    "guest reconnect TCP endpoint must be loopback".into(),
                ));
            }
            Ok(())
        }
    }
}

pub(crate) fn reject_symlink_path(path: &std::path::Path) -> Result<(), ReconnectTransportError> {
    if path.as_os_str().is_empty() {
        return Err(ReconnectTransportError::InvalidConfig("guest reconnect socket path must not be empty".into()));
    }
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if let Ok(meta) = std::fs::symlink_metadata(ancestor)
            && meta.file_type().is_symlink()
        {
            return Err(ReconnectTransportError::SymlinkRefused(
                "guest reconnect socket path or ancestor symlink refused".into(),
            ));
        }
    }
    Ok(())
}
