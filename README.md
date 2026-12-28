# Lattice

Lattice is a graph-native workflow and agent runtime written in Rust. It combines
Nickel workflow definitions, a command-line interface and terminal UI, persistent
execution state, and provider adapters.

Each workflow is a directed acyclic graph. Multi-round agent orchestration links
immutable workflow revisions through explicit budgets and approvals; an agent's
output is not permission to change the graph or expand its authority.

**Source:** [Radicle](https://seed.radicle.garden/z2yGPFsQZsUcFNkiyR4Dkj22BuxnC.git)
· [GitHub mirror](https://github.com/OnixResearch/lattice)

## Current status

Lattice is a pre-1.0 release candidate. The default runtime, public checks, and
release binary build from anonymous HTTPS sources; no SSH key or GitHub write
access is required.

The standalone CLI and TUI accept an explicit local-operator Nickel profile via
the `effect_authority` configuration field. Without one, shell, HTTP, file, and
Agent effects fail closed before credential resolution or adapter dispatch.
Embedders can instead supply their own `RunContextProvider`.
See [Choregraph effect authority](docs/choregraph-effect-authority.md) for exact
workflow inspection, profile authoring, expiry, and file-root configuration.

The optional Tile compose integration lives in the separate
[`compose/`](compose/) workspace. It requires authorized access to the exact Tile
revision and is not part of the default build, public checks, or release
artifact.

The quickstart begins with effect-free import and export. Executing its shell
pipeline requires a reviewed operator profile. The standalone executor selects
the bounded native HTTP/HTTPS client; HTTP effects still require exact authority,
and authorization does not deliver credentials.

## Implemented components

- **Workflow execution:** import and export typed Nickel workflows, execute
  dependency graphs, and bound parallel work with resource limits.
- **Terminal operation:** edit and run workflows in the TUI, or use headless
  commands with machine-readable run summaries. See [TUI authoring](docs/tui-authoring.md)
  for typed editors, validation, and lifecycle behavior.
- **Agents:** use command-backed Pi and Clankers adapters, OpenAI-compatible
  endpoints, or a bounded Animus leaf-agent profile.
- **Durable control:** persist runs, scheduled occurrences, webhook claims,
  approvals, and multi-round orchestration state, with explicit recovery actions.
- **Reusable operations:** inspect, plan, and run typed operation contracts;
  preserve versioned output data; and admit content-addressed operation packs.
- **Consumer integration:** expose a bounded, identity-bound workflow contract
  and Unix-socket exchange without giving consumers Lattice's runtime internals.

## Release and operations

- [Documentation index](docs/README.md)
- [Server deployment](docs/server-deployment.md) and the
  [systemd unit](deploy/systemd/lattice-workflow-exchange.service)
- [Release process](docs/release-process.md) and [changelog](CHANGELOG.md)
- [Security policy](SECURITY.md) and [contribution guide](CONTRIBUTING.md)
- [Go-to-market plan](docs/go-to-market.md)

## Getting started

### Build environment

Use the repository's Nix development shell. It supplies the pinned Rust and
Nickel toolchain and the native build dependencies.

```sh
git clone https://github.com/OnixResearch/lattice.git
cd lattice
nix develop
cargo run --locked -- --help
```

The flake locks exact Cairn `63e503aefc05a225650a8e842ca5bebfdc0260f1`
and Artifact `e41340bec587b6d049b5cc518ec7db925dde84be` revisions from anonymous
HTTPS sources. `Cargo.lock` pins Terrane (`verified-logic`, formerly Trellis)
at `65058ec60d69e405ffd324c44cf9fcba5177d453`; the root manifest patches the
transitive SSH-only Artifact reference to its exact public revision and maps
the transitive Trellis dependency to the public Terrane revision. Other
dependencies still require their locked network sources or existing caches.
Exact sources live in [Cargo.toml](Cargo.toml), [flake.nix](flake.nix), and
their lockfiles; do not substitute sibling checkouts or floating revisions.

The component and asynchronous CI adapters also consume exact native Basalt,
Mantle, hardened-runtime, and Bounded Exec snapshots under
`vendor-cargo-deps/`, with producer revisions and archive selections recorded in
each `SOURCE` or the vendor import notes. Maintain them through the [repository-owned import
procedure](vendor-cargo-deps/README.md), not sibling dependency overrides or
edits to imported source. Local correction cohorts are not remote-publication
evidence. The actual Valence build-service validator is separately locked to
`15e72b5a330b08139ac7c809ac31e7e87f825b22` over anonymous HTTPS; its exact
Artifact dependencies are patched to their public revisions.

### Import and export a workflow

The [daily digest](examples/workflows/daily-digest.ncl) example defines a
three-step shell pipeline over embedded sample records. Importing and exporting
it does not execute those commands or require a model, API key, or external
service.

From the repository root, inside the development shell:

```sh
demo="$(mktemp -d)"
cat > "$demo/config.ncl" <<EOF
{
  data_dir = "$demo/state",
  default_timeout_secs = 60,
  shell = "sh",
}
EOF

cargo run --locked -- --config "$demo/config.ncl" import examples/workflows/daily-digest.ncl
cargo run --locked -- --config "$demo/config.ncl" export daily-digest "$demo/daily-digest.ncl" --expanded
```

`import` validates the workflow and saves it in the selected store. `export
--expanded` writes the materialized workflow as typed Nickel. Source-associated
workflows otherwise require an explicit source archive destination; see
[source-preserving authoring](docs/source-authoring.md). Neither command
runs the workflow.

The configuration uses an absolute `data_dir` so this demo's workflows and run
state do not use your normal store. `--config` selects a configuration file; it
does not relocate state by itself. Keep `$demo` to inspect the run later.

### Execution and run inspection

`run` takes a saved workflow's name, not a file path:

```sh
cargo run --locked -- --config "$demo/config.ncl" run daily-digest --output json
```

Without `effect_authority`, this records a failed run and exits with status 1;
the stored node error is `effect dispatch failed: AuthorityUnavailable`. It does
not run the shell pipeline. Inspect the saved workflow before granting effects:

```sh
cargo run --locked -- --config "$demo/config.ncl" authority inspect daily-digest
```

Inspection prints exact workflow, machine, and policy identities and required
grant tuples. It does not grant authority, change the store, or execute nodes.
Runtime file logs live at `$data_dir/lattice.log` with owner-only permissions on
Unix; pass `--verbose` to select debug-level records.
Follow the [operator-profile steps](docs/choregraph-effect-authority.md#standalone-operator-profile)
to review those requirements, select a finite-lived profile, and rerun the same
command. The same configured provider is used by TUI, scheduler, orchestration,
and approval-resume hosts.

The JSON run summary reports status, completed steps, failures, and cache hits,
not rendered node output. `steps_run` counts every recorded node result,
including skipped dependents after a failure; `completed` and `failures` report
the outcomes.

Use the `run_id` returned by the run summary in place of `RUN_ID`:

```sh
cargo run --locked -- --config "$demo/config.ncl" runs show RUN_ID --output json
```

`runs show` is a read-only, content-omitting report. It exposes execution and
replay metadata without dumping arbitrary workflow text or node output.

A workflow saved from a parameterized workflow-template bundle also takes typed
per-run values, `run NAME --input NAME=VALUE` or `--input-file inputs.json`.
`authority inspect` takes the same inputs and reports the grants of the bound
revision, and `runs show` lists the input names and unsalted identities. The
values are omitted from the output, not hidden: anyone with the catalog can
enumerate low-entropy inputs against those identities. See
[run inputs](docs/workflow-template-bundles.md#run-inputs).

Omit the subcommand to open the TUI in an interactive terminal:

```sh
cargo run --locked -- --config "$demo/config.ncl"
```

For a separate, unused configuration path, `--init` creates the default config,
node templates, and a local `shell-preview` workflow-template bundle. It refuses
to overwrite existing target files. Initialization does not import or run a
workflow. See [workflow-template bundles](docs/workflow-template-bundles.md).

## Workflows and agents

Start with [the workflow examples](examples/README.md) for local shell pipelines,
CSV cleanup, log triage, webhooks, and agent workflows. Inspect each example's
commands, file paths, credentials, and runtime requirements before running it.

Agent setup is explicit:

- [OpenAI-compatible configuration](examples/config/openai-compatible-agent.ncl)
  defines the endpoint, model, output mode, and request limits. The example uses
  a local service; it is not a hosted endpoint supplied by Lattice.
- [Animus configuration](examples/config/animus-agent.ncl) selects a bounded
  leaf-agent loop. Lattice retains workflow effects, credentials, persistence,
  and orchestration authority.
- [Guarded workflow templates](docs/guarded-agent-templates.md) define bounded
  agent rounds with objective checks, progress rules, and operator-controlled
  continuation.
- [Agent evaluation](docs/agent-evaluation.md) provides identity-bound plans,
  bounded drivers, and metadata-only receipts. Live evaluation requires explicit
  target and credential authority.
- [Candidate worker boundary](docs/candidate-worker.md) defines the bounded
  command route, workspace snapshot receipt, clear environment, and explicit
  non-claims for candidate-producing attempts.
- [Orchestration budget usage](docs/orchestration-budget-usage.md) distinguishes
  reservations from measured tokens, duration, and cost, and defines the
  versioned command-worker usage observation contract.

Do not put plaintext credentials in Nickel. Use credential references and the
selected provider's delivery mechanism. A configured model or agent runtime is
required only for workflows that use it; the local quickstart does not.

## Architecture

Lattice owns orchestration and host effects. Choregraph supplies graph admission,
readiness, machine transitions, and bounded replay decisions. Provider adapters
remain outside the pure decision layers.

| Component | Responsibility |
| --- | --- |
| [`lattice`](src/) | CLI, TUI, execution adapters, persistence, retries, triggers, and host effects |
| [`lattice-core`](crates/lattice-core/) | Pure workflow values, expression mapping, control-flow decisions, and schedule identity |
| [`budget-ledger-core`](crates/budget-ledger-core/) | Pure orchestration budget reservation and settlement |
| [`lattice-workflow-contract`](crates/lattice-workflow-contract/) | Bounded consumer requests, observations, and deterministic identities |
| [`lattice-workflow-transport`](crates/lattice-workflow-contract/transport/) | Bounded workflow exchange over Unix sockets |
| [Choregraph](https://seed.radicle.garden/zL2ncTUeASVYwcoGkEXv9JKgGbAF.git) | Graph and machine semantics consumed by Lattice |

The pure core does not open files, spawn processes, access the network or clock,
or own terminal state. See [workflow domain boundaries](docs/workflow-domain-boundaries.md)
for the ownership contract and [vendored source notes](vendor-cargo-deps/README.md)
for import and maintenance procedures.

## Safety and recovery

- **Workflows can cause real effects.** Shell commands and agents run with the
  authority of their configured host environment. Bounded execution and local
  file capabilities are not a sandbox for untrusted workflows.
- **File access is explicit.** Production local-file effects require configured
  `allowed_roots`. Those roots and working directories remain trusted grants.
- **Uncertainty is durable.** A crash or lost observation is not proof of failure
  and does not justify an automatic retry. Use the relevant recovery command;
  explicit retries can duplicate an unobserved effect.
- **Approvals are not execution.** Recording a decision and resuming an exact
  suspended workflow are separate, identity-bound actions.
- **Evidence is scoped.** Local checks and replay facts do not establish external
  exactly-once effects, remote cancellation, arbitrary workflow correctness, or
  production readiness. Optional `animus-secretspec` fixtures likewise do not
  establish host-memory confidentiality, hostile-host resistance, or production
  readiness.

| Topic | Documentation |
| --- | --- |
| Scheduling and crash boundaries | [Storage commit uncertainty](docs/storage-commit-uncertainty.md) |
| Approvals and resume | [Durable workflow approvals](docs/workflow-approvals.md) |
| Multi-round identity and authority | [Orchestration identities](docs/orchestration-identities.md) |
| Concurrent execution | [Bounded ready-frontier dispatch](docs/bounded-ready-frontier.md) |
| Node result reuse | [Bounded DAG node memoization](docs/dag-node-memoization.md) |
| Reusable methods and outputs | [Operation contracts](docs/operation-contracts.md), [operation data](docs/operation-data.md), [operation packs](docs/operation-packs.md) |
| Consumer integration | [Workflow exchange application](docs/workflow-exchange-application.md), [consumer contract](crates/lattice-workflow-contract/README.md) |
| Projected local protocols | [Role-protocol execution](docs/role-protocol-execution.md) |
| Captured source edits and export kinds | [Source authoring](docs/source-authoring.md) |
| Inert typed dependency plans | [Workflow-intent compiler](docs/workflow-intent.md) |
| SecretSpec and SOPS credentials | [SecretSpec credential delivery](docs/secretspec-credentials.md) |
| Opt-in native batch rendering | [Artifact-bound render workflow](docs/render-workflow.md) |

## Development

Run checks from the repository root, using the pinned development shell:

```sh
nix develop
scripts/check.rs
octet-precommit-check
nix flake check -L --option secret-key-files ''
```

`scripts/check.rs` runs operator end-to-end checks, boundary guards, formatting,
Nickel policy typechecks and generated-policy freshness, example and builtin
typechecks, focused checks, tests, Clippy, and specification validation. The
Octet gate rejects new finding IDs outside the reviewed baseline. The Nix
command disables host signing keys only for that check invocation; it does not
change normal package or release signing policy.

The captured graph-construction runtime cannot be qualified inside a Nix build
sandbox, because sandboxed store entries are not root-owned. Run its host-run
qualification on Linux with
`nix run .#construction-runtime-qualification -- NEW_OUTPUT_DIRECTORY`; it
refuses an existing directory and retains the source, expanded graph, exact
commands, results and negative controls there. See
[captured workflow source revisions](docs/source-authoring.md#integration-verification).

`scripts/octet-baseline-migrate.rs` defaults to identity-only migration. Its
explicit `--prune-resolved` mode also removes resolved findings, but cannot grow
the baseline identity count or any complete raw semantic occurrence budget.
Every reference warning ID must already be accepted; colliding descriptions
are checked before deduplication. Both modes require complete successful
reference/current reports with matching tool/compiler/profile/configuration
metadata, and the reference must reproduce the original canonical facts.
Preview first, then use `--execute` to write. Neither mode remaps source owners
or accepts new warning debt.

Build the release package with `nix build .#lattice` and verify
`./result/bin/lattice --version`. The optional compose workspace is checked
separately with `cargo test --manifest-path compose/Cargo.toml --locked`; it
requires authorized Tile source access and is not part of the default checks.

Integration tests that invoke Cairn require `LATTICE_CAIRN_BIN`; the
development shell sets it to the pinned native binary. Running `cargo test`
outside the development shell fails closed instead of using an unrelated
`cairn` from `PATH`. If an existing shell still points at an older store path,
rerun `nix develop` so gate-selection tests use the pinned binary.

Accepted requirements and active changes live in [`.cairn/`](.cairn/). Keep
implementation, examples, and their evidence aligned; generated inventories and
model output are not completion authority. Imported snapshots must be refreshed
through the repository-owned sync scripts, not edited as ordinary local source.

## License

All new Lattice-owned source is licensed under **AGPL-3.0-or-later**, including
the runtime, reusable cores, workflow contract and transport, schemas, fixtures,
templates, documentation, and policy. See [LICENSE](LICENSE) and
[Cargo.toml](Cargo.toml); standalone contract packages also carry the full text.

Previous grants cannot be revoked. Content already received under MIT retains
those rights, including byte-identical content still present in this tree. The
contract and transport packages each retain their attributed historical MIT
notices in a package-local `LICENSE-MIT-HISTORICAL` file; those notices do not
offer MIT for new contributions.
Kiln's immutable imported contract is not refreshed or relicensed by this change.

Imported Rats, Animus, Basalt, Host Control, and TOON snapshots, other third-party
material, exact old dependency pins, and historical receipts retain their own
source-specific terms and identities. The default build closure is anonymously
acquirable; the optional compose workspace and exact old pins retain their own
source-access boundaries.
