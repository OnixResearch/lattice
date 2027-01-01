## Phase 1: Canonical `ca-bao.16k.v1` unification and pure policy core

- [ ] [serial] 1.1 Create `crates/lattice-core/src/unified_cas_policy.rs` encoding pure canonical `BaoBlobRef` key projection, output-hash early-cutoff admission, authority-preservation guards, and bounded signed CRDT memo validation. `r[lattice.mantle_iroh_unify.canonical_bao_store]` `r[lattice.mantle_iroh_unify.executor_early_cutoff]`
- [ ] [serial] 1.2 Remove the duplicate `lattice.bao16k.leaf.v1` Bao implementation in `src/pre_commit_mesh.rs`, migrate `src/pre_commit_cas.rs` and `src/node_result_cache/iroh_cas_memo.rs` onto `onix-ca-bao-core` `BaoBlobRef` storage, and verify zero duplicate Bao domains remain. `r[lattice.mantle_iroh_unify.canonical_bao_store]`
- [ ] [parallel] 1.3 Add Q0 unit tests proving identical `ca-bao.16k.v1` roots across Operation Packs, memo entries, and pre-commit proofs, plus early-cutoff authority-revocation refusal. `r[lattice.mantle_iroh_unify.canonical_bao_store.scenario.cross_subsystem_identity]` `r[lattice.mantle_iroh_unify.executor_early_cutoff.scenario.cutoff_preserves_authority]`

## Phase 2: Warm persistent `mantle-iroh-mesh` adapter

- [ ] [serial] 2.1 Wire an opt-in `mantle-iroh-mesh` Cargo feature referencing vendored `mantle-iroh-mesh` and `mantle-store-contract` without altering the offline public build closure. `r[lattice.mantle_iroh_unify.warm_mesh_transport]`
- [ ] [serial] 2.2 Implement `src/fleet/mantle_mesh_adapter.rs` backed by a warm persistent `UnifiedMeshNode` / `BaoCasStore` connection pool obeying `kiln.mantle-cas-peers.v1` allowlists and bounded transfer limits, retiring per-blob `mantle share` / `mantle pull` subprocess paths on mesh-enabled runs. `r[lattice.mantle_iroh_unify.warm_mesh_transport]`
- [ ] [parallel] 2.3 Add loopback multi-peer integration tests proving warm multiplexed QUIC blob fetches, zero CLI subprocess spawns, and fail-closed untrusted-peer rejection. `r[lattice.mantle_iroh_unify.warm_mesh_transport.scenario.warm_multiplexed_fetch]`

## Phase 3: Executor early cutoff and fleet pre-commit proof mesh

- [ ] [serial] 3.1 Integrate `unified_cas_policy` output-hash early cutoff and Ed25519-verified `fleet_memo_crdt` lookups into `src/engine/executor.rs`. `r[lattice.mantle_iroh_unify.executor_early_cutoff]`
- [ ] [serial] 3.2 Migrate `pre_commit` proof sharing (`cas-share` / `cas-pull` and automatic peer lookup) onto the unified `mantle_mesh_adapter`, add cross-peer integration tests covering signed reuse and forged-signature refusal, and document the unified fabric in `docs/mantle-iroh-unified-cas.md`. `r[lattice.mantle_iroh_unify.fleet_precommit_proof_mesh]` `r[lattice.mantle_iroh_unify.fleet_precommit_proof_mesh.scenario.signed_proof_reuse]`
