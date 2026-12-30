# Concise Workflow Authoring Specification

## ADDED Requirements

### Requirement: Embedded Nickel standard library DSL
r[lattice.concise_authoring.stdlib_dsl] Lattice MUST embed `std/lattice.ncl` with a pinned BLAKE3 identity and expose typed combinators (`shell`, `http`, `file`, `agent`, `pack`, `condition`, `merge`, `saga`) that allow authors to define workflows with named steps, symbolic output references, and omitted canvas coordinates. Unknown fields, unresolved symbolic step references, and incompatible port types MUST fail closed during validation before any run admission.

#### Scenario: Concise pipeline lowers without boilerplate
r[lattice.concise_authoring.stdlib_dsl.scenario.daily_digest]
- GIVEN a three-step shell workflow authored with `std/lattice.ncl` using named steps and symbolic `stdin` wiring without manual integer IDs or `(x, y)` coordinates
- WHEN Lattice evaluates and validates the workflow
- THEN it MUST succeed without requiring inline contract boilerplate, assign deterministic topological coordinates, and pass `shift_left::lint_workflow` with zero errors

#### Scenario: Unknown step reference fails closed
r[lattice.concise_authoring.stdlib_dsl.scenario.unknown_ref]
- GIVEN a concise workflow referencing a symbolic upstream step name or port label that does not exist
- WHEN Lattice lowers and validates the workflow
- THEN lowering MUST fail closed with a typed diagnostic naming the unresolved step or port before any persistence or execution

### Requirement: Canonical lowering equivalence
r[lattice.concise_authoring.canonical_lowering] Lowering a concise `std/lattice.ncl` workflow MUST be pure, deterministic, and independent of ambient clock, environment, or hash-map iteration order. Exporting a lowered workflow with `export --expanded` and re-importing the expanded Nickel MUST produce the bit-for-bit identical `workflow_revision` BLAKE3 digest.

#### Scenario: Round-trip revision stability
r[lattice.concise_authoring.canonical_lowering.scenario.roundtrip]
- GIVEN a valid concise `std/lattice.ncl` workflow
- WHEN Lattice lowers it, exports it with `--expanded`, and re-imports the expanded file
- THEN both imports MUST yield identical normalized node topologies, edge sets, and `workflow_revision` BLAKE3 digests

### Requirement: Direct file execution with interactive ephemeral grants
r[lattice.concise_authoring.direct_run_interactive_grant] `lattice run` MUST accept a `.ncl` file path directly in addition to a saved workflow name. Without an authority profile or `--interactive-grant`, effectful nodes MUST still fail closed with `AuthorityUnavailable`. When `--interactive-grant` is supplied on an interactive TTY, Lattice MUST display the exact sorted grant tuples from `authority inspect`, require explicit operator approval, and bind the minted ephemeral grant strictly to the single `run_id`, exact `workflow_revision`, and bounded finite TTL.

#### Scenario: Interactive TTY approval and denial
r[lattice.concise_authoring.direct_run_interactive_grant.scenario.tty_prompt]
- GIVEN a direct `lattice run ./workflow.ncl --interactive-grant` invocation on an interactive PTY
- WHEN the operator confirms the displayed grant diff
- THEN Lattice MUST execute the workflow with an in-memory grant bound solely to that `run_id` and `workflow_revision` without writing credentials or authority profiles to disk
- AND when the operator declines or closes stdin, Lattice MUST exit non-zero without dispatching any effect

#### Scenario: Non-TTY invocation fails closed
r[lattice.concise_authoring.direct_run_interactive_grant.scenario.non_tty_refusal]
- GIVEN `lattice run ./workflow.ncl --interactive-grant` invoked with non-TTY stdin or stderr
- WHEN authority admission runs
- THEN Lattice MUST fail closed with a typed `NonInteractiveTerminal` refusal before any adapter dispatch

### Requirement: Polyglot authoring SDK bridge
r[lattice.concise_authoring.polyglot_sdk_bridge] Lattice MUST provide thin Python and TypeScript authoring SDKs that emit canonical typed workflow definitions validated by Rust and submit/observe executions exclusively over `lattice-workflow-transport` using `lattice-workflow-contract`. SDK payloads MUST NOT expand authority, carry plaintext credentials, or bypass `shift_left` checks.

#### Scenario: SDK workflow emission validates identically
r[lattice.concise_authoring.polyglot_sdk_bridge.scenario.schema_parity]
- GIVEN equivalent workflows authored via the Python SDK, the TypeScript SDK, and `std/lattice.ncl`
- WHEN each emitted workflow is checked and imported by Lattice
- THEN all three MUST validate cleanly and produce identical normalized graph structures and `workflow_revision` digests
