# Tasks: Epoch-Scoped Reconnect for Restored Guest Sessions

- [x] Author `.cairn/changes/reconnect-restored-guest-sessions/` proposal, design, and task gates.
- [x] Implement pure `lattice_core::guest_reconnect` state machine, epoch fencing, and BLAKE3 receipts.
- [x] Add positive and negative tests for clean reconnect, stale epoch, stale fence, mismatched identity, lost reply uncertainty, and source-frame fencing.
- [x] Verify `cargo test -p lattice-core` and `cargo clippy --no-deps -p lattice-core --lib -- -D warnings`.
