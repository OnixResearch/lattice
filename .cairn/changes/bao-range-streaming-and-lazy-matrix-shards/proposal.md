# Bao Verified Range Streaming, Striped Swarm Pulls, and Lazy Matrix Shards

## Why

Even after connecting `ca://` `BaoBlobRef` transfers over Iroh QUIC, fetching a complete blob whenever a node or operator inspects a small slice wastes network bandwidth, disk I/O, and memory. A matrix worker processing shard 17 of a 10 GiB feature bank, an operator inspecting the failing 32 KiB tail of a 2 GiB remote build log, or a Tier 0/1 sandboxed node reading a single safetensors header currently must materialize the entire upstream blob first.

`onix-ca-bao-core` (`ca-bao.16k.v1`) and `vendor-cargo-deps/mantle/crates/mantle-iroh-mesh` already implement native 16 KiB Bao-tree verified byte-range streaming (`bao_range_stream`, `bao_pagefault::fetch_verified_bao_page`) and multi-peer striped transfers (`bao_outboard_cas::striped_pull_verified`, `striped_swarm`). Exposing verified byte-range slicing directly across Lattice matrix fan-outs, TUI/incident log diagnostics, and host-brokered lazy readers delivers two orders of magnitude less network traffic and sub-second access to multi-gigabyte artifacts.

## What Changes

- Define a pure `CaRangeSpec` (`offset_bytes`, `len_bytes`, `max_range_bytes`) and deterministic byte-range shard planner in `crates/lattice-core/src/ca_range.rs`, aligning every request to 16 KiB `ca-bao.16k.v1` chunk boundaries with checked integer arithmetic. `r[lattice.bao_range.range_shard_planner]`
- Wire `mantle-iroh-mesh::bao_range_stream`, `bao_pagefault`, and `striped_pull_verified` behind `CaBlobTransportPort` so large blob transfers stripe concurrently across multiple allowlisted peers while verifying every 16 KiB chunk against `bao_root_blake3` via `BaoInclusionProof`. `r[lattice.bao_range.verified_range_and_striped_pull]`
- Enable zero-copy `matrix`/`map` byte-range sharding over a single `ca://` `BaoBlobRef` so each fleet worker streams only its assigned verified byte range without copying the parent dataset. `r[lattice.bao_range.lazy_matrix_sharding]`
- Add verified tail-range incident streaming for `incidents/last-failure.json`, `lattice inspect`, and TUI log panes, plus a bounded host-brokered random-access `ca://` reader for Tier 0/1 confined nodes that faults in only touched 16 KiB pages. `r[lattice.bao_range.incident_tail_and_lazy_reader]`

## Impact

- New: `crates/lattice-core/src/ca_range.rs` (pure range alignment, shard partitioning, and page-budget accounting), `src/fleet/bao_range_transport.rs` (verified Iroh range streaming and multi-peer striped pulls), `src/capability/ca_lazy_reader.rs` (host-brokered page-faulting `ca://` reader), `docs/bao-range-streaming.md`.
- Changed: `src/engine/matrix_fleet.rs` (byte-range shard expansion over `BaoBlobRef`), `src/pre_commit_mesh.rs` and `src/tui/` (verified tail-slice failure log inspection), `crates/lattice-core/src/ca_transport_port.rs` (add bounded range-read and striped-pull port methods).
- Compatibility: Whole-blob `BaoBlobRef` reads remain unchanged; range streaming and striped pulls activate explicitly via matrix range-shard contracts, diagnostic tail queries, or lazy reader handles.

## Out of Scope

- Arbitrary unverified HTTP Range requests against external non-Bao servers.
- Unbounded speculative prefetching without an explicit byte and page ceiling.
- Mutable random-access writes to immutable `ca://` objects.
