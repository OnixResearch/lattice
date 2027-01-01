## Phase 1: Pure Bao range alignment and shard planner

- [ ] [serial] 1.1 Implement `crates/lattice-core/src/ca_range.rs` with checked 16 KiB chunk-window alignment, deterministic `CaByteShard` partitioning, and bounded `max_faulted_bytes` page-budget tracking. `r[lattice.bao_range.range_shard_planner]`
- [ ] [parallel] 1.2 Add Q0 unit tests verifying boundary alignment, overflow/out-of-bounds rejection, deterministic shard digests, and page-budget exhaustion. `r[lattice.bao_range.range_shard_planner.scenario.bounds_rejection]`

## Phase 2: Verified Iroh range streaming and striped swarm transport

- [ ] [serial] 2.1 Extend `CaBlobTransportPort` and implement `src/fleet/bao_range_transport.rs` using `mantle-iroh-mesh::bao_range_stream`, `bao_pagefault`, and `striped_pull_verified` with strict allowlist enforcement and incremental `BaoInclusionProof` verification. `r[lattice.bao_range.verified_range_and_striped_pull]`
- [ ] [parallel] 2.2 Add loopback 3-peer integration tests proving verified range reads, multi-peer striped pulls, and fail-closed rejection when one peer serves a tampered chunk. `r[lattice.bao_range.verified_range_and_striped_pull.scenario.striped_tamper_refusal]`

## Phase 3: Lazy matrix shards, failure tails, and host-brokered reader

- [ ] [serial] 3.1 Wire `CaRangeShards` expansion into `src/engine/matrix_fleet.rs` so shard workers fetch only their assigned 16 KiB chunk windows and join deterministically. `r[lattice.bao_range.lazy_matrix_sharding]`
- [ ] [serial] 3.2 Implement `src/capability/ca_lazy_reader.rs` for bounded host-brokered Tier 0/1 random-access reads and wire verified tail-slice streaming into `src/pre_commit_mesh.rs`, `lattice inspect`, and TUI incident log views. `r[lattice.bao_range.incident_tail_and_lazy_reader]`
- [ ] [serial] 3.3 Add end-to-end integration tests for 4-worker range-sharded matrix execution, remote 32 KiB log-tail streaming, and Tier 1 `ca_lazy_reader` enforcement, and document usage in `docs/bao-range-streaming.md`. `r[lattice.bao_range.lazy_matrix_sharding.scenario.shard_bandwidth_bound]` `r[lattice.bao_range.incident_tail_and_lazy_reader.scenario.tail_and_lazy_fault]`
