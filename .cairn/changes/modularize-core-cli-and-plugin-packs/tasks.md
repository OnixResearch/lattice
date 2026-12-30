## Phase 1: Plugin port contract and CLI modularization

- [ ] [serial] 1.1 Define pure `DomainPluginPort` and closed plugin registry types in `crates/lattice-core/src/plugin_port.rs` with zero I/O dependencies. `r[lattice.core_surface.plugin_ports]`
- [ ] [serial] 1.2 Split `src/main.rs` into `src/cli/{init,check,run,replay,inspect,pack,fleet,ui}/mod.rs` exposing the eight core top-level verbs while keeping explicit compatibility aliases for all legacy subcommands. `r[lattice.core_surface.cli_taxonomy]` `r[lattice.core_surface.god_module_ratchet]`
- [ ] [parallel] 1.3 Add CLI alias exhaustiveness tests verifying `lattice --help` surface and unchanged JSON/exit-code behavior for all legacy commands. `r[lattice.core_surface.cli_taxonomy.scenario.alias_parity]`

## Phase 2: Decompose god-modules and extract domain plugins

- [ ] [parallel] 2.1 Decompose `src/workflow_format.rs` into `src/workflow_format/{mod,model,decode,validate,export,identity}.rs` separating pure validation/identity from Nickel shell I/O. `r[lattice.core_surface.god_module_ratchet]`
- [ ] [parallel] 2.2 Extract `src/pre_commit*.rs`, `src/render/`, `src/github_ci/`, and `src/chaoscontrol/` behind `DomainPluginPort` under `src/plugins/` with pure-core vs. imperative-shell boundaries. `r[lattice.core_surface.domain_extraction]` `r[lattice.core_surface.plugin_ports.scenario.authority_enforced]`

## Phase 3: Enforce ratchets and verify full suite

- [ ] [serial] 3.1 Add `tests/test_structural_ratchets.rs` locking the tightened line-count ceilings and verifying zero new lint suppressions. `r[lattice.core_surface.god_module_ratchet.scenario.ceiling_enforced]`
- [ ] [serial] 3.2 Run `scripts/check.rs` and `octet-precommit-check`, update `docs/workflow-domain-boundaries.md`, and verify full parity across extracted plugin suites. `r[lattice.core_surface.domain_extraction.scenario.parity]`
