# Design: Ecosystem Migration ("Import & Harden"), MCP/OpenAPI Pack Compiler, and Local-First Web Canvas

## Context

Lattice already ships `src/n8n_json.rs` for bidirectional n8n translation, `src/mcp_server/` for read-only MCP tool exposure, `src/operation_pack/` for content-addressed `Tier0WasmPure` packs, `src/tui/` for terminal graph editing, and `crates/lattice-workflow-contract/` + `transport/` for bounded local workflow exchange.

This design turns those components into a complete adoption funnel while maintaining 100% static/pure parsing, zero arbitrary code execution on import, and zero authority bypass in the Web Canvas.

## Decision 1: Pure static "Import & Harden" translators + structured audit

Every importer under `src/importers/` operates purely on bounded UTF-8 source bytes (`<= MAX_IMPORT_BYTES`), with zero subprocess execution and zero Python/JS `eval`:
- **GitHub Actions** (`.github/workflows/*.yml`): maps jobs, `needs` DAG edges, `strategy.matrix` fan-out, and `${{ secrets.* }}` references into `std/lattice.ncl` + `SecretSpec` refs; flags `${{ github.event.* }}` shell-injection vectors and unpinned action tags (`@main` vs commit SHA).
- **n8n** (refactored from `src/n8n_json.rs`): maps nodes, connections, and credentials into typed nodes + explicit HTTP/agent authority requirements.
- **Argo Workflows** (YAML): maps `dag.tasks`, `withItems`/`withParam` fan-out, and artifacts into `ca://` I/O and matrix nodes.
- **Airflow / LangGraph** (static exported graph JSON / declarative AST subset): extracts nodes, conditional edges, and tool bindings; any dynamic Python construct that cannot be statically lowered emits an explicit typed `UnmappableDynamicConstruct` finding instead of silently dropping logic.

Every import emits two artifacts: (1) a concise `std/lattice.ncl` workflow passing `shift_left::lint_workflow`, and (2) a deterministic `lattice.import-hardening-audit.v1` JSON/Markdown report counting auto-fixed issues and remaining operator review items.

## Decision 2: Deterministic MCP & OpenAPI → `Tier0WasmPure` Operation Pack compiler

`src/operation_pack/schema_compiler/` takes a static MCP `tools/list` JSON schema or OpenAPI 3.0/3.1 document (bounded size, no remote `$ref` network fetches):
1. Pure schema normalizer extracts closed method names, input/output JSON schemas, HTTP endpoint/method templates (for OpenAPI) or MCP tool call intents, and explicit secret-header requirements.
2. Emits a canonical `manifest.ncl` with ASCII-only authoritative text, exact BLAKE3 content identities, explicit resource bounds, and required `non_claims`.
3. Generates a minimal, deterministic, import-free `lattice:operation-pack/operation@1.0.0` Wasm component (pure argument validator + `effect_intents` emitter) that executes in `Tier0WasmPure` and delegates actual HTTP/MCP calls back through Lattice's host broker, effect authority, budget ledger, and cassette recorder.

## Decision 3: Single-binary loopback Web Canvas over `lattice-workflow-transport`

`lattice ui --web` embeds compiled static frontend assets directly into the `lattice` binary (zero external CDN fetches, zero npm/network fetches during `nix flake check`, preserving the anonymous public build closure, and working 100% air-gapped) and binds strictly to `127.0.0.1:<ephemeral_or_configured_port>` (refusing non-loopback bind addresses unless an explicit documented reverse-proxy flag is set, and never claiming multi-tenant auth):
- Every API request and WebSocket/SSE stream requires a per-session 256-bit CSPRNG bearer token printed once on startup (with `Origin` and `Host` header CSRF validation).
- The HTTP handler is a thin adapter translating UI actions strictly into `lattice-workflow-contract` messages sent over `lattice-workflow-transport` (read-only DAG topology, live node progress events, cost/latency flamegraphs, `RunForkDiff` comparison, and explicit identity-bound approval/fork requests).
- The Web UI NEVER opens `redb` directly, NEVER displays raw secret values, and requires exact `workflow_revision` + `grant_tuple` confirmation for interactive runs or approvals.

## Evidence classes

- Q0: Golden fixture tests for GitHub Actions, n8n, Argo, Airflow, and LangGraph importers (both valid translations and negative/injection/unmappable audit findings), deterministic MCP/OpenAPI pack compiler snapshot tests, and CSRF/Origin/token rejection tests for the Web server.
- Q1: End-to-end tests compiling a sample OpenAPI spec into a `Tier0WasmPure` pack and executing it through Lattice's host HTTP broker, plus loopback HTTP/SSE tests exercising DAG view, live event streaming, approval decision, and `--from-node` fork trigger via `lattice-workflow-transport`.

## Non-claims

- Static importers translate the documented declarative subset of each external format and report unmappable dynamic constructs fail-closed; they do not guarantee behavioral equivalence for arbitrary imperative Python/JS scripts.
- `lattice ui --web` is a single-operator local loopback console; it is not an internet-facing multi-tenant SaaS server.
- Compiling an MCP/OpenAPI schema into an Operation Pack enforces schema and authority structure; it does not audit or vouch for the security of the upstream remote API.
