# Content-Addressed 16 KiB Delta Checkpoints, Deduplicated Forks, and Live Attempt Migration

## Why

Lattice's current application checkpointing (`src/checkpoint/`) and Tier 2 microVM workspace snapshotting serialize or copy full workspace archives locally, while cassette recording (`src/temporal_runtime/cassette.rs`) caps inline payloads at 16 MiB and truncates stdout at 64 KiB. When an agent workflow forks 10 speculative branches, runs fault-injection sweeps, or hands off a paused attempt from a desktop or CI runner to a Spark GPU host, copying full workspace images wastes gigabytes of disk and bandwidth.

Representing workspace snapshots, microVM `virtio-blk-raw` disk deltas, and incident cassettes as 16 KiB `ca-bao.16k.v1` chunked delta trees addressed by immutable manifests and `iroh_blob_ticket`s unlocks ~99% chunk deduplication across speculative branches, ~2 KiB portable cross-machine incident replay bundles, and live host-to-host migration that streams strictly the dirty 16 KiB chunks over Iroh QUIC.

## What Changes

- Define a content-addressed 16 KiB delta-tree checkpoint manifest (`lattice.ca-checkpoint-tree.v1`) in `crates/lattice-core/src/ca_checkpoint_tree.rs` linking parent checkpoint digests to sparse dirty-chunk overlays backed by `onix-ca-bao-core`. `r[lattice.ca_checkpoint.delta_tree_manifest]`
- Back speculative agent forks and `lattice certify` branch snapshots with shared `ca-bao.16k.v1` chunks and copy-on-write reflink materialization so N parallel forks share identical unchanged 16 KiB blocks with bounded storage growth. `r[lattice.ca_checkpoint.deduplicated_speculative_forks]`
- Support live cross-host attempt migration (`lattice checkpoint migrate` / fleet handoff) by transferring the signed checkpoint manifest and streaming strictly missing dirty 16 KiB chunks over `mantle-iroh-mesh` with monotonic fence-token handoff and fail-closed commit-uncertainty protection. `r[lattice.ca_checkpoint.live_iroh_delta_migration]`
- Emit compact (~2 KiB) Ed25519-signed portable incident manifests referencing scrubbed `ca://` cassette/checkpoint trees and peer `iroh_blob_ticket`s so developers can run `lattice replay --fork <node>` locally against remote Spark/CI failures without copying full logs or workspaces upfront. `r[lattice.ca_checkpoint.portable_incident_fork]`

## Impact

- New: `crates/lattice-core/src/ca_checkpoint_tree.rs` (pure sparse 16 KiB delta-tree diff/patch/verify core), `src/checkpoint/ca_delta_store.rs` (delta snapshotter, reflink materializer, and Iroh dirty-chunk migrator), `docs/ca-delta-checkpoints.md`.
- Changed: `src/checkpoint/{core,model,publish,restore}.rs`, `src/vm_profile/` (chunked `virtio-blk-raw` delta export/restore), `src/temporal_runtime/cassette.rs` (portable signed incident pointer export).
- Compatibility: Existing `src/checkpoint/` manifests remain readable; new delta checkpoints opt into `lattice.ca-checkpoint-tree.v1` and preserve all storage-commit uncertainty and fence invariants (`docs/storage-commit-uncertainty.md`).

## Out of Scope

- Live RAM page-table migration of running Linux processes (CRIU) or hot QEMU/Cloud Hypervisor memory snapshots; migration operates strictly at durable checkpoint boundaries.
- Resuming or migrating an attempt in `unknown` storage-commit state without explicit operator resolution.
- Storing unscrubbed credentials inside any checkpoint or incident blob.
