//! Pure epoch-scoped reconnect state machine for restored Cloud Hypervisor
//! guest sessions (`lattice.guest-reconnect.v1`).
//!
//! Enforces strict monotonic `(epoch, placement_fence)` progression,
//! two-phase reconnect journaling, fail-closed lost-reply uncertainty, and
//! source-frame fencing so a retired source host can never inject frames after
//! a restored guest reconnects on the destination host.

use serde::Deserialize;
use serde::Serialize;

/// Canonical schema identifier for Lattice guest reconnect receipts.
pub const GUEST_RECONNECT_SCHEMA: &str = "lattice.guest-reconnect.v1";
/// Domain separator for deterministic BLAKE3 migration handoff tokens.
pub const HANDOFF_TOKEN_DOMAIN: &str = "lattice.guest-reconnect.handoff.v1";
/// Maximum bytes for bounded identifier tokens (`session_id`, `attempt_id`, `guest_id`, `host`).
pub const MAX_RECONNECT_TOKEN_BYTES: usize = 256;
/// Maximum bytes for diagnostic strings.
pub const MAX_DIAGNOSTIC_BYTES: usize = 512;
/// Maximum framed message size in bytes on live guest reconnect sockets.
pub const MAX_RECONNECT_FRAME_BYTES: u32 = 65_536;
/// Maximum buffered in-flight stream messages held while paused for migration.
pub const MAX_BUFFERED_STREAM_MESSAGES: usize = 256;
/// Maximum total serialized bytes of buffered in-flight stream messages so a
/// `Resumed` reply can never exceed `MAX_RECONNECT_FRAME_BYTES`.
pub const MAX_BUFFERED_STREAM_TOTAL_BYTES: usize = 32_768;
/// Maximum payload bytes per tool/workflow stream message.
pub const MAX_STREAM_PAYLOAD_BYTES: usize = 16_384;
/// Maximum consumed handoff tokens retained in the anti-replay FIFO ring per session.
pub const MAX_CONSUMED_HANDOFF_TOKENS: usize = 256;

/// Lifecycle phase of an epoch-scoped guest session binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum ReconnectPhase {
    Active,
    Reconnecting {
        target_host: String,
        target_epoch: u64,
        target_fence: u64,
        checkpoint_digest: String,
    },
    Uncertain {
        target_host: String,
        target_epoch: u64,
        target_fence: u64,
        cause: String,
    },
}

/// Authoritative Lattice-owned binding for one movable guest session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestSessionBinding {
    pub schema: String,
    pub session_id: String,
    pub attempt_id: String,
    pub guest_id: String,
    pub host_label: String,
    pub epoch: u64,
    pub placement_fence: u64,
    pub checkpoint_digest: Option<String>,
    pub phase: ReconnectPhase,
    pub epoch_receipt: String,
}

/// Request to reconnect a restored guest session on a destination host under a
/// strictly newer epoch and Aspen placement fence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectRequest {
    pub session_id: String,
    pub attempt_id: String,
    pub guest_id: String,
    pub destination_host: String,
    pub target_epoch: u64,
    pub placement_fence: u64,
    pub checkpoint_digest: String,
}

