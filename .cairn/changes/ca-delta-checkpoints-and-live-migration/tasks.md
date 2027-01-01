## Phase 1: Pure 16 KiB delta-tree checkpoint core

- [ ] [serial] 1.1 Implement `crates/lattice-core/src/ca_checkpoint_tree.rs` with BLAKE3-sealed `lattice.ca-checkpoint-tree.v1` manifests, sparse 16 KiB dirty-chunk diff/apply logic, `max_delta_chain_depth` compaction bounds, and `unknown`-commit migration refusal. `r[lattice.ca_checkpoint.delta_tree_manifest]` `r[lattice.ca_checkpoint.live_iroh_delta_migration]`
- [ ] [parallel] 1.2 Add Q0 unit tests verifying bit-exact delta diff/restore, chain-depth compaction bounds, fence monotonicity, `unknown`-state refusal, and chunk-tamper detection. `r[lattice.ca_checkpoint.delta_tree_manifest.scenario.roundtrip_and_tamper]`

## Phase 2: Copy-on-write deduplicated forks and Tier 2 disk deltas

- [ ] [serial] 2.1 Implement `src/checkpoint/ca_delta_store.rs` integrating `ca_checkpoint_tree` with `src/checkpoint/{publish,restore}.rs`, copy-on-write reflink materialization, `secret-screen-core` pre-commit scrubbing, and Tier 2 `virtio-blk-raw` sparse delta snapshots in `src/vm_profile/`. `r[lattice.ca_checkpoint.delta_tree_manifest]` `r[lattice.ca_checkpoint.deduplicated_speculative_forks]`
- [ ] [parallel] 2.2 Add integration tests proving 8 parallel speculative forks over a 64 MiB base deduplicate unchanged 16 KiB chunks in the unified CA store. `r[lattice.ca_checkpoint.deduplicated_speculative_forks.scenario.parallel_fork_dedup]`

## Phase 3: Fenced Iroh delta migration and portable remote incident forks

- [ ] [serial] 3.1 Implement fenced cross-host delta migration over `mantle-iroh-mesh` in `src/checkpoint/ca_delta_store.rs` transferring strictly missing dirty 16 KiB chunks and advancing attempt fence tokens atomically. `r[lattice.ca_checkpoint.live_iroh_delta_migration]`
- [ ] [serial] 3.2 Emit Ed25519-signed `lattice.portable-incident.v1` pointers in `runs export-incident` and wire lazy Iroh chunk resolution into `lattice replay --fork`. `r[lattice.ca_checkpoint.portable_incident_fork]`
- [ ] [serial] 3.3 Add loopback 2-host integration tests for dirty-chunk live migration, stale-fence rejection, and lazy remote incident forking, and document the architecture in `docs/ca-delta-checkpoints.md`. `r[lattice.ca_checkpoint.live_iroh_delta_migration.scenario.dirty_chunk_handoff]` `r[lattice.ca_checkpoint.portable_incident_fork.scenario.lazy_remote_fork]`
