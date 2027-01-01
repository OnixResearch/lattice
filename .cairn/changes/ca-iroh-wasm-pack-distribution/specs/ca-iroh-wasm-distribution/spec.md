# Content-Addressed Iroh Wasm Operation Pack Distribution Specification

## ADDED Requirements

### Requirement: Signed content-addressed Wasm pack artifact envelope
r[lattice.ca_wasm_dist.signed_pack_artifact] Lattice MUST represent distributed Wasm Operation Packs and distilled fast-path skills as signed `lattice.ca-wasm-pack.v1` envelopes binding a `ca-bao.16k.v1` `BaoBlobRef`, a `mantle-wasm-consumer-verifier` provenance attestation, a `Tier0WasmPure` zero-import declaration, and an Ed25519 signature from a pinned key.

#### Scenario: Unverified or import-bearing Wasm pack fails admission closed
r[lattice.ca_wasm_dist.signed_pack_artifact.scenario.provenance_and_zero_import_gate]
- GIVEN a `CaWasmPackArtifact` whose `mantle-wasm-consumer-verifier` attestation is invalid, whose signer is unpinned, or whose Wasm component declares a host import
- WHEN a worker attempts to admit the pack
- THEN admission MUST fail closed with a typed verification error before Wasmtime compilation or instantiation

### Requirement: Verified Iroh fetch with strictly local `.cwasm` precompile cache
r[lattice.ca_wasm_dist.verified_iroh_fetch_and_cache] Workers MUST fetch missing portable `.wasm` components over `mantle-iroh-mesh` with per-chunk `ca-bao.16k.v1` verification, never accept precompiled native `.cwasm` binaries over the network, and cache locally compiled modules strictly keyed by `(bao_root_blake3, wasmtime_engine_digest, target_triple, fuel_policy_digest)`.

#### Scenario: Cold worker fetches portable `.wasm` over Iroh and serves warm hits locally
r[lattice.ca_wasm_dist.verified_iroh_fetch_and_cache.scenario.fetch_verify_precompile]
- GIVEN Worker A hosting a verified `CaWasmPackArtifact` and Worker B with an empty Wasm cache
- WHEN Worker B executes a node referencing that pack twice
- THEN the first invocation MUST fetch and Bao-verify the portable `.wasm` over Iroh QUIC, verify Mantle provenance, and compile a local `.cwasm` cache entry
- AND the second invocation MUST hit the local precompiled cache with zero network traffic and zero recompilation

### Requirement: Zero-deploy fleet rollout of distilled `Tier0WasmPure` skills
r[lattice.ca_wasm_dist.zero_deploy_skill_rollout] `lattice pack distill` MUST publish passing distilled `Tier0WasmPure` packs directly to the unified `ca-bao.16k.v1` store and `mantle-iroh-mesh` so allowlisted fleet workers execute newly pinned distilled revisions immediately without daemon restarts or container rebuilds.

#### Scenario: Distilled fast-path pack runs on peer worker without deployment step
r[lattice.ca_wasm_dist.zero_deploy_skill_rollout.scenario.instant_peer_rollout]
- GIVEN `lattice pack distill` publishes a signed `Tier0WasmPure` fast-path pack on Worker A
- WHEN a workflow referencing that pack revision dispatches to Worker B
- THEN Worker B MUST pull, verify, and execute the distilled fast path within its declared confidence and fuel bounds with zero manual installation

### Requirement: Signed `fleet_memo_crdt` revocation and drift-demotion tombstones
r[lattice.ca_wasm_dist.crdt_revocation_and_demotion] Pack revocations and shadow-parity drift demotions MUST propagate across allowlisted peers as bounded, Ed25519-signed `lattice.wasm-pack-tombstone.v1` entries over `mantle-iroh-mesh::fleet_memo_crdt`. Revoked packs MUST fail closed (`PackRevoked`), drift-demoted fast paths MUST route back to the frontier fallback with a durable receipt, and unsigned or unauthorized tombstones MUST be ignored fail-closed.

#### Scenario: Signed drift tombstone demotes fast path across fleet peers
r[lattice.ca_wasm_dist.crdt_revocation_and_demotion.scenario.fleet_drift_demotion]
- GIVEN Worker A and Worker B both executing a distilled `Tier0WasmPure` fast-path pack
- WHEN Worker A's shadow-parity breaker triggers and emits a signed `WasmPackTombstone` over `fleet_memo_crdt`
- THEN Worker B MUST verify the tombstone signature, mark the fast path demoted, and route subsequent invocations to the frontier fallback with a durable receipt
- AND a forged tombstone from an unpinned key MUST be rejected without altering Worker B's routing state
