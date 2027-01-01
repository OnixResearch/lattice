# Design: Content-Addressed 16 KiB Delta Checkpoints, Deduplicated Forks, and Live Attempt Migration

## Context

`src/checkpoint/` already enforces atomic checkpoint commit, fence verification, and portable publish/restore workflows, `time-travel-cassette-fork-and-chaos-certify` introduces `ca://`-backed scrubbed cassettes (`lattice.run-cassette.v2`) and prefix/suffix forking, and `tiered-zero-secret-confinement` mounts ephemeral copy-on-write `virtio-blk-raw` workspaces into Tier 2 microVMs.

Moving workspace and disk snapshots from monolithic copies to 16 KiB `ca-bao.16k.v1` delta trees lets forks share unchanged blocks locally and migrate paused attempts across hosts by transferring only modified 16 KiB chunks.

## Decision 1: Pure sparse 16 KiB delta-tree manifest (`lattice.ca-checkpoint-tree.v1`)

`crates/lattice-core/src/ca_checkpoint_tree.rs` defines an immutable, domain-separated BLAKE3-sealed checkpoint tree:
- `base_checkpoint_digest: Option<[u8; 32]>` linking to the parent snapshot (with an explicit `max_delta_chain_depth` bound triggering deterministic compaction so restore cost stays bounded).
- `entries`: sorted map of file/block paths to `{ total_bytes, bao_root_blake3, dirty_chunk_indices: Vec<u64> }` (with `max_dirty_chunks` and `max_tree_entries` ceilings).
- Every block and workspace file is hashed via `onix-ca-bao-core` (`ca-bao.16k.v1`). Unchanged 16 KiB chunks reference the exact same content-addressed chunk digest as the parent, achieving zero duplication across branches.
- Before any byte is chunked into CAS, workspace artifacts run through `secret-screen-core` policy checks; detected credential material fails closed or is deterministically scrubbed per policy before commit.

## Decision 2: Copy-on-write deduplicated speculative forks

When an agent workflow or `lattice certify` spawns `N` parallel forks from checkpoint `C0`:
1. All `N` forks materialize from `C0` using filesystem reflinks (`FICLONE` where supported, falling back to verified read-only base + writable overlay inside `cap-std` confined scratch dirs).
2. On checkpoint commit for fork `i`, only 16 KiB chunks whose digest differs from `C0` are written into the unified CA store, storing only the compact delta manifest `Ci`.
3. `N` parallel forks modifying 1% of a 500 MiB workspace consume ~5 MiB of incremental CA storage per fork instead of `500 MiB * N`.

## Decision 3: Live host-to-host delta migration over `mantle-iroh-mesh`

Migrating a paused attempt from Host A to Host B executes a strictly fenced four-step protocol:
1. Host A commits a durable `lattice.ca-checkpoint-tree.v1` snapshot (refusing migration if the attempt is in `unknown` side-effect commit state), advances the attempt fence token, and signs the migration manifest with its pinned Ed25519 key.
2. Host B verifies the signature, fence monotonicity, and `workflow_revision`, then compares the checkpoint's chunk digests against Host B's local CA store.
3. Host B streams strictly the missing dirty 16 KiB chunks from Host A over the warm `mantle-iroh-mesh` transport with per-chunk `ca-bao.16k.v1` verification.
4. Host B materializes the verified workspace/VM disk, persists its restore receipt with the incremented fence token, and resumes execution while Host A's stale fence token can no longer commit results.

## Decision 4: Compact portable remote incident fork bundles

When a remote run fails on a Spark or CI worker, `runs export-incident` emits a signed ~2 KiB `lattice.portable-incident.v1` pointer combining the `lattice.run-cassette.v2` root, the latest `lattice.ca-checkpoint-tree.v1` root, and allowlisted peer `iroh_blob_ticket`s. Running `lattice replay --fork <node> <incident.json>` locally verifies the signature and lazily fetches only the chunks touched by the forked suffix over Iroh QUIC.

## Evidence classes

- Q0: Pure core unit tests for 16 KiB delta diff/apply roundtrips, `max_delta_chain_depth` compaction enforcement, fence-token monotonicity, refusal to migrate `unknown` commit states, and tampered-chunk rejection.
- Q1: Loopback 2-host integration tests migrating a paused 64 MiB workspace with 256 KiB of dirty edits from Host A to Host B over `mantle-iroh-mesh` (asserting <512 KiB transferred), forking 8 parallel branches with verified chunk deduplication, and running `lattice replay --fork` from a 2 KiB remote incident pointer.

## Non-claims

- Delta checkpointing deduplicates identical 16 KiB aligned chunks; non-aligned byte insertions inside unchunked binary files shift downstream chunk boundaries and reduce deduplication ratio for that file.
- Durable checkpoint migration transfers committed filesystem and workflow state across hosts; it does not migrate live kernel sockets, open file descriptors, or in-memory process stacks.
