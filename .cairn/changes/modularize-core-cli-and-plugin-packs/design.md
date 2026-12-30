# Design: Modularize Core CLI Surface and Extract Domain Apps onto Plugin Ports

## Context

`AGENTS.md` requires extracting pure domain logic into framework-free Functional Cores behind explicit hexagonal ports/adapters, building domain features as plugins over engine ports, and treating file-size god-module boundaries and structural seams as one-way ratchets. Currently:
- `src/main.rs` spans 4,948 lines mixing argument parsing, store bootstrapping, workflow execution, pre-commit CLI handlers, render commands, and temporal control verbs.
- `src/pre_commit.rs` spans 7,351 lines alongside seven sibling `src/pre_commit_*.rs` files totaling ~700 KB.
- `src/workflow_format.rs` spans 3,333 lines mixing Nickel decoding, validation, formatting, and identity projection.

## Decision 1: Eight-verb public CLI taxonomy with explicit compatibility aliases

The primary `--help` surface exposes eight orthogonal verbs:
- `init` — initialize config, templates, and local workspace
- `check` — static `lint`, `plan`, `sim`, edge-contract validation, and `certify`
- `run` — execute saved or direct `.ncl` workflows
- `replay` — deterministic cassette replay and time-travel node forking
- `inspect` — read-only `authority`, `runs`, `workflows`, `approvals`, `doctor`, and `mcp`
- `pack` — content-addressed Operation Pack authoring, locking, admission, and invocation
- `fleet` — `workflow-exchange serve`, `model-gateway`, `task-queue`, `scheduler`, `webhooks`, `checkpoint`
- `ui` — TUI and embedded local Web Canvas

Existing scripted commands (including Kiln's `implementation-attempt`, `workflow-exchange`, `model-gateway`, `pre-commit`, and `authority`) remain routed via clap aliases (`#[command(hide = true)]` where appropriate) backed by a compile-time exhaustiveness test so zero automation breaks.

## Decision 2: Pure `DomainPluginPort` contract in `lattice-core`

`crates/lattice-core/src/plugin_port.rs` defines a pure descriptor trait (`DomainPluginDescriptor`) specifying:
- Closed plugin identifier and version
- Declared operation contract revisions and requirement profiles
- Pure argument validator and planner hook
- Explicit non-claims

Runtime adapters (`src/plugins/`) implement effect dispatch exclusively through Lattice's existing operation planner, effect authority, durable attempt store, and credential broker. Plugins never receive raw `redb::Database` handles or bypass `RunContextProvider`.

## Decision 3: One-way module-size and seam ratchets

We split the three god-modules into cohesive submodules with explicit pure-core vs. imperative-shell separation:
- `src/main.rs` target ceiling: `<= 400` lines (argument root + dispatch to `src/cli/<verb>/mod.rs`).
- `src/workflow_format/` split into `model.rs`, `decode.rs`, `validate.rs`, `export.rs`, `identity.rs` (each `<= 800` lines).
- `src/pre_commit/` split into `core/` (pure closure/planner/policy) and `shell/` (git/daemon/fleet/mesh I/O), with every file `<= 1,000` lines.

`tests/test_structural_ratchets.rs` asserts the tightened per-file line ceilings and verifies zero new `#[allow(...)]` suppressions are introduced.

## Evidence classes

- Q0: Compile-time CLI alias exhaustiveness tests, structural line-count ratchet tests, and pure `DomainPluginPort` unit tests.
- Q1: Full `scripts/check.rs` and `octet-precommit-check` pass with zero regression in Octet findings and verified parity across all existing CLI integration tests.

## Non-claims

- Plugin registration is compile-time static in this change; dynamic shared-library loading (`dlopen`) remains explicitly forbidden for security and determinism.
- CLI taxonomy cleanup does not alter wire protocol schemas or authority rules.
