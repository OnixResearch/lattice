## Phase 1: Embedded `std/lattice.ncl` and pure lowering core

- [ ] [serial] 1.1 Author `builtins/std/lattice.ncl` with typed combinators (`shell`, `http`, `file`, `agent`, `pack`, `condition`, `merge`, `saga`), pin its BLAKE3 digest in `build.rs`, and wire the read-only `std/lattice.ncl` resolver in `src/nickel/`. `r[lattice.concise_authoring.stdlib_dsl]`
- [ ] [serial] 1.2 Implement pure deterministic lowering and topological auto-layout in `src/workflow_format/concise_lowering.rs` with exhaustive typed refusal enums for unresolved references, bad ports, and unknown fields. `r[lattice.concise_authoring.stdlib_dsl]` `r[lattice.concise_authoring.canonical_lowering]`
- [ ] [parallel] 1.3 Add concise workflow examples (including a concise `daily-digest` variant) and Q0 round-trip tests proving identical `workflow_revision` digests across concise import, `export --expanded`, and re-import. `r[lattice.concise_authoring.stdlib_dsl.scenario.daily_digest]` `r[lattice.concise_authoring.stdlib_dsl.scenario.unknown_ref]` `r[lattice.concise_authoring.canonical_lowering.scenario.roundtrip]`

## Phase 2: Direct file execution and interactive ephemeral grants

- [ ] [serial] 2.1 Extend `lattice run` in `src/main.rs` and `src/headless/` to accept `.ncl` file paths directly, staging immutable revision records for run provenance without mutating named catalog slots unless `--save` is passed. `r[lattice.concise_authoring.direct_run_interactive_grant]`
- [ ] [serial] 2.2 Implement `src/headless/interactive_grant.rs` with TTY detection, sorted grant-diff rendering from `authority inspect`, explicit confirmation, bounded TTL enforcement, and single-run in-memory `RunContextProvider` minting. `r[lattice.concise_authoring.direct_run_interactive_grant]`
- [ ] [parallel] 2.3 Add PTY integration tests verifying approval, denial/EOF abort, non-TTY `NonInteractiveTerminal` refusal, and absence of persisted authority artifacts on disk. `r[lattice.concise_authoring.direct_run_interactive_grant.scenario.tty_prompt]` `r[lattice.concise_authoring.direct_run_interactive_grant.scenario.non_tty_refusal]`

## Phase 3: Polyglot Python and TypeScript authoring bridges

- [ ] [parallel] 3.1 Implement the thin Python (`sdks/python/`) and TypeScript (`sdks/typescript/`) authoring libraries emitting canonical typed workflow definitions and speaking `lattice-workflow-contract` over `lattice-workflow-transport`. `r[lattice.concise_authoring.polyglot_sdk_bridge]`
- [ ] [serial] 3.2 Add cross-language parity tests validating that Python, TypeScript, and `std/lattice.ncl` workflows yield identical normalized graphs and `workflow_revision` digests, and update `README.md` and `docs/source-authoring.md`. `r[lattice.concise_authoring.polyglot_sdk_bridge.scenario.schema_parity]`
