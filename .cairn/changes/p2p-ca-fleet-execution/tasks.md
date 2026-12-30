## Phase 1: Pure `ca://` node I/O and transport admission core

- [ ] [serial] 1.1 Define `CaBlobTransportPort`, `kiln.mantle-cas-peers.v1`-aligned trusted-peer allowlist policy, transfer bounds, and typed `CaTransportError` in `crates/lattice-core/src/ca_transport_port.rs`, bridging `src/node_result_cache/iroh_cas_memo.rs`. `r[lattice.p2p_ca_fleet.iroh_quic_transport]`
- [ ] [serial] 1.2 Add `NodeValue::CaBlob(BaoBlobRef)` and deterministic `inline_spill_bytes` framing in `src/engine/ca_io.rs` backed by `LatticeCaBaoStore` (`ca-bao.16k.v1`). `r[lattice.p2p_ca_fleet.ca_node_io]`
- [ ] [parallel] 1.3 Add Q0 unit tests covering spill threshold boundaries, canonical input-digest equivalence between inline and `ca://` values, and untrusted-peer/corrupted-chunk refusals. `r[lattice.p2p_ca_fleet.ca_node_io.scenario.spill_and_verify]` `r[lattice.p2p_ca_fleet.iroh_quic_transport.scenario.fail_closed]`

## Phase 2: Live Iroh QUIC transport and cross-machine `CaStepCache`

- [ ] [serial] 2.1 Implement the Iroh QUIC chunk streamer in `src/fleet/iroh_blob_transport.rs` with incremental 16 KiB `onix-ca-bao-core` verification, strict byte/time limits, and zero partial-write leakage. `r[lattice.p2p_ca_fleet.iroh_quic_transport]`
- [ ] [serial] 2.2 Integrate `CaStepCache` lookup and Ed25519-signed `VerifiedCacheBundle` verification into `src/engine/executor.rs` for explicitly `cacheable = true` DAG nodes. `r[lattice.p2p_ca_fleet.cross_machine_step_cache]`
- [ ] [parallel] 2.3 Add loopback multi-process integration tests verifying Iroh QUIC blob transfer, tampered-chunk fail-closed rejection, and signed cross-worker cache short-circuiting. `r[lattice.p2p_ca_fleet.iroh_quic_transport.scenario.fail_closed]` `r[lattice.p2p_ca_fleet.cross_machine_step_cache.scenario.signed_hit]`

## Phase 3: Capability-tagged dynamic matrix dispatch and documentation

- [ ] [serial] 3.1 Implement bounded `matrix`/`map` fan-out dispatch over `FleetTaskQueue` in `src/engine/matrix_fleet.rs` with capability-tag matching, monotonic lease fence tokens, and deterministic `Merge(All)` / `Merge(First)` joins. `r[lattice.p2p_ca_fleet.capability_matrix_dispatch]`
- [ ] [serial] 3.2 Add 3-worker heterogeneous fleet integration tests covering capability routing, stale-fence rejection, and deterministic join ordering, and document the fabric in `docs/p2p-ca-fleet-execution.md`. `r[lattice.p2p_ca_fleet.capability_matrix_dispatch.scenario.capability_and_fence]`
