# Ecosystem Adoption and Local Web Canvas Specification

## ADDED Requirements

### Requirement: Multi-format static Import and Harden pipeline
r[lattice.ecosystem.import_and_harden] `lattice import --from <github-actions|n8n|argo|airflow|langgraph>` MUST statically parse bounded input files with zero arbitrary code execution, emit a valid `std/lattice.ncl` workflow, and produce a deterministic `lattice.import-hardening-audit.v1` report identifying converted ambient secrets, shell-injection patterns, unbounded retries, cacheable steps, and any unmappable dynamic constructs (reported fail-closed rather than silently dropped).

#### Scenario: GitHub Actions import hardens secrets and flags shell injection
r[lattice.ecosystem.import_and_harden.scenario.github_actions_audit]
- GIVEN a GitHub Actions workflow containing `${{ secrets.API_KEY }}`, an unquoted `${{ github.event.issue.title }}` inside a `run:` shell block, and a `strategy.matrix` job
- WHEN `lattice import --from github-actions` translates the file
- THEN it MUST emit valid `std/lattice.ncl` mapping secrets to `SecretSpec` refs and matrix jobs to Lattice matrix fan-out, and the audit report MUST flag the shell-injection vector with exact line location and zero silent omission

#### Scenario: Unmappable dynamic construct fails closed in audit
r[lattice.ecosystem.import_and_harden.scenario.unmappable_construct]
- GIVEN an Airflow or LangGraph export containing a dynamic runtime Python callback outside the supported declarative subset
- WHEN `lattice import` processes the file
- THEN it MUST never execute Python code, and MUST report a typed `UnmappableDynamicConstruct` finding instead of silently dropping the node or edge

### Requirement: Deterministic MCP and OpenAPI to Operation Pack compiler
r[lattice.ecosystem.schema_to_pack_compiler] `lattice pack compile-schema` MUST deterministically compile static MCP tool schemas and OpenAPI 3.0/3.1 documents (with zero remote `$ref` network fetches) into a valid content-addressed Operation Pack (`manifest.ncl`, typed contracts, declared HTTP/effect grant requirements, and an import-free `Tier0WasmPure` component emitting `effect_intents`) that passes `operation_pack` admission and lock checks.

#### Scenario: OpenAPI spec compiles to admitted Tier 0 Wasm pack
r[lattice.ecosystem.schema_to_pack_compiler.scenario.openapi_pack]
- GIVEN a local OpenAPI 3.1 document defining two typed JSON endpoints with bearer auth
- WHEN `lattice pack compile-schema --from openapi` compiles the spec twice
- THEN both compilations MUST produce bit-for-bit identical `pack_identity` BLAKE3 digests, pass `operation_pack` validation and lock checks, execute argument validation inside `Tier0WasmPure`, and emit typed `effect_intents` routed through Lattice's host HTTP credential broker

### Requirement: Single-binary loopback embedded Web Canvas
r[lattice.ecosystem.local_web_canvas] `lattice ui --web` MUST serve self-contained embedded frontend assets strictly on loopback (`127.0.0.1`) with zero external CDN dependencies, require a per-session 256-bit CSPRNG bearer token plus strict `Host` and `Origin` header validation, and expose DAG visualization, live streaming run progress, cost/latency flamegraphs, approval inbox, interactive grant diffs, and time-travel fork triggers.

#### Scenario: Loopback token and CSRF protection enforced
r[lattice.ecosystem.local_web_canvas.scenario.loopback_security]
- GIVEN a running `lattice ui --web` server
- WHEN a request arrives without the session bearer token or with a cross-origin `Origin` header
- THEN the server MUST reject the request with HTTP 401 or 403 and perform zero state reads or mutations

### Requirement: Strict UI and transport contract parity
r[lattice.ecosystem.ui_contract_parity] The embedded Web Canvas backend MUST interact with Lattice run state exclusively through `lattice-workflow-contract` messages over `lattice-workflow-transport`. It MUST NOT open `redb` directly, emit raw credential bytes, or bypass identity-bound approval or effect-authority admission.

#### Scenario: Web approval and fork actions follow exact contract admission
r[lattice.ecosystem.ui_contract_parity.scenario.contract_only_mutations]
- GIVEN a suspended workflow awaiting approval and a completed cassette run viewed in `lattice ui --web`
- WHEN the operator submits an approval decision or triggers a `--from-node` time-travel fork from the Web Canvas
- THEN the backend MUST forward the exact `workflow_revision`-bound contract request over `lattice-workflow-transport`, enforcing identical authority checks and audit receipts as the CLI and Ratatui TUI
