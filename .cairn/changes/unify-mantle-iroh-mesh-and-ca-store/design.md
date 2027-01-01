# Design: Unify Mantle Iroh Mesh, Canonical CA Store, and Fleet Proof Memoization

## Context

Lattice currently duplicates content-addressed hashing and transport across four modules:
- `src/operation_pack/ca_plane.rs` (`onix-ca-bao-core`, `ca-bao.16k.v1`, `LatticeCaBaoStore`, `CaStepCache`).
- `src/node_result_cache/iroh_cas_memo.rs` (`kiln.mantle-cas-peers.v1`, output-hash early cutoff, inline `Vec<u8>` payloads).
- `src/pre_commit_cas.rs` (flat `<cas>/nodes/<key>.json` and `<cas>/receipts/<key>.json` plus monolithic `CasExportBundle`).
- `src/pre_commit_mesh.rs` (separate `lattice.bao16k.leaf.v1` Bao tree and 10-second-timeout `mantle store add-path` / `mantle share` / `mantle pull` subprocess wrappers).

Meanwhile, `vendor-cargo-deps/mantle/crates/mantle-iroh-mesh` provides an audited `#![forbid(unsafe_code)]` Iroh 1.5.0 mesh (`UnifiedMeshNode`, `BaoCasStore`, `fleet_memo_crdt`, `/onix/store-blobs/1`, `/onix/store-lookup/1`) and `mantle-store-contract` defines canonical store schemas.

## Decision 1: Single canonical `ca-bao.16k.v1` store across all subsystems

All content-addressed blobs across DAG node I/O, operation packs, memoization entries, and pre-commit proof artifacts MUST use `onix-ca-bao-core` (`ca-bao.16k.v1` 16 KiB Merkle trees) and `BaoBlobRef`.
- `src/pre_commit_mesh.rs` removes its custom `BAO_LEAF_DOMAIN` / `BAO_PARENT_DOMAIN` / `BAO_ROOT_DOMAIN` implementation and delegates 100% of chunking, root computation, and inclusion proof verification to `onix-ca-bao-core`.
- `IrohCasMemoEntryV1` replaces inline `payload_bytes: Vec<u8>` with `output_ref: BaoBlobRef` (allowing inline small payloads only below an explicit `inline_spill_bytes` ceiling).
- Local materialization uses read-only Mantle store paths or copy-on-write reflinks when the filesystem supports them, falling back to verified atomic copies inside `cap-std` confined roots.

## Decision 2: Warm persistent `mantle-iroh-mesh` adapter behind `CaBlobTransportPort`

`src/fleet/mantle_mesh_adapter.rs` implements `CaBlobTransportPort` by maintaining a single warm Iroh `Endpoint` (or connecting to the host's running `mantle serve mesh` daemon) rather than spawning a CLI subprocess per blob:
- Peer connections stay multiplexed over QUIC to allowlisted peers from `/etc/kiln/mantle-cas-peers.json` (`kiln.mantle-cas-peers.v1`).
- Every fetched 16 KiB chunk is verified against `bao_root_blake3` before entering local CAS; any tampered chunk, untrusted peer ID, or exceeded byte/deadline budget aborts immediately with a typed `CaTransportError`.
- The dependency on `mantle-iroh-mesh` is feature-gated (`mantle-iroh-mesh`) so air-gapped and minimal builds keep an identical offline closure.

## Decision 3: Executor-wide output-hash early cutoff and bounded `fleet_memo_crdt` lookup

`crates/lattice-core/src/unified_cas_policy.rs` encodes pure early-cutoff and memoization admission rules:
1. When node `A` executes on changed upstream source inputs and produces an output `BaoBlobRef` whose `bao_root_blake3` matches the prior run's recorded digest for `A`, downstream cacheable nodes `B -> C -> D` whose input projection depends strictly on `A`'s output root resolve as `EarlyCutoffHit` without re-executing.
2. Fleet memo pointers replicate via bounded `fleet_memo_crdt` gossip entries signed with Ed25519 keys pinned in the operator trust policy; unsigned or untrusted entries are dropped fail-closed.
3. Consistent with `src/node_result_cache/iroh_cas_memo.rs`, cache hits and early cutoffs remain strictly advisory and NEVER bypass fresh effect authority, revocation checks, or durable human approval gates.

## Decision 4: Unified zero-trust pre-commit proof mesh

`src/pre_commit_cas.rs` and `src/pre_commit_mesh.rs` store clean node outputs, failure evidence, and `HEAD^{tree}` receipts as `ca://` `BaoBlobRef` pointers inside the unified store, signed via `basalt::ucan::verified` Ed25519 keys and shared across peers over the warm `mantle-iroh-mesh` adapter. Monolithic JSON export bundles remain supported only as explicit offline air-gap export/import views over the same `ca-bao.16k.v1` objects.

## Evidence classes

- Q0: Pure core tests verifying canonical `ca-bao.16k.v1` root identity across operation packs, memo entries, and pre-commit proofs; early-cutoff DAG short-circuiting with mandatory authority-refresh checks; and fail-closed rejection of untrusted CRDT signers or legacy mismatched domains.
- Q1: Multi-node loopback `mantle-iroh-mesh` integration tests demonstrating warm QUIC transfer latency under 10 ms for cached chunks, end-to-end early cutoff across a 4-node DAG when node 1 emits an unchanged `ca://` root, and cross-worktree pre-commit proof reuse without invoking external `mantle` subprocesses.

## Non-claims

- Unifying the CA store and transport proves chunk integrity against `bao_root_blake3` and signer authenticity against pinned Ed25519 public keys; it does not prove semantic soundness of an impure node falsely marked `cacheable = true`.
- Warm QUIC connection pooling reduces transfer latency on reachable LAN/overlay meshes; it does not guarantee transfer latency bounds on congested or partitioned networks.
