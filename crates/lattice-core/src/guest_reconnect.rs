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
/// Maximum bytes for bounded identifier tokens (`session_id`, `attempt_id`, `guest_id`, `host`).
pub const MAX_RECONNECT_TOKEN_BYTES: usize = 256;
/// Maximum bytes for diagnostic strings.
pub const MAX_DIAGNOSTIC_BYTES: usize = 512;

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
    let expected_epoch = binding.epoch.saturating_add(1);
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
    let valid = value
        .strip_prefix("blake3:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    if !valid {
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
}
