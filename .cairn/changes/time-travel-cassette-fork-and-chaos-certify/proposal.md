# Git-Style Time-Travel Cassette Forking and Automated Chaos Certification

## Why

Debugging multi-step and agentic workflows in LangGraph, n8n, Airflow, or Temporal is slow and expensive: when step 7 hallucinates, fails a parser check, or hits a transient upstream error, engineers either re-execute steps 1–6 (burning money and minutes) or hand-craft synthetic mocks that drift from real production payloads. Meanwhile, subtle crash-recovery and saga-compensation bugs (such as a process crash between committing `Started` and observing an external HTTP or tool response) rarely surface until production.

Lattice already has the underlying building blocks: `temporal_runtime::cassette` record/replay, `temporal_runtime::saga` and `finally` hooks, `shift_left::sim` deterministic branch exploration, `chaoscontrol` deterministic simulation, and `runs export-incident`. Unifying these into content-addressed `ca://` cassettes, zero-cost node-level time-travel forking (`lattice replay --from-node`), and a single `lattice certify` fault-injection command turns Lattice into a deterministic debugger and pre-deployment proof engine for workflows and agents.

## What Changes

- Upgrade run recording to emit content-addressed `ca://` run cassettes (`lattice.run-cassette.v2`) capturing node inputs/outputs, model requests/responses, authority decisions, and budget settlements with mandatory `secret-screen-core` scrubbing prior to persistence. `r[lattice.time_travel.ca_cassette_recording]`
- Add interactive time-travel node forking (`lattice replay <run_id> --from-node <node_id> [--override ...]`) that replays upstream ancestor nodes strictly from verified cassette entries with zero external side effects, executes live only from the selected node onward under fresh effect authority, and emits a deterministic semantic, output, latency, and budget/cost diff against the parent run. `r[lattice.time_travel.node_fork_and_diff]`
- Add `lattice certify <workflow>` unifying `shift_left::sim` branch enumeration with `chaoscontrol` deterministic fault injection (crash-at-commit-boundary, timeout, HTTP 429/5xx, malformed model JSON, partial fan-out failure) to verify saga compensations, `finally` cleanup guards, and bounded uncertainty handling without touching external systems. `r[lattice.time_travel.chaos_certification]`
- Extend `runs export-incident` to emit a self-contained, secret-scrubbed `ca://` regression cassette and `lattice certify` scenario fixture so any production failure becomes a permanent offline CI gate in one command. `r[lattice.time_travel.incident_to_regression]`

## Impact

- New: `crates/lattice-core/src/replay_fork.rs` (pure DAG ancestor partitioning, fork-lineage identity, and run-diff projection), `src/temporal_runtime/cassette_v2.rs` (`ca://`-backed cassette store with `secret-screen-core` scrubbing), `src/shift_left/certify.rs` (fault-injection campaign planner and saga/recovery invariant evaluator), `docs/time-travel-and-certification.md`.
- Changed: `src/replay.rs` (implement `--from-node` fork execution with separate authority check for live suffix), `src/trust_bridge/incident_export.rs` and `src/shift_left_cli.rs` (attach scrubbed `ca://` regression cassette alongside wire-compatible `lattice.run-incident.v1` `MnemeIncidentPayload` and `SimRegressionFixture`), `src/cli/replay/mod.rs` and `src/cli/check/mod.rs` (`certify` subcommand), `src/chaoscontrol/` (hook workflow fault-injection profiles).
- Compatibility: Existing `cassette.json` v1 files remain readable via explicit v1 decoder; `lattice.run-incident.v1` fields consumed by `kiln-fleet mneme-record-incident --from-chaoscontrol` remain strictly wire-compatible; strict zero-side-effect full replay remains the default when `--from-node` is omitted.

## Out of Scope

- Mutating or overwriting a historical parent run record (forks always create a new `run_id` linked via immutable `parent_run_id` and `fork_node_id`).
- Executing unapproved live effects during `--from-node` replay without explicit effect authority for the live suffix nodes.
- Claiming that bounded fault-injection campaigns mathematically prove absence of bugs in external third-party APIs.
