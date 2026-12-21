//! Framed wire protocol DTOs for live `lattice.guest-reconnect.v1` client and
//! server exchanges.

use lattice_core::guest_reconnect as core_reconnect;

/// Parameters for admitting an initial guest session at `epoch = 1`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterSessionParams {
    pub session_id: String,
    pub attempt_id: String,
    pub guest_id: String,
    pub host_label: String,
    pub placement_fence: u64,
}

/// Parameters for confirming destination host handoff after migration pause.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmHandoffParams {
    pub session_id: String,
    pub confirmed_host: String,
    pub confirmed_epoch: u64,
    pub confirmed_fence: u64,
    pub handoff_token: String,
}

/// Framed request command sent by [`super::LatticeGuestReconnectPort`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReconnectCommand {
    RegisterSession {
        schema: String,
        params: RegisterSessionParams,
    },
    StreamFrame {
        schema: String,
        session_id: String,
        message: core_reconnect::StreamMessage,
    },
    BeginHandoff {
        schema: String,
        request: core_reconnect::ReconnectRequest,
        handoff_token: String,
    },
    ConfirmHandoff {
        schema: String,
        params: ConfirmHandoffParams,
    },
    ObserveSession {
        schema: String,
        session_id: String,
    },
    MarkUncertain {
        schema: String,
        session_id: String,
        cause: String,
    },
}

/// Owned wire-safe representation of [`core_reconnect::ReconnectRefusal`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireRefusal {
    InvalidToken { field: String },
    InvalidDigest { field: String },
    IdentityMismatch { field: String },
    StaleEpoch { expected: u64, got: u64 },
    StalePlacementFence { current: u64, got: u64 },
    PhaseNotActive {},
    PhaseNotReconnecting {},
    HostMismatch { active_host: String, frame_host: String },
    HandoffTokenMismatch {},
    ReplayDetected {},
    StreamBufferFull {},
    UnknownSession {},
    SchemaMismatch {},
    InvalidPayload {},
    NonMonotonicSequence { last: u64, got: u64 },
    CapacityExceeded {},
}

impl WireRefusal {
    /// Convert a pure core refusal into an owned wire refusal.
    #[must_use]
    pub fn from_core(refusal: &core_reconnect::ReconnectRefusal) -> Self {
        match refusal {
            core_reconnect::ReconnectRefusal::InvalidToken(field) => Self::InvalidToken {
                field: (*field).to_owned(),
            },
            core_reconnect::ReconnectRefusal::InvalidDigest(field) => Self::InvalidDigest {
                field: (*field).to_owned(),
            },
            core_reconnect::ReconnectRefusal::IdentityMismatch(field) => Self::IdentityMismatch {
                field: (*field).to_owned(),
            },
            core_reconnect::ReconnectRefusal::StaleEpoch { expected, got } => Self::StaleEpoch {
                expected: *expected,
                got: *got,
            },
            core_reconnect::ReconnectRefusal::StalePlacementFence { current, got } => Self::StalePlacementFence {
                current: *current,
                got: *got,
            },
            core_reconnect::ReconnectRefusal::PhaseNotActive => Self::PhaseNotActive {},
            core_reconnect::ReconnectRefusal::PhaseNotReconnecting => Self::PhaseNotReconnecting {},
            core_reconnect::ReconnectRefusal::HostMismatch {
                active_host,
                frame_host,
            } => Self::HostMismatch {
                active_host: active_host.clone(),
                frame_host: frame_host.clone(),
            },
            core_reconnect::ReconnectRefusal::HandoffTokenMismatch => Self::HandoffTokenMismatch {},
            core_reconnect::ReconnectRefusal::ReplayDetected => Self::ReplayDetected {},
            core_reconnect::ReconnectRefusal::StreamBufferFull => Self::StreamBufferFull {},
            core_reconnect::ReconnectRefusal::UnknownSession => Self::UnknownSession {},
            core_reconnect::ReconnectRefusal::SchemaMismatch => Self::SchemaMismatch {},
            core_reconnect::ReconnectRefusal::InvalidPayload => Self::InvalidPayload {},
            core_reconnect::ReconnectRefusal::NonMonotonicSequence { last, got } => {
                Self::NonMonotonicSequence { last: *last, got: *got }
            }
        }
    }
}

/// Framed reply returned by [`super::GuestReconnectServer`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReconnectReply {
    Registered {
        binding: Box<core_reconnect::GuestSessionBinding>,
    },
    Delivered {
        sequence: u64,
        active_epoch: u64,
    },
    Buffered {
        sequence: u64,
        buffered_count: u64,
    },
    HandoffPending {
        binding: Box<core_reconnect::GuestSessionBinding>,
    },
    Resumed {
        binding: Box<core_reconnect::GuestSessionBinding>,
        flushed_messages: Vec<core_reconnect::StreamMessage>,
    },
    Observed {
        binding: Box<core_reconnect::GuestSessionBinding>,
        buffered_count: u64,
    },
    MarkedUncertain {
        binding: Box<core_reconnect::GuestSessionBinding>,
    },
    Refused {
        refusal: WireRefusal,
    },
}

/// Transport-level failure on a guest reconnect exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectTransportError {
    InvalidConfig(String),
    SymlinkRefused(String),
    ConnectFailed(String),
    Timeout(String),
    FrameTooLarge,
    MalformedFrame(String),
    IoFailed(String),
    UnexpectedReply,
}

/// Decode one bounded [`ReconnectCommand`] frame with zero panics.
pub fn decode_command(bytes: &[u8], max_frame_bytes: u32) -> Result<ReconnectCommand, ReconnectTransportError> {
    let is_bounded = u32::try_from(bytes.len()).is_ok_and(|length_bytes| length_bytes <= max_frame_bytes);
    if !is_bounded {
        return Err(ReconnectTransportError::FrameTooLarge);
    }
    serde_json::from_slice(bytes)
        .map_err(|_| ReconnectTransportError::MalformedFrame("invalid reconnect command".into()))
}

/// Decode one bounded [`ReconnectReply`] frame with zero panics.
pub fn decode_reply(bytes: &[u8], max_frame_bytes: u32) -> Result<ReconnectReply, ReconnectTransportError> {
    let is_bounded = u32::try_from(bytes.len()).is_ok_and(|length_bytes| length_bytes <= max_frame_bytes);
    if !is_bounded {
        return Err(ReconnectTransportError::FrameTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| ReconnectTransportError::MalformedFrame("invalid reconnect reply".into()))
}
