# Modularize Core CLI Surface and Extract Domain Apps onto Plugin Ports

## Why

The Lattice codebase currently concentrates ~40 top-level CLI subcommands and multiple bespoke domain workflows inside monolithic files: `src/main.rs` (4,948 lines), `src/pre_commit.rs` (7,351 lines), and `src/workflow_format.rs` (3,333 lines). Core workflow-engine commands (`run`, `plan`, `sim`, `lint`, `replay`) sit side-by-side with specialized domain integrations (pre-commit fleet mesh, Aspen batch rendering, GitHub async CI, Cairn release integration), inflating compile times, onboarding cognitive load, and Octet/Vein structural seam pressure.

Extracting domain applications behind Lattice's own hexagonal plugin and Operation Pack ports—while organizing the public CLI around a cohesive core verb set—makes Lattice eat its own dogfood, enforces one-way file-size and seam ratchets, and accelerates shipping across every upcoming capability.

## What Changes

- Organize the top-level CLI around eight cohesive core verb families (`init`, `check`, `run`, `replay`, `inspect`, `pack`, `fleet`, `ui`) while preserving deterministic hidden compatibility aliases for existing scripted subcommands during the deprecation window. `r[lattice.core_surface.cli_taxonomy]`
- Define a framework-free `DomainPluginPort` / `OperationPackPlugin` boundary in `crates/lattice-core/` so domain apps (pre-commit fleet, Aspen render, GitHub async CI, ChaosControl, Cairn/Mneme) register typed operations and CLI namespaces without coupling to runtime internals. `r[lattice.core_surface.plugin_ports]`
- Decompose `src/main.rs`, `src/pre_commit.rs`, and `src/workflow_format.rs` into focused pure-core and imperative-shell submodules, tightening file-size and structural seam ceilings as one-way ratchets enforced in CI. `r[lattice.core_surface.god_module_ratchet]`
- Migrate the `pre_commit*` subsystem and Aspen render integration onto the plugin boundary with zero regression in existing integration suites and Octet/Vein baseline counts. `r[lattice.core_surface.domain_extraction]`

## Impact

- New: `crates/lattice-core/src/plugin_port.rs`, `src/cli/` (modular command dispatch tree by core verb family), `src/plugins/{mod,pre_commit,render,github_ci,chaoscontrol}.rs`, and structural ratchet tests in `tests/test_structural_ratchets.rs`.
- Changed: `src/main.rs` (reduced to thin entrypoint + clap root), `src/pre_commit.rs` (split into pure policy/planning core + shell adapters), `src/workflow_format.rs` (split into `parse`, `validate`, `export`, `identity` submodules), `scripts/check.rs`, `docs/workflow-domain-boundaries.md`.
- Compatibility: Legacy top-level CLI subcommands remain callable via explicit alias dispatch with structured deprecation notices on `--verbose` until 1.0; wire contracts and persisted `redb` schemas are unchanged.

## Out of Scope

- Removing legacy subcommands before 1.0 or breaking Kiln's pinned CLI invocations (`implementation-attempt`, `model-gateway`, `workflow-exchange`).
- Changing the licensing or build-closure boundary of the optional `compose/` workspace.
