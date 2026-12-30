## Phase 1: Multi-format "Import & Harden" translators and audit engine

- [ ] [serial] 1.1 Refactor `src/n8n_json.rs` into `src/importers/{mod,n8n,audit}.rs` with shared `lattice.import-hardening-audit.v1` schema and bounded static-input caps. `r[lattice.ecosystem.import_and_harden]`
- [ ] [parallel] 1.2 Implement static pure importers for GitHub Actions, Argo Workflows, and Airflow/LangGraph declarative subsets under `src/importers/{github_actions,argo,airflow,langgraph}.rs` targeting `std/lattice.ncl`. `r[lattice.ecosystem.import_and_harden]`
- [ ] [parallel] 1.3 Add golden fixture tests covering secret hardening, shell-injection detection, matrix mapping, and fail-closed `UnmappableDynamicConstruct` reporting. `r[lattice.ecosystem.import_and_harden.scenario.github_actions_audit]` `r[lattice.ecosystem.import_and_harden.scenario.unmappable_construct]`

## Phase 2: MCP and OpenAPI to Operation Pack compiler

- [ ] [serial] 2.1 Implement pure schema normalization and deterministic `manifest.ncl` + `Tier0WasmPure` component codegen in `src/operation_pack/schema_compiler/{mod,mcp,openapi,codegen}.rs` (rejecting remote `$ref` fetches). `r[lattice.ecosystem.schema_to_pack_compiler]`
- [ ] [serial] 2.2 Wire `lattice pack compile-schema` in `src/cli/pack/mod.rs` and add Q1 tests proving bit-identical `pack_identity` digests, clean `operation_pack` admission/lock, and host-brokered `effect_intents` dispatch. `r[lattice.ecosystem.schema_to_pack_compiler.scenario.openapi_pack]`

## Phase 3: Single-binary loopback Web Canvas over `lattice-workflow-transport`

- [ ] [serial] 3.1 Extend `crates/lattice-workflow-contract/` with read-only flamegraph/diff projections and identity-bound fork-trigger messages if not yet present, keeping full v1 backward compatibility. `r[lattice.ecosystem.ui_contract_parity]`
- [ ] [serial] 3.2 Implement `src/web_ui/{mod,server,api,assets}.rs` serving embedded zero-CDN assets strictly on `127.0.0.1` with per-session CSPRNG bearer token, `Host`/`Origin` validation, and transport-only delegation over `lattice-workflow-transport`. `r[lattice.ecosystem.local_web_canvas]` `r[lattice.ecosystem.ui_contract_parity]`
- [ ] [serial] 3.3 Add loopback HTTP/SSE security and end-to-end parity tests covering 401/403 token/CSRF refusal, live DAG streaming, approval submission, and time-travel fork triggers, and document in `docs/ecosystem-migration-and-web-ui.md`. `r[lattice.ecosystem.local_web_canvas.scenario.loopback_security]` `r[lattice.ecosystem.ui_contract_parity.scenario.contract_only_mutations]`
