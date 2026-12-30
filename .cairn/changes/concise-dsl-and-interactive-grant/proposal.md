# Concise Workflow DSL, Direct Run with Interactive Grants, and Polyglot Authoring Bridge

## Why

Authoring a three-step shell pipeline in `examples/workflows/daily-digest.ncl` currently requires 93 lines of Nickel boilerplate: nine inline contract declarations, manual integer node and port identifiers, manual `(x, y)` canvas coordinates, separate foreign-key arrays for `nodes`, `edges`, and `configs`, and blank default fields for every unrelated node kind. Running that workflow further requires creating a separate `config.ncl`, importing into a store, failing with `AuthorityUnavailable`, running `authority inspect`, hand-authoring an operator profile, and re-running.

This onboarding cliff obscures Lattice's fail-closed authority, static verification, and durability advantages during a developer's first five minutes. We can reduce authoring boilerplate by an order of magnitude and allow direct single-command execution while preserving bit-for-bit identical Choregraph graph admission, deterministic workflow revision identities, and fail-closed effect authority.

## What Changes

- Ship an embedded Nickel standard library (`std/lattice.ncl`) providing named nodes, inferred data edges, deterministic automatic layout, and typed node combinators (`shell`, `http`, `file`, `agent`, `pack`, `condition`, `merge`, `saga`) that lower deterministically to canonical Choregraph workflow records. `r[lattice.concise_authoring.stdlib_dsl]`
- Guarantee canonical lowering equivalence so concise DSL workflows and expanded workflow files produce identical validated graph topology, edge contracts, and framed BLAKE3 `workflow_revision` identities. `r[lattice.concise_authoring.canonical_lowering]`
- Add direct file execution (`lattice run <path.ncl>`) and `--interactive-grant` mode, which statically inspects required grants, prints an exact deterministic capability diff, requires explicit TTY confirmation, and mints a single-run, finite-lived, revision-bound ephemeral authority grant without widening ambient host authority. `r[lattice.concise_authoring.direct_run_interactive_grant]`
- Add thin polyglot authoring SDK bridges (Python and TypeScript) that construct typed workflow specs, emit canonical Lattice workflow JSON/Nickel for admission through Rust validation, and invoke runs strictly through `lattice-workflow-transport` without bypassing host effect authority. `r[lattice.concise_authoring.polyglot_sdk_bridge]`

## Impact

- New: `builtins/std/lattice.ncl`, `src/workflow_format/concise_lowering.rs` (pure lowering and deterministic auto-layout core), `src/headless/interactive_grant.rs` (TTY prompt and ephemeral single-run grant issuer), `sdks/python/` and `sdks/typescript/` thin authoring packages, and concise example workflows under `examples/workflows/`.
- Changed: `src/nickel/` (register embedded `std/lattice.ncl` import resolver with pinned content digest), `src/main.rs` (`run` accepts a `.ncl` path or saved workflow name and `--interactive-grant`), `docs/source-authoring.md`, `README.md`.
- Compatibility: Existing expanded `.ncl` workflows and saved store revisions retain exact bytes, schemas, and `workflow_revision` identities. Non-interactive runs remain strictly fail-closed when no authority profile is supplied.

## Out of Scope

- Implicit auto-approval flags in non-interactive CI without a reviewed operator profile (fail-closed policy remains mandatory).
- Executing arbitrary Python or TypeScript host code inside Lattice's pure evaluation core.
- Multi-tenant remote authentication for the polyglot transport bridge.
