# Content-Addressed Wasm Operation Pack and Distilled Skill Distribution over Iroh

## Why

Lattice already vendors `crunch-wasm-component-core` and `mantle-wasm-consumer-verifier` (`Cargo.toml`) to run zero-import Tier 0 Wasmtime Operation Packs (`src/operation_pack/wasm.rs`), and `agent-cost-proofs-and-wasm-distillation` introduces offline mining of deterministic agent fast paths into `Tier0WasmPure` packs. Today, however, Wasm Operation Packs must be pre-installed on each worker's local disk before execution, creating a manual deployment step whenever a new tool pack or distilled fast-path skill is published or demoted.

Publishing Mantle-built Wasm components as `ca-bao.16k.v1` `BaoBlobRef` artifacts verified by `mantle-wasm-consumer-verifier` and distributed over `mantle-iroh-mesh` allows any fleet worker to pull, verify, compile-cache, and run a brand-new Wasm Operation Pack or distilled agent skill in milliseconds with zero container registries, zero manual deployment, and fleet-wide cryptographic revocation on drift.

## What Changes

- Define a signed, content-addressed `CaWasmPackArtifact` (`lattice.ca-wasm-pack.v1`) binding the Wasm component `BaoBlobRef`, `mantle-wasm-consumer-verifier` provenance attestation, declared zero-import capability profile, and Ed25519 signer identity. `r[lattice.ca_wasm_dist.signed_pack_artifact]`
- Add on-demand fleet Wasm pack fetching over `mantle-iroh-mesh` with fail-closed `ca-bao.16k.v1` chunk verification, `mantle-wasm-consumer-verifier` provenance verification, and local content-addressed Wasmtime precompiled module caching (`cwasm` keyed by `(bao_root_blake3, wasmtime_engine_digest, target_triple)`). `r[lattice.ca_wasm_dist.verified_iroh_fetch_and_cache]`
- Distribute distilled `Tier0WasmPure` agent fast-path packs from `lattice pack distill` immediately across allowlisted fleet workers over Iroh QUIC without restarting workers or pushing container images. `r[lattice.ca_wasm_dist.zero_deploy_skill_rollout]`
- Replicate signed fast-path demotion and pack revocation tombstones across the fleet via bounded `mantle-iroh-mesh::fleet_memo_crdt` gossip so a drifted or revoked Wasm pack halts fleet-wide and falls back or fails closed immediately. `r[lattice.ca_wasm_dist.crdt_revocation_and_demotion]`

## Impact

- New: `crates/lattice-core/src/ca_wasm_pack.rs` (pure `CaWasmPackArtifact` schema, provenance policy, precompiled cache-key framing, and signed revocation tombstone state machine), `src/operation_pack/iroh_wasm_loader.rs` (Iroh fetcher, `mantle-wasm-consumer-verifier` gate, and Wasmtime precompiled cache), `docs/ca-iroh-wasm-packs.md`.
- Changed: `src/operation_pack/wasm.rs` and `src/operation_pack/shell/component/bundle.rs` (resolve `ca://` Wasm packs via `iroh_wasm_loader`), `src/operation_pack/distill.rs` (publish distilled packs and emit signed CRDT demotion tombstones on drift breach).
- Compatibility: Local file-backed Wasm Operation Packs continue operating identically; `ca://` remote pack resolution activates explicitly when a pack reference carries a `BaoBlobRef` and trusted verifier policy.

## Out of Scope

- Executing unverified Wasm binaries downloaded from public internet URLs or untrusted signers.
- Sharing host-native precompiled `.cwasm` binaries across peers over the network (only portable verified `.wasm` components travel over Iroh; each host compiles its own local `.cwasm` cache).
- Allowing Wasm Operation Packs to request host syscalls or ambient secrets outside `Tier0WasmPure`.