/// Explicit typed refusal for any invalid, stale, or unsafe reconnect/frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectRefusal {
    InvalidToken(&'static str),
    InvalidDigest(&'static str),
    IdentityMismatch(&'static str),
    StaleEpoch { expected: u64, got: u64 },
    StalePlacementFence { current: u64, got: u64 },
    PhaseNotActive,
    PhaseNotReconnecting,
    HostMismatch { active_host: String, frame_host: String },
    HandoffTokenMismatch,
    ReplayDetected,
    StreamBufferFull,
    UnknownSession,
    SchemaMismatch,
    InvalidPayload,
    NonMonotonicSequence { last: u64, got: u64 },
}

/// Admit the initial epoch (`epoch = 1`) for a newly started guest session.
///
/// # Errors
/// Returns [`ReconnectRefusal`] if any token is malformed or `placement_fence == 0`.
pub fn admit_initial_binding(
    session_id: impl Into<String>,
    attempt_id: impl Into<String>,
    guest_id: impl Into<String>,
    host_label: impl Into<String>,
    placement_fence: u64,
) -> Result<GuestSessionBinding, ReconnectRefusal> {
    let session_id = session_id.into();
    let attempt_id = attempt_id.into();
    let guest_id = guest_id.into();
    let host_label = host_label.into();
    validate_token(&session_id, "session_id")?;
    validate_token(&attempt_id, "attempt_id")?;
    validate_token(&guest_id, "guest_id")?;
    validate_token(&host_label, "host_label")?;
    if placement_fence == 0 {
        return Err(ReconnectRefusal::StalePlacementFence { current: 0, got: 0 });
    }
    let receipt = compute_epoch_receipt(&session_id, &attempt_id, &guest_id, &host_label, 1, placement_fence, None);
    Ok(GuestSessionBinding {
        schema: GUEST_RECONNECT_SCHEMA.to_owned(),
        session_id,
        attempt_id,
        guest_id,
        host_label,
        epoch: 1,
        placement_fence,
        checkpoint_digest: None,
        phase: ReconnectPhase::Active,
        epoch_receipt: receipt,
    })
}

/// Record reconnect intent BEFORE any destination transport handshake fires.
///
/// # Errors
/// Fails closed on non-active phase, identity mismatch, non-contiguous epoch,
/// stale Aspen placement fence, or malformed checkpoint digest.
pub fn begin_reconnect(
    binding: &GuestSessionBinding,
    request: &ReconnectRequest,
) -> Result<GuestSessionBinding, ReconnectRefusal> {
    if binding.phase != ReconnectPhase::Active {
        return Err(ReconnectRefusal::PhaseNotActive);
    }
    validate_token(&request.destination_host, "destination_host")?;
    validate_blake3_digest(&request.checkpoint_digest, "checkpoint_digest")?;
    if request.session_id != binding.session_id {
        return Err(ReconnectRefusal::IdentityMismatch("session_id"));
    }
    if request.attempt_id != binding.attempt_id {
        return Err(ReconnectRefusal::IdentityMismatch("attempt_id"));
    }
    if request.guest_id != binding.guest_id {
        return Err(ReconnectRefusal::IdentityMismatch("guest_id"));
    }
    let Some(expected_epoch) = binding.epoch.checked_add(1) else {
        return Err(ReconnectRefusal::StaleEpoch {
            expected: u64::MAX,
            got: request.target_epoch,
        });
    };
    if request.target_epoch != expected_epoch {
        return Err(ReconnectRefusal::StaleEpoch {
            expected: expected_epoch,
            got: request.target_epoch,
        });
    }
    if request.placement_fence <= binding.placement_fence {
        return Err(ReconnectRefusal::StalePlacementFence {
            current: binding.placement_fence,
            got: request.placement_fence,
        });
    }
    let mut next = binding.clone();
    next.phase = ReconnectPhase::Reconnecting {
        target_host: request.destination_host.clone(),
        target_epoch: request.target_epoch,
        target_fence: request.placement_fence,
        checkpoint_digest: request.checkpoint_digest.clone(),
    };
    Ok(next)
}

/// Commit a confirmed destination handshake, advancing the active host, epoch,
/// Aspen fence, and deterministic BLAKE3 `epoch_receipt`.
///
/// # Errors
/// Fails closed if `binding` is not in `Reconnecting` or the confirmed
/// `(host, epoch, fence)` does not match the recorded intent.
pub fn confirm_reconnect(
    binding: &GuestSessionBinding,
    confirmed_host: &str,
    confirmed_epoch: u64,
    confirmed_fence: u64,
) -> Result<GuestSessionBinding, ReconnectRefusal> {
    let ReconnectPhase::Reconnecting {
        target_host,
        target_epoch,
        target_fence,
        checkpoint_digest,
    } = &binding.phase
    else {
        return Err(ReconnectRefusal::PhaseNotReconnecting);
    };
    if confirmed_host != target_host {
        return Err(ReconnectRefusal::HostMismatch {
            active_host: target_host.clone(),
            frame_host: confirmed_host.to_owned(),
        });
    }
    if confirmed_epoch != *target_epoch {
        return Err(ReconnectRefusal::StaleEpoch {
            expected: *target_epoch,
            got: confirmed_epoch,
        });
    }
    if confirmed_fence != *target_fence {
        return Err(ReconnectRefusal::StalePlacementFence {
            current: *target_fence,
            got: confirmed_fence,
        });
    }
    let receipt = compute_epoch_receipt(
        &binding.session_id,
        &binding.attempt_id,
        &binding.guest_id,
        target_host,
        *target_epoch,
        *target_fence,
        Some(checkpoint_digest.as_str()),
    );
    Ok(GuestSessionBinding {
        schema: binding.schema.clone(),
        session_id: binding.session_id.clone(),
        attempt_id: binding.attempt_id.clone(),
        guest_id: binding.guest_id.clone(),
        host_label: target_host.clone(),
        epoch: *target_epoch,
        placement_fence: *target_fence,
        checkpoint_digest: Some(checkpoint_digest.clone()),
        phase: ReconnectPhase::Active,
        epoch_receipt: receipt,
    })
}

/// Mark an in-flight reconnect as `Uncertain` when the transport reply is lost.
/// Blocks further automatic transitions until operator reconciliation.
///
/// # Errors
/// Fails closed if `binding` is not currently `Reconnecting`.
pub fn mark_reconnect_uncertain(
    binding: &GuestSessionBinding,
    cause: &str,
) -> Result<GuestSessionBinding, ReconnectRefusal> {
    let ReconnectPhase::Reconnecting {
        target_host,
        target_epoch,
        target_fence,
        ..
    } = &binding.phase
    else {
        return Err(ReconnectRefusal::PhaseNotReconnecting);
    };
    let bounded_cause: String = cause.chars().filter(|ch| !ch.is_control()).take(MAX_DIAGNOSTIC_BYTES).collect();
    let mut next = binding.clone();
    next.phase = ReconnectPhase::Uncertain {
        target_host: target_host.clone(),
        target_epoch: *target_epoch,
        target_fence: *target_fence,
        cause: bounded_cause,
    };
    Ok(next)
}

/// Gate an incoming guest stream frame or callback against the authoritative
/// `(epoch, host_label)` binding. Rejects any frame while reconnecting,
/// uncertain, from a retired epoch, or from an unretired source host.
///
/// # Errors
/// Returns [`ReconnectRefusal`] whenever the frame must be dropped/fenced.
pub fn fence_frame(binding: &GuestSessionBinding, frame_epoch: u64, frame_host: &str) -> Result<(), ReconnectRefusal> {
    if binding.phase != ReconnectPhase::Active {
        return Err(ReconnectRefusal::PhaseNotActive);
    }
    if frame_epoch != binding.epoch {
        return Err(ReconnectRefusal::StaleEpoch {
            expected: binding.epoch,
            got: frame_epoch,
        });
    }
    if frame_host != binding.host_label {
        return Err(ReconnectRefusal::HostMismatch {
            active_host: binding.host_label.clone(),
            frame_host: frame_host.to_owned(),
        });
    }
    Ok(())
}

fn validate_token(value: &str, field: &'static str) -> Result<(), ReconnectRefusal> {
    if value.is_empty() || value.len() > MAX_RECONNECT_TOKEN_BYTES || value.chars().any(char::is_control) {
        return Err(ReconnectRefusal::InvalidToken(field));
    }
    Ok(())
}

fn validate_blake3_digest(value: &str, field: &'static str) -> Result<(), ReconnectRefusal> {
    if !content_identity_core::is_prefixed_blake3(value, "blake3:") {
        return Err(ReconnectRefusal::InvalidDigest(field));
    }
    Ok(())
}

fn compute_epoch_receipt(
    session_id: &str,
    attempt_id: &str,
    guest_id: &str,
    host_label: &str,
    epoch: u64,
    placement_fence: u64,
    checkpoint_digest: Option<&str>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(GUEST_RECONNECT_SCHEMA.as_bytes());
    hasher.update(b"\0");
    hasher.update(session_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(attempt_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(guest_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(host_label.as_bytes());
    hasher.update(b"\0");
    hasher.update(&epoch.to_be_bytes());
    hasher.update(&placement_fence.to_be_bytes());
    if let Some(ckpt) = checkpoint_digest {
        hasher.update(b"\x1f");
        hasher.update(ckpt.as_bytes());
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

/// Deterministic BLAKE3 handoff token binding the authoritative previous epoch
/// receipt to the exact destination `(host, epoch, placement_fence, checkpoint)`.
#[must_use]
pub fn compute_handoff_token(binding: &GuestSessionBinding, request: &ReconnectRequest) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(HANDOFF_TOKEN_DOMAIN.as_bytes());
    hasher.update(b"\0");
    hasher.update(binding.epoch_receipt.as_bytes());
    hasher.update(b"\0");
    hasher.update(request.session_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(request.attempt_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(request.guest_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(request.destination_host.as_bytes());
    hasher.update(b"\0");
    hasher.update(&request.target_epoch.to_be_bytes());
    hasher.update(&request.placement_fence.to_be_bytes());
    hasher.update(b"\x1f");
    hasher.update(request.checkpoint_digest.as_bytes());
    format!("blake3:{}", hasher.finalize().to_hex())
}

/// Verify a presented BLAKE3 handoff token against the expected digest using
/// constant-time byte comparison.
///
/// # Errors
/// Fails closed on malformed digest shape or mismatched token bytes.
pub fn verify_handoff_token(
    binding: &GuestSessionBinding,
    request: &ReconnectRequest,
    presented_token: &str,
) -> Result<(), ReconnectRefusal> {
    validate_blake3_digest(presented_token, "handoff_token")?;
    let expected = compute_handoff_token(binding, request);
    if !constant_time_eq(expected.as_bytes(), presented_token.as_bytes()) {
        return Err(ReconnectRefusal::HandoffTokenMismatch);
    }
    debug_assert_eq!(expected, presented_token);
    Ok(())
}

/// One in-flight tool or workflow stream message bound to an epoch and host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamMessage {
    pub sequence: u64,
    pub stream_id: String,
    pub epoch: u64,
    pub host_label: String,
    pub payload: String,
}

/// Disposition of a submitted stream message under the session state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamDisposition {
    Delivered(StreamMessage),
    Buffered { buffered_count: u64 },
}

/// Stateful per-session reconnect coordinator with bounded in-flight stream
/// buffering and bounded FIFO-ring anti-replay handoff token tracking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestSessionState {
    binding: GuestSessionBinding,
    pending_handoff_token: Option<String>,
    last_stream_sequence: u64,
    paused_buffer: std::collections::VecDeque<StreamMessage>,
    paused_buffer_bytes: usize,
    consumed_handoff_tokens: std::collections::BTreeSet<String>,
    consumed_handoff_order: std::collections::VecDeque<String>,
}

impl GuestSessionState {
    /// Admit a new active guest session at `epoch = 1`.
    ///
    /// # Errors
    /// Returns [`ReconnectRefusal`] if tokens are malformed or `placement_fence == 0`.
    pub fn admit(
        session_id: impl Into<String>,
        attempt_id: impl Into<String>,
        guest_id: impl Into<String>,
        host_label: impl Into<String>,
        placement_fence: u64,
    ) -> Result<Self, ReconnectRefusal> {
        let binding = admit_initial_binding(session_id, attempt_id, guest_id, host_label, placement_fence)?;
        Ok(Self {
            binding,
            pending_handoff_token: None,
            last_stream_sequence: 0,
            paused_buffer: std::collections::VecDeque::new(),
            paused_buffer_bytes: 0,
            consumed_handoff_tokens: std::collections::BTreeSet::new(),
            consumed_handoff_order: std::collections::VecDeque::new(),
        })
    }

    /// Current authoritative session binding.
    #[must_use]
    pub const fn binding(&self) -> &GuestSessionBinding {
        &self.binding
    }

    /// Number of in-flight stream messages currently buffered during migration.
    #[must_use]
    pub fn buffered_count(&self) -> u64 {
        u64::try_from(self.paused_buffer.len()).unwrap_or(u64::MAX)
    }

    /// Total serialized bytes currently held in the paused migration buffer.
    #[must_use]
    pub fn buffered_bytes(&self) -> u64 {
        u64::try_from(self.paused_buffer_bytes).unwrap_or(u64::MAX)
    }

    /// Submit one tool/workflow stream message.
    ///
    /// - When `Active`, gates via [`fence_frame`] and delivers immediately.
    /// - When `Reconnecting`, pauses cleanly by buffering in-flight messages from the pre-migration
    ///   active epoch/host without dropping them, enforcing both count and serialized byte limits.
    /// - When `Uncertain`, fails closed.
    ///
    /// # Errors
    /// Fails closed on stale epoch, wrong host, non-monotonic sequence,
    /// oversized payload, or full migration buffer.
    pub fn submit_stream_message(&mut self, message: StreamMessage) -> Result<StreamDisposition, ReconnectRefusal> {
        validate_token(&message.stream_id, "stream_id")?;
        validate_token(&message.host_label, "host_label")?;
        if message.payload.len() > MAX_STREAM_PAYLOAD_BYTES {
            return Err(ReconnectRefusal::InvalidPayload);
        }
        if message.sequence == 0 || message.sequence <= self.last_stream_sequence {
            return Err(ReconnectRefusal::NonMonotonicSequence {
                last: self.last_stream_sequence,
                got: message.sequence,
            });
        }
        match &self.binding.phase {
            ReconnectPhase::Active => {
                fence_frame(&self.binding, message.epoch, &message.host_label)?;
                self.last_stream_sequence = message.sequence;
                debug_assert_eq!(self.binding.epoch, message.epoch);
                Ok(StreamDisposition::Delivered(message))
            }
            ReconnectPhase::Reconnecting { .. } => {
                if message.epoch != self.binding.epoch {
                    return Err(ReconnectRefusal::StaleEpoch {
                        expected: self.binding.epoch,
                        got: message.epoch,
                    });
                }
                if message.host_label != self.binding.host_label {
                    return Err(ReconnectRefusal::HostMismatch {
                        active_host: self.binding.host_label.clone(),
                        frame_host: message.host_label,
                    });
                }
                let encoded_bytes = serialized_message_bytes(&message)?;
                let Some(next_total_bytes) = self.paused_buffer_bytes.checked_add(encoded_bytes) else {
                    return Err(ReconnectRefusal::StreamBufferFull);
                };
                if self.paused_buffer.len() >= MAX_BUFFERED_STREAM_MESSAGES
                    || next_total_bytes > MAX_BUFFERED_STREAM_TOTAL_BYTES
                {
                    return Err(ReconnectRefusal::StreamBufferFull);
                }
                self.last_stream_sequence = message.sequence;
                self.paused_buffer_bytes = next_total_bytes;
                self.paused_buffer.push_back(message);
                debug_assert!(self.paused_buffer_bytes <= MAX_BUFFERED_STREAM_TOTAL_BYTES);
                Ok(StreamDisposition::Buffered {
                    buffered_count: self.buffered_count(),
                })
            }
            ReconnectPhase::Uncertain { .. } => Err(ReconnectRefusal::PhaseNotActive),
        }
    }

    /// Pause active stream delivery and record two-phase migration intent after
    /// verifying the BLAKE3 handoff token and anti-replay set.
    ///
    /// # Errors
    /// Fails closed on replayed/forged token, stale epoch/fence, or identity mismatch.
    pub fn pause_for_migration(
        &mut self,
        request: &ReconnectRequest,
        handoff_token: &str,
    ) -> Result<GuestSessionBinding, ReconnectRefusal> {
        if self.consumed_handoff_tokens.contains(handoff_token) {
            return Err(ReconnectRefusal::ReplayDetected);
        }
        verify_handoff_token(&self.binding, request, handoff_token)?;
        let pending = begin_reconnect(&self.binding, request)?;
        self.binding = pending;
        self.pending_handoff_token = Some(handoff_token.to_owned());
        debug_assert!(matches!(self.binding.phase, ReconnectPhase::Reconnecting { .. }));
        Ok(self.binding.clone())
    }

    /// Confirm destination migration, advance `(epoch, placement_fence)`,
    /// consume the handoff token in the bounded anti-replay FIFO ring, and drain
    /// all buffered in-flight stream messages in FIFO order without dropping any.
    ///
    /// # Errors
    /// Fails closed on phase mismatch, forged/replayed token, or mismatched
    /// `(host, epoch, placement_fence)`.
    pub fn resume_after_migration(
        &mut self,
        confirmed_host: &str,
        confirmed_epoch: u64,
        confirmed_fence: u64,
        handoff_token: &str,
    ) -> Result<(GuestSessionBinding, Vec<StreamMessage>), ReconnectRefusal> {
        if self.consumed_handoff_tokens.contains(handoff_token) {
            return Err(ReconnectRefusal::ReplayDetected);
        }
        validate_blake3_digest(handoff_token, "handoff_token")?;
        let Some(expected_token) = self.pending_handoff_token.as_deref() else {
            return Err(ReconnectRefusal::PhaseNotReconnecting);
        };
        if !constant_time_eq(expected_token.as_bytes(), handoff_token.as_bytes()) {
            return Err(ReconnectRefusal::HandoffTokenMismatch);
        }
        let resumed = confirm_reconnect(&self.binding, confirmed_host, confirmed_epoch, confirmed_fence)?;
        self.binding = resumed;
        self.pending_handoff_token = None;
        self.record_consumed_token(handoff_token.to_owned());
        let mut flushed = Vec::with_capacity(self.paused_buffer.len());
        while let Some(message) = self.paused_buffer.pop_front() {
            flushed.push(message);
        }
        self.paused_buffer_bytes = 0;
        debug_assert!(self.paused_buffer.is_empty());
        debug_assert_eq!(self.binding.epoch, confirmed_epoch);
        Ok((self.binding.clone(), flushed))
    }

    /// Lock an in-flight migration into `Uncertain` after a lost transport reply.
    ///
    /// # Errors
    /// Fails closed if the session is not currently `Reconnecting`.
    pub fn mark_uncertain(&mut self, cause: &str) -> Result<GuestSessionBinding, ReconnectRefusal> {
        let uncertain = mark_reconnect_uncertain(&self.binding, cause)?;
        self.binding = uncertain;
        self.pending_handoff_token = None;
        Ok(self.binding.clone())
    }

    fn record_consumed_token(&mut self, token: String) {
        if self.consumed_handoff_order.len() >= MAX_CONSUMED_HANDOFF_TOKENS
            && let Some(oldest) = self.consumed_handoff_order.pop_front()
        {
            let _removed = self.consumed_handoff_tokens.remove(&oldest);
        }
        if self.consumed_handoff_tokens.insert(token.clone()) {
            self.consumed_handoff_order.push_back(token);
        }
        debug_assert_eq!(self.consumed_handoff_tokens.len(), self.consumed_handoff_order.len());
        debug_assert!(self.consumed_handoff_order.len() <= MAX_CONSUMED_HANDOFF_TOKENS);
    }
}

fn serialized_message_bytes(message: &StreamMessage) -> Result<usize, ReconnectRefusal> {
    serde_json::to_vec(message)
        .map(|bytes| bytes.len().saturating_add(1))
        .map_err(|_| ReconnectRefusal::InvalidPayload)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (lhs, rhs) in left.iter().zip(right.iter()) {
        diff |= lhs ^ rhs;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ckpt(ch: char) -> String {
        format!("blake3:{}", ch.to_string().repeat(64))
    }

    #[test]
    fn clean_epoch_reconnect_advances_binding_and_fences_retired_source() {
        let initial = admit_initial_binding("sess-1", "att-1", "guest-kvm-01", "britton-desktop", 10)
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(initial.epoch, 1);
        assert!(fence_frame(&initial, 1, "britton-desktop").is_ok());

        let req = ReconnectRequest {
            session_id: "sess-1".into(),
            attempt_id: "att-1".into(),
            guest_id: "guest-kvm-01".into(),
            destination_host: "aspen3".into(),
            target_epoch: 2,
            placement_fence: 11,
            checkpoint_digest: ckpt('a'),
        };
        let pending = begin_reconnect(&initial, &req).unwrap_or_else(|_| unreachable!());
        // Frames are fenced fail-closed while Reconnecting.
        assert_eq!(fence_frame(&pending, 1, "britton-desktop"), Err(ReconnectRefusal::PhaseNotActive));
        assert_eq!(fence_frame(&pending, 2, "aspen3"), Err(ReconnectRefusal::PhaseNotActive));

        let restored = confirm_reconnect(&pending, "aspen3", 2, 11).unwrap_or_else(|_| unreachable!());
        assert_eq!(restored.epoch, 2);
        assert_eq!(restored.host_label, "aspen3");
        assert_eq!(restored.placement_fence, 11);
        assert_ne!(restored.epoch_receipt, initial.epoch_receipt);

        // Destination epoch 2 frames accepted; retired source epoch 1 or wrong host fenced!
        assert!(fence_frame(&restored, 2, "aspen3").is_ok());
        assert_eq!(
            fence_frame(&restored, 1, "britton-desktop"),
            Err(ReconnectRefusal::StaleEpoch { expected: 2, got: 1 })
        );
        assert_eq!(
            fence_frame(&restored, 2, "britton-desktop"),
            Err(ReconnectRefusal::HostMismatch {
                active_host: "aspen3".into(),
                frame_host: "britton-desktop".into(),
            })
        );
    }

    #[test]
    fn stale_epochs_stale_fences_mismatched_identities_and_lost_replies_fail_closed() {
        let initial = admit_initial_binding("sess-1", "att-1", "guest-kvm-01", "britton-desktop", 10)
            .unwrap_or_else(|_| unreachable!());

        // Zero fence refused on initial admission.
        assert!(admit_initial_binding("sess-1", "att-1", "guest-kvm-01", "britton-desktop", 0).is_err());

        let base_req = ReconnectRequest {
            session_id: "sess-1".into(),
            attempt_id: "att-1".into(),
            guest_id: "guest-kvm-01".into(),
            destination_host: "aspen3".into(),
            target_epoch: 2,
            placement_fence: 11,
            checkpoint_digest: ckpt('b'),
        };

        // Stale or skipped epoch refused.
        assert_eq!(
            begin_reconnect(&initial, &ReconnectRequest {
                target_epoch: 1,
                ..base_req.clone()
            }),
            Err(ReconnectRefusal::StaleEpoch { expected: 2, got: 1 })
        );
        assert_eq!(
            begin_reconnect(&initial, &ReconnectRequest {
                target_epoch: 3,
                ..base_req.clone()
            }),
            Err(ReconnectRefusal::StaleEpoch { expected: 2, got: 3 })
        );

        // Equal or older placement fence refused.
        assert_eq!(
            begin_reconnect(&initial, &ReconnectRequest {
                placement_fence: 10,
                ..base_req.clone()
            }),
            Err(ReconnectRefusal::StalePlacementFence { current: 10, got: 10 })
        );

        // Identity mismatch refused.
        assert_eq!(
            begin_reconnect(&initial, &ReconnectRequest {
                guest_id: "other-guest".into(),
                ..base_req.clone()
            }),
            Err(ReconnectRefusal::IdentityMismatch("guest_id"))
        );

        // Malformed checkpoint digest refused.
        assert_eq!(
            begin_reconnect(&initial, &ReconnectRequest {
                checkpoint_digest: "not-a-digest".into(),
                ..base_req.clone()
            }),
            Err(ReconnectRefusal::InvalidDigest("checkpoint_digest"))
        );

        // Lost reply locks session in Uncertain; further automatic reconnect refused.
        let pending = begin_reconnect(&initial, &base_req).unwrap_or_else(|_| unreachable!());
        let uncertain =
            mark_reconnect_uncertain(&pending, "transport EOF during handshake").unwrap_or_else(|_| unreachable!());
        assert_eq!(begin_reconnect(&uncertain, &base_req), Err(ReconnectRefusal::PhaseNotActive));
        assert_eq!(confirm_reconnect(&uncertain, "aspen3", 2, 11), Err(ReconnectRefusal::PhaseNotReconnecting));
    }

    #[test]
    fn session_state_buffers_during_migration_and_rejects_forged_or_replayed_tokens() {
        let mut state =
            GuestSessionState::admit("sess-2", "att-2", "guest-2", "host-a", 10).unwrap_or_else(|_| unreachable!());
        let first = state
            .submit_stream_message(StreamMessage {
                sequence: 1,
                stream_id: "tool-1".into(),
                epoch: 1,
                host_label: "host-a".into(),
                payload: "ok-1".into(),
            })
            .unwrap_or_else(|_| unreachable!());
        assert!(matches!(first, StreamDisposition::Delivered(_)));

        let req = ReconnectRequest {
            session_id: "sess-2".into(),
            attempt_id: "att-2".into(),
            guest_id: "guest-2".into(),
            destination_host: "host-b".into(),
            target_epoch: 2,
            placement_fence: 11,
            checkpoint_digest: ckpt('c'),
        };
        let token = compute_handoff_token(state.binding(), &req);
        assert_eq!(state.pause_for_migration(&req, &ckpt('f')), Err(ReconnectRefusal::HandoffTokenMismatch));

        let _pending = state.pause_for_migration(&req, &token).unwrap_or_else(|_| unreachable!());
        let buffered = state
            .submit_stream_message(StreamMessage {
                sequence: 2,
                stream_id: "tool-1".into(),
                epoch: 1,
                host_label: "host-a".into(),
                payload: "inflight-2".into(),
            })
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(buffered, StreamDisposition::Buffered { buffered_count: 1 });

        let (resumed, flushed) =
            state.resume_after_migration("host-b", 2, 11, &token).unwrap_or_else(|_| unreachable!());
        assert_eq!(resumed.epoch, 2);
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].sequence, 2);
        assert_eq!(state.pause_for_migration(&req, &token), Err(ReconnectRefusal::ReplayDetected));
    }

    #[test]
    fn epoch_max_overflow_buffer_byte_ceiling_and_fifo_replay_ring_hold() {
        // 1. Epoch u64::MAX fails closed instead of wrapping or saturating to u64::MAX.
        let mut maxed =
            admit_initial_binding("sess-max", "att-max", "guest-max", "host-a", 10).unwrap_or_else(|_| unreachable!());
        maxed.epoch = u64::MAX;
        let max_req = ReconnectRequest {
            session_id: "sess-max".into(),
            attempt_id: "att-max".into(),
            guest_id: "guest-max".into(),
            destination_host: "host-b".into(),
            target_epoch: u64::MAX,
            placement_fence: 11,
            checkpoint_digest: ckpt('e'),
        };
        assert_eq!(
            begin_reconnect(&maxed, &max_req),
            Err(ReconnectRefusal::StaleEpoch {
                expected: u64::MAX,
                got: u64::MAX,
            })
        );

        // 2. Total serialized buffer byte ceiling enforces MAX_BUFFERED_STREAM_TOTAL_BYTES.
        let mut state = GuestSessionState::admit("sess-cap", "att-cap", "guest-cap", "host-a", 10)
            .unwrap_or_else(|_| unreachable!());
        let cap_req = ReconnectRequest {
            session_id: "sess-cap".into(),
            attempt_id: "att-cap".into(),
            guest_id: "guest-cap".into(),
            destination_host: "host-b".into(),
            target_epoch: 2,
            placement_fence: 11,
            checkpoint_digest: ckpt('d'),
        };
        let cap_token = compute_handoff_token(state.binding(), &cap_req);
        let _pending = state.pause_for_migration(&cap_req, &cap_token).unwrap_or_else(|_| unreachable!());
        let big_payload = "x".repeat(12_000);
        assert!(
            state
                .submit_stream_message(StreamMessage {
                    sequence: 1,
                    stream_id: "s1".into(),
                    epoch: 1,
                    host_label: "host-a".into(),
                    payload: big_payload.clone(),
                })
                .is_ok()
        );
        assert!(
            state
                .submit_stream_message(StreamMessage {
                    sequence: 2,
                    stream_id: "s1".into(),
                    epoch: 1,
                    host_label: "host-a".into(),
                    payload: big_payload.clone(),
                })
                .is_ok()
        );
        // Third 12 KiB message exceeds 32 KiB total serialized ceiling -> StreamBufferFull!
        assert_eq!(
            state.submit_stream_message(StreamMessage {
                sequence: 3,
                stream_id: "s1".into(),
                epoch: 1,
                host_label: "host-a".into(),
                payload: big_payload,
            }),
            Err(ReconnectRefusal::StreamBufferFull)
        );

        // 3. Anti-replay FIFO ring keeps recording past MAX_CONSUMED_HANDOFF_TOKENS.
        let mut ring_state = GuestSessionState::admit("sess-ring", "att-ring", "guest-ring", "host-0", 1)
            .unwrap_or_else(|_| unreachable!());
        let mut last_token = String::new();
        let mut last_req = cap_req;
        for step in 0..=(MAX_CONSUMED_HANDOFF_TOKENS + 2) {
            let next_epoch = ring_state.binding().epoch + 1;
            let next_fence = ring_state.binding().placement_fence + 1;
            let dest = format!("host-{next_epoch}");
            let req = ReconnectRequest {
                session_id: "sess-ring".into(),
                attempt_id: "att-ring".into(),
                guest_id: "guest-ring".into(),
                destination_host: dest.clone(),
                target_epoch: next_epoch,
                placement_fence: next_fence,
                checkpoint_digest: ckpt('a'),
            };
            let token = compute_handoff_token(ring_state.binding(), &req);
            let _p = ring_state.pause_for_migration(&req, &token).unwrap_or_else(|_| unreachable!());
            let _r = ring_state
                .resume_after_migration(&dest, next_epoch, next_fence, &token)
                .unwrap_or_else(|_| unreachable!());
            if step == MAX_CONSUMED_HANDOFF_TOKENS + 2 {
                last_token = token;
                last_req = req;
            }
        }
        assert_eq!(ring_state.pause_for_migration(&last_req, &last_token), Err(ReconnectRefusal::ReplayDetected));
    }
}
