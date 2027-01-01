## Phase 1: Pure `CaWasmPackArtifact` and tombstone state machine

- [ ] [serial] 1.1 Implement `crates/lattice-core/src/ca_wasm_pack.rs` defining `lattice.ca-wasm-pack.v1`, `lattice.wasm-pack-tombstone.v1`, local `.cwasm` cache-key framing, and signed revocation/demotion admission rules. `r[lattice.ca_wasm_dist.signed_pack_artifact]` `r[lattice.ca_wasm_dist.crdt_revocation_and_demotion]`
- [ ] [parallel] 1.2 Add Q0 unit tests verifying artifact signature/provenance checks, cache-key isolation across engine digests and target triples, and authorized vs forged tombstone handling. `r[lattice.ca_wasm_dist.signed_pack_artifact.scenario.provenance_and_zero_import_gate]`

## Phase 2: Iroh Wasm pack loader and local Wasmtime precompile cache

- [ ] [serial] 2.1 Implement `src/operation_pack/iroh_wasm_loader.rs` integrating `mantle-iroh-mesh` fetching, `onix-ca-bao-core` verification, `mantle-wasm-consumer-verifier` provenance checks, and bounded local `.cwasm` precompile caching (strictly refusing remote precompiled machine code). `r[lattice.ca_wasm_dist.verified_iroh_fetch_and_cache]`
- [ ] [serial] 2.2 Wire `iroh_wasm_loader` into `src/operation_pack/wasm.rs` and `src/operation_pack/shell/component/bundle.rs`. `r[lattice.ca_wasm_dist.verified_iroh_fetch_and_cache]`
- [ ] [parallel] 2.3 Add loopback 2-worker integration tests verifying cold Iroh `.wasm` fetch, provenance/import rejection, and zero-network warm `.cwasm` execution. `r[lattice.ca_wasm_dist.verified_iroh_fetch_and_cache.scenario.fetch_verify_precompile]`

## Phase 3: Zero-deploy distilled rollout and CRDT fleet demotion

- [ ] [serial] 3.1 Wire `src/operation_pack/distill.rs` to publish signed `CaWasmPackArtifact` bundles over `mantle-iroh-mesh` and broadcast signed `WasmPackTombstone` entries via `fleet_memo_crdt` on revocation or shadow-parity drift breach. `r[lattice.ca_wasm_dist.zero_deploy_skill_rollout]` `r[lattice.ca_wasm_dist.crdt_revocation_and_demotion]`
- [ ] [serial] 3.2 Add multi-worker integration tests proving zero-deploy peer execution of a distilled pack and fleet-wide CRDT drift demotion (plus forged-tombstone rejection), and document operations in `docs/ca-iroh-wasm-packs.md`. `r[lattice.ca_wasm_dist.zero_deploy_skill_rollout.scenario.instant_peer_rollout]` `r[lattice.ca_wasm_dist.crdt_revocation_and_demotion.scenario.fleet_drift_demotion]`
