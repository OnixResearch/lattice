## Phase 1: Static worst-case cost, token, and latency proofs

- [ ] [serial] 1.1 Implement pure checked-integer (`u128` micro-USD) DAG worst-case cost, token, and critical-path wall-time solver in `crates/budget-ledger-core/src/static_bounds.rs` with pinned `ModelPricingTable` validation. `r[lattice.agent_econ.static_cost_bounds]`
- [ ] [serial] 1.2 Integrate static cost-bound calculation and fail-closed `BudgetCeilingExceeded` / `UnboundedAgentNode` enforcement into `src/shift_left/plan.rs` and pre-run admission, with Q0 unit tests. `r[lattice.agent_econ.static_cost_bounds]` `r[lattice.agent_econ.static_cost_bounds.scenario.ceiling_refusal]`

## Phase 2: Hermetic A/B/N revision matrix and promotion gates

- [ ] [serial] 2.1 Implement parallel cassette A/B/N evaluation and signed `MatrixGateReceipt` generation in `src/agent_evaluation/matrix.rs`. `r[lattice.agent_econ.hermetic_eval_promotion]`
- [ ] [serial] 2.2 Wire `MatrixGateReceipt` verification (including zero-authority-expansion enforcement) into `src/agent_revision/` promotion admission, and add Q1 integration tests covering pass, threshold failure, and `AuthorityExpansionDenied`. `r[lattice.agent_econ.hermetic_eval_promotion]` `r[lattice.agent_econ.hermetic_eval_promotion.scenario.gate_enforced]`

## Phase 3: Confidence-gated Wasm distillation and drift circuit breaker

- [ ] [serial] 3.1 Generalize `src/workflow/decision/` and implement `src/operation_pack/distill.rs` for cassette pattern mining, `Tier0WasmPure` fast-path dispatch with `EdgeContractSpec` + `confidence_bps` gating, and frontier fallback decision receipts. `r[lattice.agent_econ.fast_path_distillation]` `r[lattice.agent_econ.fast_path_distillation.scenario.confidence_routing]`
- [ ] [serial] 3.2 Implement deterministic seeded shadow sampling and bounded sliding-window drift demotion (`Demoted`) with durable receipts, add end-to-end tests, and publish `docs/agent-economics-and-distillation.md`. `r[lattice.agent_econ.distillation_drift_breaker]` `r[lattice.agent_econ.distillation_drift_breaker.scenario.auto_demote]`
