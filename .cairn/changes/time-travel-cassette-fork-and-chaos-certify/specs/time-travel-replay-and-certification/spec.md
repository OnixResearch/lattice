# Time-Travel Replay and Certification Specification

## ADDED Requirements

### Requirement: Content-addressed scrubbed run cassettes
r[lattice.time_travel.ca_cassette_recording] Lattice MUST support recording runs as `lattice.run-cassette.v2` manifests referencing `ca://` `BaoBlobRef` payloads in `LatticeCaBaoStore` for node outputs, model exchanges, authority decisions, and budget settlements. Every persisted cassette byte MUST pass through `secret-screen-core` scrubbing prior to storage.

#### Scenario: Secret scrubbing and Bao integrity on cassette capture
r[lattice.time_travel.ca_cassette_recording.scenario.scrub_and_verify]
- GIVEN a run whose node output echoes a configured secret value and produces a multi-chunk payload
- WHEN Lattice records the `lattice.run-cassette.v2` cassette
- THEN the persisted `ca://` payload MUST NOT contain the raw secret bytes, and verifying the cassette MUST validate every referenced `bao_root_blake3` digest

### Requirement: Zero-cost time-travel node forking and diffing
r[lattice.time_travel.node_fork_and_diff] `lattice replay <run_id> --from-node <node_id>` MUST partition the workflow DAG into a strictly cassette-replayed ancestor prefix and a live suffix starting at `<node_id>`. Ancestor nodes MUST NOT execute host effects, live suffix nodes MUST require explicit effect authority, a missing or tampered ancestor cassette entry MUST fail closed before any execution, and the completed fork MUST emit a deterministic `RunForkDiff` against the parent run without mutating parent run history.

#### Scenario: Forking from a mid-graph node replays ancestors with zero side effects
r[lattice.time_travel.node_fork_and_diff.scenario.mid_graph_fork]
- GIVEN a completed 4-node DAG recorded into a `lattice.run-cassette.v2` cassette
- WHEN the operator runs `lattice replay <run_id> --from-node node_3 --override ...` with effect authority scoped only to nodes 3 and 4
- THEN nodes 1 and 2 MUST execute zero subprocesses or network calls, nodes 3 and 4 MUST execute live using the verified cassette outputs of nodes 1 and 2, the parent run record MUST remain immutable, and Lattice MUST output a deterministic `RunForkDiff` reporting status, output, and cost deltas

#### Scenario: Tampered ancestor cassette fails closed before live suffix
r[lattice.time_travel.node_fork_and_diff.scenario.tampered_prefix]
- GIVEN a `lattice.run-cassette.v2` cassette where an ancestor node's `ca://` blob digest has been corrupted
- WHEN `lattice replay <run_id> --from-node node_3` is invoked
- THEN replay MUST fail closed with a typed cassette integrity error before authorizing or executing any live suffix node

### Requirement: Unified deterministic chaos certification
r[lattice.time_travel.chaos_certification] `lattice certify <workflow> --seed <u64>` MUST deterministically execute a bounded fault-injection campaign combining `shift_left::sim` branch enumeration and `chaoscontrol` fault schedules (commit-boundary crashes, timeouts, transport errors, malformed agent JSON, and budget exhaustion) with zero external host effects. Any violated saga compensation, skipped `finally` guard, or illegal automatic retry of an `unknown` state MUST cause `lattice certify` to fail closed with a non-zero exit code and reproducible witness.

#### Scenario: Certification catches broken saga compensation deterministically
r[lattice.time_travel.chaos_certification.scenario.saga_fault_witness]
- GIVEN a workflow with a multi-step side-effecting sequence whose saga compensation omits rollback for step 1 on step 2 failure
- WHEN `lattice certify` runs twice with the same `--seed`
- THEN both runs MUST fail with the bit-for-bit identical fault witness identifying the uncompensated step and exact failure injection point

### Requirement: Production incident to offline regression export
r[lattice.time_travel.incident_to_regression] `runs export-incident <run_id>` MUST export a self-contained, secret-scrubbed `ca://` regression cassette alongside a runnable `lattice certify` fixture so failed production runs can be replayed hermetically in CI without live credentials or external endpoints.

#### Scenario: Exported incident replays offline in CI
r[lattice.time_travel.incident_to_regression.scenario.hermetic_replay]
- GIVEN a failed persisted run containing a transient upstream error
- WHEN `runs export-incident` exports the regression bundle and CI executes `lattice replay` / `lattice certify` against it in an air-gapped environment with no credentials
- THEN the exported bundle MUST reproduce the exact failure state deterministically with zero external network calls
