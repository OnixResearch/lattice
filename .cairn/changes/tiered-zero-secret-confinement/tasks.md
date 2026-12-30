## Phase 1: Pure confinement tier model and downgrade guards

- [ ] [serial] 1.1 Define `ConfinementTier`, `ConfinementReceipt`, strict tier-ordering checks, and `ConfinementUnavailable` refusals in `crates/lattice-core/src/confinement.rs`. `r[lattice.confinement.tier_selection]` `r[lattice.confinement.evidence_receipts]`
- [ ] [serial] 1.2 Integrate `ConfinementTier` validation into `src/execution_binding/` and `src/operation/`, requiring explicit `allow_unconfined_host = true` for legacy host shell execution. `r[lattice.confinement.tier_selection]` `r[lattice.confinement.tier_selection.scenario.no_silent_downgrade]`

## Phase 2: Tier 0 Wasmtime default and Tier 1 zero-secret host broker + Landlock

- [ ] [parallel] 2.1 Wire `Tier0WasmPure` workflow-node routing directly onto `src/operation_pack/wasm.rs` (`hardened-wasmtime-runtime`) with zero-import enforcement and intent re-admission. `r[lattice.confinement.tier0_wasm_pure]` `r[lattice.confinement.tier0_wasm_pure.scenario.zero_imports]`
- [ ] [parallel] 2.2 Implement `src/capability/http_credential_broker.rs` injecting host-resolved credentials solely onto admitted URL/method grants with `zeroize` cleanup and `secret-screen-core` response scrubbing. `r[lattice.confinement.tier1_host_broker_landlock]`
- [ ] [serial] 2.3 Implement safe-Rust Linux Landlock + seccomp confinement policy and launcher integration in `src/process/landlock_profile.rs` invoked via `bounded-exec` (zero `unsafe` in workspace; failing closed when kernel support is absent), and add Tier 1 zero-secret + FS denial integration tests. `r[lattice.confinement.tier1_host_broker_landlock]` `r[lattice.confinement.tier1_host_broker_landlock.scenario.zero_secret_broker]`

## Phase 3: Tier 2 microVM workflow-node dispatch, receipts, and GTM alignment

- [ ] [serial] 3.1 Wire `Tier2MicroVmVsock` workflow-node dispatch onto `src/vm_profile/`, `src/model_gateway/`, and `src/workflow_exchange/` with host-authoritative deadlines and zero guest credentials. `r[lattice.confinement.tier2_microvm_vsock]` `r[lattice.confinement.tier2_microvm_vsock.scenario.guest_no_secret]`
- [ ] [serial] 3.2 Persist `ConfinementReceipt` in `src/store/run/`, surface it in `runs show`, write `docs/tiered-confinement.md`, and update `docs/go-to-market.md` with exact per-tier boundaries and non-claims. `r[lattice.confinement.evidence_receipts]` `r[lattice.confinement.evidence_receipts.scenario.inspect_receipt]`
