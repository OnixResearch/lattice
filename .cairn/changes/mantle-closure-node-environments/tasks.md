## Phase 1: Pure `MantleClosureSpec` model and cache-key framing

- [ ] [serial] 1.1 Implement `crates/lattice-core/src/mantle_env.rs` with typed `MantleClosureSpec`, `MantleEnvironmentReceipt`, automatic `target_platform` capability-tag derivation, scrubbed `PATH` construction, and canonical `closure_digest` cache-key framing. `r[lattice.mantle_env.node_closure_binding]` `r[lattice.mantle_env.deterministic_fleet_cache_key]`
- [ ] [serial] 1.2 Extend `src/workflow_format/` Nickel contracts and `src/operation_pack/ca_plane.rs` / `src/pre_commit_cas.rs` to admit `MantleClosureSpec` and prefer `closure_digest` over heuristic host toolchain probes. `r[lattice.mantle_env.node_closure_binding]` `r[lattice.mantle_env.deterministic_fleet_cache_key]`
- [ ] [parallel] 1.3 Add Q0 unit tests validating `MantleClosureSpec` parsing, platform capability routing, deterministic cross-host cache keys, and scrubbed environment invariants. `r[lattice.mantle_env.node_closure_binding.scenario.platform_tag_routing]` `r[lattice.mantle_env.deterministic_fleet_cache_key.scenario.cross_host_closure_hit]`

## Phase 2: On-demand Iroh closure provisioning

- [ ] [serial] 2.1 Implement `src/fleet/mantle_closure_provisioner.rs` bridging `mantle-store-contract` and `mantle-iroh-mesh::self_populating_store` with bounded chunk/byte/time budgets and atomic scratch cleanup on verification error. `r[lattice.mantle_env.on_demand_iroh_provisioning]`
- [ ] [parallel] 2.2 Add loopback multi-peer integration tests proving cold-worker closure provisioning over Iroh QUIC and fail-closed rejection on corrupted chunks or untrusted peers. `r[lattice.mantle_env.on_demand_iroh_provisioning.scenario.cold_worker_pull]`

## Phase 3: Tier 1 / Tier 2 confined materialization and docs

- [ ] [serial] 3.1 Wire read-only Mantle closure mounting into Tier 1 Landlock (`src/capability/`) and Tier 2 Cloud Hypervisor microVM (`src/vm_profile/`) execution paths and persist `MantleEnvironmentReceipt` on durable attempts. `r[lattice.mantle_env.confined_materialization]`
- [ ] [serial] 3.2 Add Linux confinement and cross-host cache-hit integration tests and document closure authoring and fleet provisioning in `docs/mantle-closure-environments.md`. `r[lattice.mantle_env.confined_materialization.scenario.scrubbed_tier1_exec]` `r[lattice.mantle_env.deterministic_fleet_cache_key.scenario.cross_host_closure_hit]`
