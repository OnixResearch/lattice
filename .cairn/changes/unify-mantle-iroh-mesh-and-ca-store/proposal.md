# Unify Mantle Iroh Mesh, Canonical CA Store, and Fleet Proof Memoization

## Why

Lattice currently maintains four separate content-addressed storage and memoization implementations with inconsistent hashing domains and transport layers: `src/operation_pack/ca_plane.rs` uses `onix-ca-bao-core` (`ca-bao.16k.v1`) only inside Operation Packs; `src/node_result_cache/iroh_cas_memo.rs` stores raw inline `payload_bytes: Vec<u8>` without a live Iroh transport; `src/pre_commit_cas.rs` exports flat JSON bundles (`CasExportBundle`); and `src/pre_commit_mesh.rs` defines a separate Bao domain (`lattice.bao16k.leaf.v1`) while spawning a fresh `mantle store add-path`, `mantle share`, or `mantle pull` subprocess per transfer.

Spawning cold CLI processes for each blob incurs QUIC endpoint startup latency on every transfer and blocks cross-subsystem deduplication. Meanwhile, `vendor-cargo-deps/mantle/crates/mantle-iroh-mesh` already ships an in-process `UnifiedMeshNode`, `BaoCasStore`, and `fleet_memo_crdt` built on Iroh 1.5.0 with `#![forbid(unsafe_code)]`. Consolidating all four subsystems onto one canonical `ca-bao.16k.v1` store and one warm persistent `mantle-iroh-mesh` transport cuts transfer latency by two orders of magnitude, eliminates duplicate Bao logic, and activates output-hash early cutoff across the DAG executor and pre-commit proof mesh.

## What Changes

- Consolidate `operation_pack/ca_plane.rs`, `node_result_cache/iroh_cas_memo.rs`, `pre_commit_cas.rs`, and `pre_commit_mesh.rs` onto one canonical `ca-bao.16k.v1` chunk store (`onix-ca-bao-core`) and retire the legacy `lattice.bao16k.leaf.v1` hashing domain. `r[lattice.mantle_iroh_unify.canonical_bao_store]`
- Replace per-blob `mantle share` and `mantle pull` subprocess spawning with a warm persistent `mantle-iroh-mesh` (`UnifiedMeshNode` / `BaoCasStore`) adapter behind `CaBlobTransportPort`, enforcing explicit `/etc/kiln/mantle-cas-peers.json` allowlists and bounded transfer budgets with zero fallback to unverified transport. `r[lattice.mantle_iroh_unify.warm_mesh_transport]`
- Wire `iroh_cas_memo` output-hash early cutoff and `fleet_memo_crdt` metadata replication into the main DAG executor so unchanged downstream subgraphs short-circuit in milliseconds when upstream outputs match prior `ca://` Bao roots, while keeping fresh effect authority and approval gates mandatory. `r[lattice.mantle_iroh_unify.executor_early_cutoff]`
- Migrate pre-commit node proofs and `HEAD^{tree}` receipts onto the unified `ca-bao.16k.v1` store and Ed25519-signed Iroh mesh so peer worktrees and hosts reuse verified proofs without rebuilding identical crate subtrees. `r[lattice.mantle_iroh_unify.fleet_precommit_proof_mesh]`

## Impact

- New: `crates/lattice-core/src/unified_cas_policy.rs` (pure key projection, early-cutoff admission, and bounded peer-gossip rules), `src/fleet/mantle_mesh_adapter.rs` (warm persistent `mantle-iroh-mesh` shell adapter implementing `CaBlobTransportPort`), `docs/mantle-iroh-unified-cas.md`.
- Changed: `Cargo.toml` (opt-in feature-gated dependency on vendored `mantle-iroh-mesh` and `mantle-store-contract`), `src/operation_pack/ca_plane.rs`, `src/node_result_cache/iroh_cas_memo.rs`, `src/pre_commit_cas.rs`, `src/pre_commit_mesh.rs`, `src/engine/executor.rs`.
- Compatibility: Legacy offline `pre-commit` local JSON caches remain readable during migration or cleanly invalidated by schema version bump; anonymous public builds without the mesh feature enabled continue compiling and passing all offline suites.

## Out of Scope

- Replacing Kiln as the cluster claim authority or mutating `/etc/kiln/mantle-cas-peers.json` automatically from Lattice.
- Allowing unsigned or untrusted CRDT memo entries to short-circuit execution without Ed25519 verification and `ca-bao.16k.v1` root verification.
- Supporting public internet DHT peer discovery outside explicit allowlisted peers.
