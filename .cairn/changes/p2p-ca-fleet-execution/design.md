# Design: Zero-Copy P2P Content-Addressed Fleet Execution over Iroh QUIC

## Context

`src/operation_pack/ca_plane.rs` already implements `ca-bao.16k.v1` Merkle roots via `onix-ca-bao-core`, `BaoBlobRef` with validated `iroh_blob_ticket` fields (`MAX_IROH_TICKET_BYTES = 2048`), bounded `LatticeCaBaoStore`, and Ed25519-signed `VerifiedCacheBundle` import/export. `src/node_result_cache/iroh_cas_memo.rs` already defines the `kiln.mantle-cas-peers.v1` peer allowlist (`iroh://<64 lowercase hex>`, `iroh-only` transport) and output-hash early cutoff semantics. `src/temporal_control/task_queue.rs` already persists capability-tagged `FleetTaskQueue` items with lease heartbeats in `redb`. `.cairn/changes/add-matrix-fanout-and-content-addressed-node-cache/` defines deterministic matrix expansion and local content-addressed node caching.

This design unifies those pieces into a zero-copy, cryptographically verified P2P execution fabric while keeping all pure verification and scheduling policy inside framework-free Rust cores.

## Decision 1: Unified `ca://` node I/O with deterministic spill threshold

`NodeValue` gains an explicit `CaBlob(BaoBlobRef)` variant alongside inline scalars/small JSON. Any node output exceeding a configured explicit `inline_spill_bytes` bound (no implicit default; e.g., 64 KiB) is automatically chunked into `ca-bao.16k.v1` 16 KiB leaves in `LatticeCaBaoStore` and passed downstream strictly as its `ca://<bao_root_blake3>` pointer plus optional peer `iroh_blob_ticket`.

Downstream nodes declare whether they consume a `ca://` ref lazily (streaming verified chunks via `BaoInclusionProof`) or materialized into a `cap-std` confined scratch file. Inline values and `ca://` refs share one canonical BLAKE3 input projection so step-cache keys are identical regardless of whether an input arrived inline or via CAS.

## Decision 2: Pure `CaBlobTransportPort` with fail-closed Iroh QUIC chunk verification

`crates/lattice-core/src/ca_transport_port.rs` defines pure admission rules for remote blob fetches, reusing the existing `kiln.mantle-cas-peers.v1` peer allowlist schema from `src/node_result_cache/iroh_cas_memo.rs` instead of inventing a duplicate peer inventory:
- Peer identity (`iroh://<64 lowercase hex>`) MUST appear in the configured `kiln.mantle-cas-peers.v1` trusted peer allowlist.
- Transfer size (`total_bytes`), chunk count, wall deadline, and concurrency MUST be within explicit positive bounds.
- Every received 16 KiB chunk MUST verify against the expected `bao_root_blake3` before being committed into `LatticeCaBaoStore` or exposed to any node.

`src/fleet/iroh_blob_transport.rs` implements the imperative Iroh QUIC shell adapter behind `CaBlobTransportPort` (gated so the default anonymous public Nix/Cargo build closure remains unaffected when no Iroh peer config is enabled). A corrupted chunk, untrusted peer, expired ticket, or truncated stream aborts immediately, deletes partial scratch state, and returns a typed `CaTransportError` with zero silent fallback to unverified HTTP or ambient filesystem paths. Consistent with `src/node_result_cache/iroh_cas_memo.rs`, verified cache hits remain advisory and NEVER bypass fresh effect authority, revocation, or durable approval gates.

## Decision 3: Capability-tagged matrix fan-out over `FleetTaskQueue`

When a workflow node specifies `matrix` / `map` fan-out over a bounded input array (with explicit `max_fanout` ceiling):
1. Pure expansion emits deterministic indexed child work items keyed by `(workflow_revision, parent_node_id, item_index, input_ca_digest)`.
2. Each work item carries required worker capability tags (e.g., `["gpu:gb10", "arch:arm64"]`) and its `CaStepCache` key.
3. Before enqueuing or dispatching, the coordinator checks local and trusted-peer `CaStepCache` entries; a cryptographically verified hit resolves the child item immediately as `CacheHit` without leasing a remote worker.
4. Remaining items are leased from `FleetTaskQueue` only to workers advertising a superset of required tags, with monotonic lease fence tokens preventing stale-worker result commits.
5. `Merge(All)` waits deterministically in index order (never completion-race order); `Merge(First)` cancels remaining leases explicitly and records terminal receipts.

## Decision 4: Trust boundary for cross-machine `CaStepCache`

Remote cache hits are admitted ONLY when:
1. The step is explicitly declared `cacheable = true` (non-deterministic or side-effecting nodes without deterministic contracts are never auto-cached).
2. The `VerifiedCacheBundle` Ed25519 signature verifies against an operator-pinned trusted signer public key.
3. Every referenced output `BaoBlobRef` is either already present in local CAS or fetched and verified byte-for-byte against its `bao_root_blake3`.

## Evidence classes

- Q0: Pure core unit tests for canonical `ca://` projection, trusted-peer allowlist refusal, `max_fanout` bounds, capability-tag matching, fence-token rejection, and signature/Merkle tamper rejection.
- Q1: Multi-process loopback Iroh QUIC integration tests exercising a 3-worker simulated fleet (GPU + CPU + Wasm tags) running a matrix DAG, verifying zero-copy chunk transfer, corrupted-chunk rejection, and sub-10ms cross-worker cache short-circuiting on a second run.

## Non-claims

- Peer-to-peer verified chunk transfer proves integrity against `bao_root_blake3`, not confidentiality on untrusted networks beyond QUIC TLS transport encryption or correctness of the upstream producer.
- Cross-machine cache hits remain advisory and do not prove external side-effect equivalence for misdeclared impure steps.
