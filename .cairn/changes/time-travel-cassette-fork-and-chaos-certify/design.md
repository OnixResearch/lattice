# Design: Git-Style Time-Travel Cassette Forking and Automated Chaos Certification

## Context

`src/temporal_runtime/cassette.rs` already records and cryptographically verifies deterministic cassettes, `src/temporal_runtime/saga.rs` and `hooks.rs` enforce saga compensations and `finally` guards, `src/shift_left/sim.rs` enumerates reachable workflow branches without executing subprocesses, and `src/chaoscontrol/` integrates deterministic simulation campaigns.

Today these capabilities are disconnected: cassettes store inline JSON with fixed byte caps instead of `ca://` Bao refs, replay is all-or-nothing (no live suffix fork from node `K`), and `sim` does not inject storage-commit or transport faults to exercise saga rollback paths.

## Decision 1: Pure ancestor-partitioning and fork-lineage core

`crates/lattice-core/src/replay_fork.rs` computes the exact execution partition given `(Workflow, fork_node_id, overrides)`:
- `ReplayPrefix`: all strict topological ancestors of `fork_node_id` whose inputs are unaffected by overrides. Every node in `ReplayPrefix` MUST resolve exclusively from verified `ca://` cassette entries; if any ancestor cassette entry is missing or fails BLAKE3/Bao verification, the fork fails closed before executing any node.
- `LiveSuffix`: `fork_node_id` plus all topological descendants reachable from it. `LiveSuffix` nodes require an explicit, fresh effect-authority check covering ONLY the live suffix (never re-authorizing or re-executing `ReplayPrefix` effects).
- `ForkLineage`: records `(parent_run_id, parent_workflow_revision, fork_node_id, override_digest)` using domain-separated BLAKE3 framing so every fork is traceable like a Git commit.

## Decision 2: `ca://`-backed scrubbed cassettes (`lattice.run-cassette.v2`)

Every cassette entry stores `BaoBlobRef` pointers into `LatticeCaBaoStore` for large stdout/stderr/model bodies rather than truncating or duplicating megabytes of JSON. Before writing any byte to CAS or cassette manifests, payloads pass through `secret-screen-core` scrubbing; if a configured credential value is detected in an output, it is replaced with a deterministic `[REDACTED:<digest_prefix>]` marker and flagged in the receipt.

## Decision 3: Deterministic run diff (`parent` vs `fork`)

After a forked run finishes, a pure differ in `crates/lattice-core/src/replay_fork.rs` produces a structured `RunForkDiff`:
- Per-node status changes (`CacheReplayed`, `UnchangedOutput`, `ChangedOutput`, `NewlyFailed`, `NewlySucceeded`).
- Semantic JSON/text output diffs for `LiveSuffix` nodes (content-omitting by default in safe metadata reports; explicit `--show-diff` for local operator inspection).
- Exact delta in `budget-ledger-core` tokens, USD cost, and wall-time milliseconds, including explicit `saved_by_cassette_prefix` accounting.

## Decision 4: Unified `lattice certify <workflow>` fault-injection harness

`src/shift_left/certify.rs` compiles a workflow into a bounded, deterministic fault matrix using an explicit PRNG seed (`--seed`, never ambient randomness):
- **Storage-commit uncertainty faults**: crash immediately after `Started` commit and before terminal persistence, asserting that recovery refuses automatic duplicate retry and preserves `unknown` state.
- **Transient & terminal node faults**: inject timeouts, non-zero exit codes, HTTP 429/500, and malformed schema responses on every fallible node, asserting that declared `saga` compensations execute in reverse topological order and `finally` hooks always run.
- **Branch & budget stress**: combine `shift_left::sim` branch decisions with budget-exhaustion faults to prove fail-closed stopping before exceeding `budget-ledger-core` ceilings.

Output is a deterministic `lattice.certification-report.v1` JSON artifact with seed, tested fault matrix, invariant verdicts, and explicit non-claims.

## Evidence classes

- Q0: Pure unit tests for DAG prefix/suffix partitioning, tampered-cassette fail-closed refusal, secret scrubbing, deterministic `RunForkDiff`, and fault-matrix seed reproducibility.
- Q1: End-to-end integration tests running a multi-node workflow, forking from node 3 with an overridden prompt/arg (verifying nodes 1–2 execute 0 subprocesses/HTTP calls), exporting a failed run via `runs export-incident`, and verifying `lattice certify` catches an intentionally broken saga compensation.

## Non-claims

- Passing `lattice certify` proves that the workflow satisfies tested recovery, saga, and budget invariants under the bounded synthetic fault matrix for the given seed; it does not prove correctness of external services or arbitrary unobserved fault modes.
- Secret scrubbing reduces accidental leakage into cassettes using known patterns and configured credential values, but does not establish formal information-flow non-interference.
