# Design: Bao Verified Range Streaming, Striped Swarm Pulls, and Lazy Matrix Shards

## Context

`onix-ca-bao-core` defines 16 KiB `ca-bao.16k.v1` Merkle trees with compact `BaoInclusionProof` verification for arbitrary chunk ranges, and `mantle-iroh-mesh` provides `bao_outboard_cas::striped_pull_verified`, `bao_range_stream`, `bao_pagefault::fetch_verified_bao_page`, and `striped_swarm`.

Today Lattice only fetches whole blobs, forcing matrix workers, diagnostics, and confined nodes to transfer megabytes or gigabytes of unread bytes.

## Decision 1: Pure `CaRangeSpec` alignment and deterministic shard partitioning

`crates/lattice-core/src/ca_range.rs` implements pure, zero-I/O range planning with checked `u64` arithmetic:
- Given `(total_bytes, offset_bytes, len_bytes, max_range_bytes)`, computes the exact inclusive 16 KiB chunk window `[start_chunk, end_chunk]` and exact sub-chunk slice offsets, failing closed on out-of-bounds offsets, overflow, or ranges exceeding `max_range_bytes`.
- Given a `BaoBlobRef` and explicit `shard_count` (bounded by `max_fanout`) or `shard_bytes`, partitions the blob deterministically into indexed `CaByteShard { index, blob_ref, offset_bytes, len_bytes, shard_digest }` work items so every shard has a stable `CaStepCache` key independent of peer topology.

## Decision 2: Verified 16 KiB range streaming and multi-peer striped swarm pulls

`CaBlobTransportPort` gains two explicit operations backed by `src/fleet/bao_range_transport.rs`:
1. `fetch_verified_range(blob_ref, range_spec, peer_allowlist, budget)`: requests only the aligned 16 KiB chunks and `BaoInclusionProof` slices via `mantle-iroh-mesh::bao_range_stream` / `bao_pagefault`, verifies every chunk against `bao_root_blake3` before returning exact requested bytes, and caches verified chunks in the local `ca-bao.16k.v1` store for reuse.
2. `striped_pull(blob_ref, peers, plan_bounds)`: uses `mantle-iroh-mesh::striped_pull_verified` to pull disjoint 16 KiB chunk stripes concurrently across multiple allowlisted peers, failing closed immediately if any peer serves a tampered chunk or exceeds its per-peer timeout/byte cap.

## Decision 3: Lazy byte-range matrix fan-out

`src/engine/matrix_fleet.rs` accepts `matrix_source = CaRangeShards { blob_ref, shard_bytes | shard_count, max_fanout }`:
- The coordinator publishes only the 32-byte `bao_root_blake3`, `iroh_blob_ticket`, and `[offset_bytes, len_bytes)` onto `FleetTaskQueue`.
- Each worker fetches strictly its shard's 16 KiB chunks from peer RAM/NVMe over Iroh QUIC, verifies each chunk cryptographically, executes the shard node, and writes its output `BaoBlobRef` back to the join barrier.

## Decision 4: Millisecond failure-tail inspection and host-brokered lazy `ca://` reader

- **Incident tail streaming**: `incidents/last-failure.json`, `lattice inspect`, and the TUI request only the final `tail_bytes` (explicit cap, e.g., 32 KiB) of large remote stdout/stderr `BaoBlobRef`s via `fetch_verified_range`, verifying the inclusion proof without downloading multi-gigabyte logs.
- **Host-brokered lazy reader (`src/capability/ca_lazy_reader.rs`)**: Tier 0 Wasm / Tier 1 Landlock nodes granted read-only access to a `BaoBlobRef` can issue bounded `(offset, len)` reads over the host broker. The host faults in only uncached 16 KiB pages within an explicit `max_faulted_bytes` budget and returns verified bytes without granting network or host filesystem access to the child.

## Evidence classes

- Q0: Pure core unit tests for 16 KiB chunk-window alignment, overflow/out-of-bounds rejection, deterministic shard partitioning, and `max_faulted_bytes` budget exhaustion.
- Q1: Loopback 3-peer integration tests proving (a) a 4-shard matrix over a 16 MiB `ca://` blob transfers only ~4 MiB per worker, (b) multi-peer striped pull rejects a single malicious peer flipping 1 bit in 1 chunk, (c) tail-slice inspection reads the last 32 KiB of a 32 MiB log in under 50 ms, and (d) a Tier 1 node reads random offsets via `ca_lazy_reader` with zero network access.

## Non-claims

- Byte-range verification proves that returned bytes belong at the exact requested offsets inside the blob committed by `bao_root_blake3`; it does not validate higher-level application record boundaries (such as newline or Parquet row-group alignment) unless declared by the producer.
- Striped swarm acceleration depends on multiple allowlisted peers holding the target blob and available link bandwidth.
