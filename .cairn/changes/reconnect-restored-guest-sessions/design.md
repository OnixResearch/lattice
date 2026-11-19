# Design: Epoch-Scoped Reconnect for Restored Guest Sessions

## Pure Core State Machine (`lattice_core::guest_reconnect`)

- **Schema**: `GUEST_RECONNECT_SCHEMA = "lattice.guest-reconnect.v1"`.
- **Invariants**:
  1. Every live guest session is bound to a strictly increasing `(epoch: u64, placement_fence: u64)` pair.
  2. Reconnect requires `request.target_epoch == binding.epoch + 1` (contiguous monotonic epochs) AND `request.placement_fence > binding.placement_fence` (strictly newer Aspen ownership fence).
  3. Reconnect is two-phase: `begin_reconnect` moves the binding to `ReconnectPhase::Reconnecting { target_host, target_epoch, target_fence, checkpoint_digest }` before any network transport fires. A lost reply transitions to `ReconnectPhase::Uncertain` (fail-closed: further automatic reconnects are refused until operator reconciliation).
  4. `fence_frame(binding, frame_epoch, frame_host)` rejects any stream frame or tool callback whose `epoch != binding.epoch` or `host != binding.host_label` when active, preventing split-brain writes from an unretired source guest.
  5. Every confirmed epoch produces a deterministic BLAKE3 `epoch_receipt` over `(schema, session_id, attempt_id, guest_id, host_label, epoch, placement_fence, checkpoint_digest)`.
