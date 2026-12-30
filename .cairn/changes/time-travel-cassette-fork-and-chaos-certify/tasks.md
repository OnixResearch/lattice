## Phase 1: Pure fork-partitioning core and `ca://` scrubbed cassettes

- [ ] [serial] 1.1 Implement pure DAG ancestor/suffix partitioning, `ForkLineage` BLAKE3 identity framing, and deterministic `RunForkDiff` in `crates/lattice-core/src/replay_fork.rs`. `r[lattice.time_travel.node_fork_and_diff]`
- [ ] [serial] 1.2 Implement `lattice.run-cassette.v2` in `src/temporal_runtime/cassette_v2.rs` storing payloads as `ca://` `BaoBlobRef` entries with mandatory `secret-screen-core` scrubbing and backward-compatible v1 reading. `r[lattice.time_travel.ca_cassette_recording]`
- [ ] [parallel] 1.3 Add Q0 unit tests for cassette secret scrubbing, Bao digest verification, ancestor/suffix partitioning, and deterministic `RunForkDiff` formatting. `r[lattice.time_travel.ca_cassette_recording.scenario.scrub_and_verify]` `r[lattice.time_travel.node_fork_and_diff.scenario.tampered_prefix]`

## Phase 2: Interactive `--from-node` time-travel replay

- [ ] [serial] 2.1 Wire `lattice replay <run_id> --from-node <node_id> [--override ...]` in `src/replay.rs` and `src/cli/replay/mod.rs`, enforcing zero effects in the ancestor prefix and suffix-scoped effect authority for live nodes. `r[lattice.time_travel.node_fork_and_diff]`
- [ ] [parallel] 2.2 Add end-to-end integration tests proving zero upstream side effects on mid-graph fork, immutable parent run preservation, and fail-closed abort on tampered prefix cassettes. `r[lattice.time_travel.node_fork_and_diff.scenario.mid_graph_fork]` `r[lattice.time_travel.node_fork_and_diff.scenario.tampered_prefix]`

## Phase 3: Unified `lattice certify` and incident-to-regression pipeline

- [ ] [serial] 3.1 Implement `src/shift_left/certify.rs` unifying `shift_left::sim` branch enumeration with seeded `chaoscontrol` fault injection (commit-boundary crashes, timeouts, transport/JSON errors, budget exhaustion) and expose `lattice check certify` / `lattice certify`. `r[lattice.time_travel.chaos_certification]`
- [ ] [serial] 3.2 Upgrade `src/trust_bridge/incident_export.rs` and `src/shift_left_cli.rs` (`runs export-incident`) to emit self-contained scrubbed `ca://` regression bundles alongside wire-compatible `lattice.run-incident.v1` payloads runnable offline via `lattice replay` and `lattice certify`, add reproducible CI tests, and document in `docs/time-travel-and-certification.md`. `r[lattice.time_travel.chaos_certification.scenario.saga_fault_witness]` `r[lattice.time_travel.incident_to_regression]` `r[lattice.time_travel.incident_to_regression.scenario.hermetic_replay]`
