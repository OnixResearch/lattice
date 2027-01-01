# Bao Verified Range Streaming and Lazy Matrix Shards Specification

## ADDED Requirements

### Requirement: Pure 16 KiB Bao range alignment and deterministic shard planning
r[lattice.bao_range.range_shard_planner] Lattice MUST compute 16 KiB `ca-bao.16k.v1` chunk windows and matrix byte-range shards inside a pure, checked-arithmetic core (`crates/lattice-core/src/ca_range.rs`). Out-of-bounds offsets, arithmetic overflows, or requests exceeding explicit `max_range_bytes` or `max_fanout` ceilings MUST fail closed before any I/O occurs.

#### Scenario: Out-of-bounds or oversized range request fails closed in pure core
r[lattice.bao_range.range_shard_planner.scenario.bounds_rejection]
- GIVEN a `BaoBlobRef` of `total_bytes = 1_048_576` and an explicit `max_range_bytes = 65_536`
- WHEN a caller requests either `(offset = 1_048_000, len = 4_096)` or `(offset = 0, len = 131_072)`
- THEN the pure range planner MUST reject the request with a typed `CaRangeError` before issuing any store or network call

### Requirement: Verified Iroh byte-range streaming and multi-peer striped pulls
r[lattice.bao_range.verified_range_and_striped_pull] `CaBlobTransportPort` MUST support 16 KiB Bao-verified byte-range fetches (`bao_range_stream` / `bao_pagefault`) and multi-peer striped pulls (`striped_pull_verified`) over allowlisted `mantle-iroh-mesh` peers. Every received 16 KiB chunk MUST verify against `bao_root_blake3` via `BaoInclusionProof` before exposure to callers or admission into local CAS.

#### Scenario: Striped swarm pull rejects a corrupted chunk from one malicious peer
r[lattice.bao_range.verified_range_and_striped_pull.scenario.striped_tamper_refusal]
- GIVEN three allowlisted peers hosting a multi-megabyte `BaoBlobRef` where Peer 2 flips one bit in chunk 9
- WHEN a worker executes a striped pull or range fetch covering chunk 9
- THEN Bao verification MUST fail closed on chunk 9, reject committing corrupted bytes to local CAS, and surface a typed `CaTransportError`

### Requirement: Zero-copy byte-range matrix sharding over `ca://` blobs
r[lattice.bao_range.lazy_matrix_sharding] Matrix fan-out nodes targeting a `ca://` `BaoBlobRef` with byte-range sharding MUST dispatch deterministic `(blob_ref, offset_bytes, len_bytes)` shard pointers onto `FleetTaskQueue` so each worker streams strictly its assigned verified 16 KiB chunk window rather than downloading the full parent blob.

#### Scenario: Matrix shard workers stream only assigned byte ranges
r[lattice.bao_range.lazy_matrix_sharding.scenario.shard_bandwidth_bound]
- GIVEN a 16 MiB `ca://` blob partitioned into 4 equal byte-range shards across 4 workers
- WHEN the matrix executes over loopback `mantle-iroh-mesh`
- THEN each worker MUST transfer and verify only the 16 KiB chunks covering its 4 MiB shard plus Bao proof overhead, and `Merge(All)` MUST produce deterministic shard-ordered results

### Requirement: Verified incident tail streaming and host-brokered lazy `ca://` reader
r[lattice.bao_range.incident_tail_and_lazy_reader] Incident diagnostics (`incidents/last-failure.json`, `lattice inspect`, TUI log panes) MUST support fetching only a bounded verified tail slice of remote `ca://` logs, and Tier 0/1 confined nodes MUST be able to read random byte ranges of granted `BaoBlobRef`s through a host-brokered lazy reader bounded by `max_faulted_bytes` with zero direct network access.

#### Scenario: Tail log inspection and confined lazy reads verify proofs without full downloads
r[lattice.bao_range.incident_tail_and_lazy_reader.scenario.tail_and_lazy_fault]
- GIVEN a 32 MiB remote `ca://` artifact hosted by an allowlisted peer
- WHEN an operator requests a 32 KiB verified failure tail or a Tier 1 node issues two 4 KiB random-offset reads via `ca_lazy_reader`
- THEN only the touched 16 KiB chunks MUST be fetched and Bao-verified over Iroh QUIC, requests exceeding `max_faulted_bytes` MUST fail closed, and the Tier 1 child MUST retain zero direct network authority
