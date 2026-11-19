# Proposal: Epoch-Scoped Reconnect for Restored Guest Sessions

## Why

Moving a running Cloud Hypervisor guest between KVM hosts (`kiln/.cairn/changes/move-running-guest-workloads`) requires pausing, checkpointing, transferring, restoring, and then reconnecting the Lattice execution session on the destination host before retiring the source. Without an epoch-scoped reconnect contract in Lattice, a stale source guest or replayed transport frame could write conflicting observations or double-commit effects after restore.

## What Changes

- Add pure `lattice_core::guest_reconnect` defining:
  - `GuestSessionBinding` (immutable `session_id`, `attempt_id`, `guest_id`, current monotonic `epoch`, `host_label`, `placement_fence`, `checkpoint_digest`, and `ReconnectPhase`).
  - `ReconnectRequest` requiring strictly advancing `target_epoch > current_epoch`, exact `session_id` + `attempt_id` + `guest_id`, fresh Aspen `placement_fence > current_fence`, destination host label, and exact BLAKE3 `checkpoint_digest`.
  - Pure transitions: `admit_initial_binding`, `begin_reconnect` (recording intent before transport effect), `confirm_reconnect` (advancing active host + epoch + BLAKE3 epoch receipt), `mark_reconnect_uncertain` (fail-closed on lost reply), and `fence_frame` (rejecting any observation/message from a retired `epoch < current_epoch`).
- Add positive and negative unit tests covering clean restore + reconnect, stale epoch fencing, stale placement fence, mismatched guest/attempt identity, duplicate/replayed reconnects, lost-reply uncertainty, and multi-hop migrations.

## Impact

`crates/lattice-core/src/guest_reconnect.rs`, `crates/lattice-core/src/lib.rs`. Pure core crate — zero I/O, zero unsafe code.
