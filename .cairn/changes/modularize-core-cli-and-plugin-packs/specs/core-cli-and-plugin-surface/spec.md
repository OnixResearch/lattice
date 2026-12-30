# Core CLI and Plugin Surface Specification

## ADDED Requirements

### Requirement: Focused eight-verb public CLI taxonomy
r[lattice.core_surface.cli_taxonomy] Lattice MUST present a focused top-level public CLI consisting of `init`, `check`, `run`, `replay`, `inspect`, `pack`, `fleet`, and `ui`. Every existing scripted top-level subcommand required by operators or Kiln MUST remain callable through an explicit compatibility alias until 1.0 without changing exit codes or JSON output schemas.

#### Scenario: Core help surface and legacy alias parity
r[lattice.core_surface.cli_taxonomy.scenario.alias_parity]
- GIVEN invocations of `lattice --help` and legacy commands (`lattice authority inspect`, `lattice workflow-exchange serve`, `lattice implementation-attempt`, `lattice lint`)
- WHEN clap parses the arguments
- THEN `lattice --help` MUST list only the eight core verb families, and every legacy command MUST route to the identical handler with unchanged JSON schema and exit behavior

### Requirement: Hexagonal domain plugin port
r[lattice.core_surface.plugin_ports] `lattice-core` MUST define a pure, zero-I/O `DomainPluginPort` descriptor contract requiring a closed plugin ID, declared operation contract revisions, deterministic argument validation, and explicit non-claims. Domain plugins MUST execute effects exclusively through Lattice's effect authority, credential broker, and durable attempt store and MUST NOT load dynamic shared libraries.

#### Scenario: Plugin cannot bypass effect authority
r[lattice.core_surface.plugin_ports.scenario.authority_enforced]
- GIVEN a registered domain plugin invoked without an admitted `RunContextProvider`
- WHEN the plugin plans and attempts an effectful operation
- THEN dispatch MUST fail closed with `AuthorityUnavailable` before any host process, file, or network effect

### Requirement: One-way god-module size ratchets
r[lattice.core_surface.god_module_ratchet] `src/main.rs` MUST be reduced to `<= 400` lines, and decomposed submodules of `src/workflow_format/` and `src/pre_commit/` MUST each stay within bounded per-file line ceilings enforced by a repository regression test. No new safety-lint `#[allow(...)]` suppressions MAY be added during decomposition.

#### Scenario: Ratchet test fails on ceiling regression
r[lattice.core_surface.god_module_ratchet.scenario.ceiling_enforced]
- GIVEN the structural ratchet test suite in `tests/test_structural_ratchets.rs`
- WHEN `src/main.rs` or any decomposed submodule is checked against its recorded line ceiling
- THEN every refactored module MUST be at or below its tightened ceiling and introduce zero new forbidden lint suppressions

### Requirement: Domain integrations migrated onto plugin ports
r[lattice.core_surface.domain_extraction] The pre-commit fleet orchestrator, Aspen batch render adapter, GitHub async CI adapter, and ChaosControl runner MUST be isolated under `src/plugins/` behind `DomainPluginPort` with pure planning cores separated from imperative shell adapters.

#### Scenario: Extracted domain plugins preserve behavior
r[lattice.core_surface.domain_extraction.scenario.parity]
- GIVEN the existing pre-commit, render, GitHub CI, and ChaosControl integration test suites
- WHEN executed after plugin extraction
- THEN all suites MUST pass with zero behavioral regressions and zero new Octet baseline findings
