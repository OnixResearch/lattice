# Tasks: Epoch-Scoped Reconnect for Restored Guest Sessions

- [x] [serial] [task:cairn-spec] Author `.cairn/changes/reconnect-restored-guest-sessions/` proposal, design, and task gates. r[lattice.guest_reconnect]
- [x] [serial] [task:core-sm] [after:cairn-spec] Implement pure `lattice_core::guest_reconnect` state machine, epoch fencing, and BLAKE3 receipts. r[lattice.guest_reconnect]
- [x] [parallel] [task:unit-tests] [after:core-sm] Add positive and negative tests for clean reconnect, stale epoch, stale fence, mismatched identity, lost reply uncertainty, and source-frame fencing. r[lattice.guest_reconnect]
- [x] [serial] [task:verify] [after:unit-tests] Verify `cargo test -p lattice-core` and `cargo clippy --no-deps -p lattice-core --lib -- -D warnings`. r[lattice.guest_reconnect]
