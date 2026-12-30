# Design: Concise Workflow DSL, Direct Run with Interactive Grants, and Polyglot Authoring Bridge

## Context

Lattice validates all workflows into `crate::engine::workflow::Workflow` and computes canonical BLAKE3 identities over the normalized Choregraph graph. Today, `examples/workflows/daily-digest.ncl` manually constructs raw `Port`, `Node`, `Edge`, and `NodeConfig` records with explicit integer IDs and canvas positions, and `lattice run` only accepts a previously imported workflow name backed by a pre-authored `effect_authority` profile.

The goal is a 10x reduction in authoring friction and time-to-first-run with zero relaxation of Choregraph admission, `unsafe_code = "forbid"`, or fail-closed effect authority.

## Decision 1: Embedded `std/lattice.ncl` lowers purely into canonical Choregraph IR

`builtins/std/lattice.ncl` is embedded into the `lattice` binary with a compile-time BLAKE3 digest and exposed to `nickel-eval` through an explicit, read-only import resolver (`import "std/lattice.ncl"`). Authors declare a record of named steps using typed constructors (`L.shell`, `L.http`, `L.file`, `L.agent`, `L.pack`, `L.condition`, `L.merge`) and reference upstream outputs by symbolic step name and port label.

Lowering runs in a pure, zero-I/O Rust module (`src/workflow_format/concise_lowering.rs`):
1. Sort step names in deterministic lexicographic order to assign canonical node and port IDs (or preserve explicit IDs when authored in expanded form).
2. Resolve symbolic references into typed `Edge` tuples and validate ports against `NodeKind`.
3. Compute deterministic layered topological coordinates `(x, y)` using `BTreeMap` wave ordering so TUI and Web Canvas graphs render cleanly without hand-written coordinates.
4. Feed the resulting structure into the existing `validate_workflow` and `shift_left::lint_workflow` gates so Rust remains the sole validation authority.

## Decision 2: Direct file execution uses ephemeral staging and single-run interactive grants

When `lattice run <path.ncl>` receives a filesystem path ending in `.ncl` (or explicitly passed via `--file`), Lattice evaluates and validates the workflow in memory without mutating named catalog slots unless `--save` is specified. It persists an immutable revision record in the run store so `runs show` and replay retain exact provenance.

When `--interactive-grant` is passed:
1. Require an interactive TTY (`stdin` and `stderr` are terminals); fail closed with a typed `NonInteractiveTerminal` refusal in pipes or CI.
2. Run the exact `authority inspect` projection to compute the minimal set of `(workflow_revision, machine_identity, policy_identity, grant_tuple)` requirements.
3. Display the exact sorted grants, file roots, network endpoints, and finite TTL (default `300s`, capped at `3600s`).
4. On explicit operator confirmation, mint an in-memory ephemeral `RunContextProvider` bound strictly to that single `run_id` and `workflow_revision`. The grant is never written to disk and expires immediately upon run completion or TTL elapse.

## Decision 3: Polyglot SDKs emit data only and never execute host effects directly

The Python (`lattice-sdk`) and TypeScript (`@onixresearch/lattice-sdk`) packages are thin schema builders with zero ambient runtime privileges:
- Decorators/builders (`@workflow`, `shell_step`, `http_step`, `agent_step`, `pack_step`) produce a canonical JSON/Nickel workflow document adhering to the exact `lattice.workflow-authoring.v1` schema.
- Submission, inspection, and observation cross the existing bounded `lattice-workflow-transport` Unix/vsock boundary using `lattice-workflow-contract` types.
- SDK code cannot mint authority grants, resolve credentials, or bypass `shift_left` validation.

## Evidence classes

- Q0: Pure Rust unit tests and golden Nickel fixtures proving deterministic lowering, canonical `workflow_revision` parity, auto-layout stability, and typed refusals for unknown fields, cycles, and bad symbolic ports.
- Q1: End-to-end PTY integration tests verifying `lattice run <path.ncl> --interactive-grant` on TTY confirmation, denial on `n`/EOF, fail-closed refusal on non-TTY pipes, and round-trip Python/TypeScript SDK emission validated by `lattice check`.

## Non-claims

- Interactive confirmation confirms only that the local TTY operator reviewed the projected grant tuples; it does not sandbox shell commands or prove workflow correctness.
- Polyglot SDKs do not embed a Python or Node.js runtime inside `lattice` or admit JavaScript/Python into `operation_pack` runtimes.
