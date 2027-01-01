# Design: Content-Addressed Wasm Operation Pack and Distilled Skill Distribution over Iroh

## Context

Lattice already compiles against vendored `mantle-wasm-consumer-verifier` and `crunch-wasm-component-core`, runs zero-import Wasmtime components in `src/operation_pack/wasm.rs`, and defines distilled `Tier0WasmPure` fast paths and shadow-parity drift breakers in `agent-cost-proofs-and-wasm-distillation`.

Connecting these components to the unified `ca-bao.16k.v1` store and `mantle-iroh-mesh` turns Wasm Operation Packs and distilled agent skills into instant, cryptographically verified fleet artifacts.

## Decision 1: Signed `CaWasmPackArtifact` (`lattice.ca-wasm-pack.v1`)

`crates/lattice-core/src/ca_wasm_pack.rs` defines a strictly validated pack envelope:
- `wasm_blob`: `BaoBlobRef` (`ca-bao.16k.v1`) of the portable Wasm component bytes plus optional peer `iroh_blob_ticket`.
- `mantle_provenance`: attestation validated by `mantle-wasm-consumer-verifier` proving the component was produced by an admitted Mantle build and satisfies the declared zero-import `Tier0WasmPure` interface contract.
- `pack_contract_digest`: BLAKE3 digest of the Operation Pack's input/output `EdgeContractSpec`.
- `signature`: Ed25519 signature over canonical domain-separated fields from an operator-pinned signing key.

Any missing attestation, unpinned signer, contract mismatch, or non-zero-import violation fails closed before Wasmtime compilation.

## Decision 2: Fetch portable `.wasm` over Iroh; precompile `.cwasm` strictly locally

When a worker resolves a `ca://` Wasm pack:
1. Checks its local content-addressed precompiled cache keyed by `(wasm_blob.bao_root_blake3, wasmtime_engine_digest, target_triple, fuel_policy_digest)`. On a warm hit, instantiates in sub-millisecond time.
2. On a miss, fetches the portable `.wasm` component chunks over `mantle-iroh-mesh` from allowlisted peers, verifies every 16 KiB chunk against `bao_root_blake3`, runs `mantle-wasm-consumer-verifier` and Wasmtime import validation, compiles the native `.cwasm` strictly locally (never accepting precompiled machine code over the network), and commits it atomically with `0600` permissions inside a bounded local cache.

## Decision 3: Zero-deploy rollout of distilled `Tier0WasmPure` skills

When `lattice pack distill` produces a passing benchmarked fast-path Wasm component:
1. It ingests the `.wasm` into the unified `ca-bao.16k.v1` store, attaches its `mantle-wasm-consumer-verifier` receipt, signs the `CaWasmPackArtifact`, and publishes its `BaoBlobRef` onto the warm `mantle-iroh-mesh`.
2. Workflow nodes referencing that pinned `pack_digest` immediately pull, verify, and execute it on any worker in the fleet in under 5 ms on warm cache without restarting daemons or rebuilding host images.

## Decision 4: Bounded `fleet_memo_crdt` revocation and drift-demotion tombstones

When either an operator revokes a compromised pack (`lattice pack revoke <bao_root>`) or a worker's shadow-parity drift circuit breaker trips (`Demoted { observed_drift_bps, window_size }`):
1. The worker/operator publishes a compact Ed25519-signed `WasmPackTombstone` (`lattice.wasm-pack-tombstone.v1`) carrying `(bao_root_blake3, reason, monotonic_epoch, signer)` into `mantle-iroh-mesh::fleet_memo_crdt` (bounded capacity with explicit pinned revoker keys).
2. Every peer verifies the tombstone signature before admitting it and immediately marks that `bao_root_blake3` ineligible: revoked packs fail closed (`PackRevoked`), while drift-demoted fast paths automatically fall back to the frontier LLM route with a durable receipt.

## Evidence classes

- Q0: Pure core unit tests for `CaWasmPackArtifact` validation, local `.cwasm` cache-key isolation across engine versions/targets, signed tombstone admission, unauthorized-revoker refusal, and fail-closed rejection on revoked packs.
- Q1: Loopback 2-worker integration tests publishing a Mantle-verified `Tier0WasmPure` Wasm pack on Worker A, pulling and executing it on cold Worker B in under 5 ms on warm invocation, rejecting a tampered or import-bearing Wasm component, and propagating a signed drift-demotion tombstone over `fleet_memo_crdt` so Worker B immediately routes back to the frontier fallback.

## Non-claims

- `mantle-wasm-consumer-verifier` and Wasmtime zero-import checks prove build provenance and sandbox isolation; they do not prove semantic accuracy of a distilled fast path on unseen out-of-distribution inputs.
- CRDT tombstone propagation is eventually consistent across partitioned peers; during a network partition, an isolated worker relies on its own local shadow-parity drift breaker and lease expiration until connectivity resumes.
