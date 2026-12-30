# Static Agent Cost Proofs, Hermetic Eval Promotion Gates, and Fast-Path Wasm Distillation

## Why

Production AI-agent frameworks (LangGraph, CrewAI, AutoGen, n8n AI nodes) fail teams in three compounding ways: runaway token spend with no pre-execution upper bound, prompt/model regressions evaluated ad-hoc against live non-deterministic traffic, and permanently paying frontier-LLM latency and cost for repetitive routing, classification, and extraction nodes.

Lattice already has `budget-ledger-core`, `agent_revision`, `agent_evaluation`, `guarded` round templates, and frozen fast-policy routing on a single declared `Condition` branch (`docs/typed-policy-operations.md`). Extending these into compile-time cost/latency upper-bound proofs, parallel hermetic A/B/N cassette evaluation with hard promotion gates, and generalized confidence-gated LLM-to-Wasm / small-model distillation makes agent workflows statically predictable before launch and up to 100x cheaper and faster as they mature.

## What Changes

- Extend `lattice plan` with a pure static **Cost, Token & Wall-Time Upper-Bound Analyzer** backed by `budget-ledger-core` and explicit versioned pricing tables, proving worst-case graph spend before execution and failing closed when worst-case bounds exceed declared policy ceilings. `r[lattice.agent_econ.static_cost_bounds]`
- Add a hermetic **A/B/N Revision Evaluation Matrix** (`lattice eval matrix`) that replays N candidate agent revisions (prompts, models, parameters) in parallel across historical `ca://` cassettes, scores outputs using deterministic checks and optional bounded judges, verifies zero authority expansion, and gates atomic `agent_revision` promotion and rollback. `r[lattice.agent_econ.hermetic_eval_promotion]`
- Generalize `typed-policy-operations` into **Confidence-Gated Fast-Path Distillation**: mine repetitive deterministic patterns from recorded `ca://` cassettes for eligible agent nodes, compile or bind a content-addressed `Tier0WasmPure` Operation Pack or local small-model policy with an explicit confidence threshold, automatically fall back to the frontier LLM on low confidence or schema mismatch, and persist durable decision + shadow-audit receipts. `r[lattice.agent_econ.fast_path_distillation]`
- Enforce continuous **Shadow Parity & Drift Circuit-Breaking** so a distilled fast path is automatically demoted back to the frontier route (with explicit operator receipt) if sampled shadow disagreement exceeds a declared drift budget. `r[lattice.agent_econ.distillation_drift_breaker]`

## Impact

- New: `crates/budget-ledger-core/src/static_bounds.rs` (pure DAG worst-case token/USD/wall-time solver over topological waves, retries, matrix bounds, and guarded round caps), `src/agent_evaluation/matrix.rs` (parallel cassette A/B/N evaluator and promotion-gate verdict engine), `src/operation_pack/distill.rs` (cassette pattern miner, confidence-gated router, and shadow-parity circuit breaker), `docs/agent-economics-and-distillation.md`.
- Changed: `src/shift_left/plan.rs` (emit `cost_bounds` in `WorkflowPlanReport`), `src/agent_revision/` (require passing matrix gate receipt when configured), `src/workflow/decision/` (generalize frozen fast-policy dispatch from single `Condition` branch to arbitrary eligible nodes).
- Compatibility: Workflows without pricing tables or distillation policies retain identical planning and execution behavior; cost-bound refusal activates whenever a `max_budget_usd` or `max_total_tokens` ceiling is declared.

## Out of Scope

- Scraping live vendor pricing URLs at runtime (pricing tables MUST be explicit, pinned, content-addressed Nickel/JSON artifacts).
- Unattended auto-training of arbitrary neural weights inside the Lattice runtime (small-model artifacts are imported as reviewed, content-addressed revisions).
- Granting a distilled Wasm fast path broader effect authority than the parent agent node.
