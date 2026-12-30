# Ecosystem Migration ("Import & Harden"), MCP/OpenAPI Pack Compiler, and Local-First Web Canvas

## Why

Teams stay locked into inferior workflow incumbents (GitHub Actions, n8n, Argo Workflows, Airflow, LangGraph) due to ecosystem gravity: existing workflow definitions, thousands of SaaS/MCP connectors, and browser-based visual observability for mixed platform/AI/product teams. Lattice already has an `n8n` JSON importer (`src/n8n_json.rs`), a read-only MCP stdio server (`src/mcp_server/`), a Ratatui TUI (`src/tui/`), and a versioned consumer contract (`lattice-workflow-contract`).

Turning those footholds into a zero-friction migration and ecosystem engine—an **Import & Harden** converter with instant security/reliability diagnostics, an **MCP/OpenAPI → Wasm Operation Pack compiler**, and a **single-binary loopback Web Canvas (`lattice ui`)** over `lattice-workflow-transport`—removes the remaining adoption barriers without introducing any SaaS control plane or weakening fail-closed invariants.

## What Changes

- Expand `src/n8n_json.rs` into a multi-format **Import & Harden** pipeline (`lattice import --from github-actions | n8n | argo | airflow | langgraph`) that translates external workflow definitions into concise `std/lattice.ncl` Nickel while outputting a deterministic **Security & Reliability Audit Report** (ambient secrets converted to `SecretSpec` refs, shell-injection patterns flagged, unbounded retries capped, cacheable pure steps identified, unmappable constructs reported fail-closed). `r[lattice.ecosystem.import_and_harden]`
- Add an **MCP Tool Schema & OpenAPI → Wasmtime Operation Pack Compiler** (`lattice pack compile-schema`) that deterministically generates a content-addressed `manifest.ncl`, typed `operation-contracts`, closed argument validators, HTTP grant requirements, and a `Tier0WasmPure` request-builder/response-parser component emitting pure `effect_intents`. `r[lattice.ecosystem.schema_to_pack_compiler]`
- Add a **Single-Binary Embedded Local-First Web Canvas** (`lattice ui --web`) served strictly on loopback (`127.0.0.1` with per-session CSPRNG bearer token, zero internet exposure by default) speaking exclusively over `lattice-workflow-transport` / `lattice-workflow-contract` to render live DAG topologies, streaming node logs, time-travel fork triggers, approval inbox actions, cost/latency flamegraphs, and interactive authority grant diffs. `r[lattice.ecosystem.local_web_canvas]`
- Guarantee strict **Transport & Authority Parity** between the Ratatui TUI, CLI, and embedded Web Canvas so the Web UI holds zero privileged direct `redb` access and every mutation (approvals, interactive grants, fork replays) passes through the identical identity-bound admission layer. `r[lattice.ecosystem.ui_contract_parity]`

## Impact

- New: `src/importers/{mod,github_actions,argo,airflow,langgraph,audit}.rs` (pure parsers + security/reliability audit emitter alongside refactored `n8n.rs`), `src/operation_pack/schema_compiler/{mod,mcp,openapi,codegen}.rs`, `src/web_ui/{mod,server,assets,api}.rs` (static embedded assets + loopback transport bridge), `docs/ecosystem-migration-and-web-ui.md`.
- Changed: `src/n8n_json.rs` (moved/integrated under `src/importers/n8n.rs`), `src/cli/pack/mod.rs`, `src/cli/ui/mod.rs`, `crates/lattice-workflow-contract/` (add read-only flamegraph and fork-trigger contract messages where needed).
- Compatibility: Existing `import-n8n` / `export-n8n` CLI commands remain intact via compatibility alias; Web UI is strictly opt-in (`lattice ui --web`) and adds zero daemon listeners to headless `lattice run` or `workflow-exchange serve`.

## Out of Scope

- Hosting a multi-tenant cloud SaaS control plane, public internet TLS termination, or OAuth login flows inside `lattice ui`.
- Executing untrusted Python ASTs during Airflow or LangGraph import (importers perform static structural/JSON/YAML/AST parsing only, never `exec`/`eval`).
- Auto-granting authority to imported workflows or compiled MCP/OpenAPI packs without operator review.
