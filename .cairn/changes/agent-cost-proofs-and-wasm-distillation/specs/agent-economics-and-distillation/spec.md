# Agent Economics and Fast-Path Distillation Specification

## ADDED Requirements

### Requirement: Static worst-case cost, token, and latency upper-bound proofs
r[lattice.agent_econ.static_cost_bounds] `lattice plan` and pre-run admission MUST compute deterministic worst-case token, micro-dollar (`u128` checked integer arithmetic), and critical-path wall-time bounds from declared per-node limits, retry/fan-out/round caps, and a pinned content-addressed `ModelPricingTable`. Any budgeted workflow containing an unbounded agent node or whose worst-case bound exceeds its declared budget ceiling MUST fail closed before dispatching any node.

#### Scenario: Budgeted graph exceeding ceiling fails closed at plan time
r[lattice.agent_econ.static_cost_bounds.scenario.ceiling_refusal]
- GIVEN a workflow declaring `max_cost_microusd = 500_000` ($0.50) whose parallel fan-out and retry caps compute a worst-case bound of `750_000` micro-dollars under the pinned pricing table
- WHEN `lattice plan` or `lattice run` validates the workflow
- THEN Lattice MUST fail closed with a typed `BudgetCeilingExceeded` error reporting the exact computed worst-case micro-dollars and contributing nodes before spending any token

### Requirement: Hermetic A/B/N revision evaluation matrix and promotion gate
r[lattice.agent_econ.hermetic_eval_promotion] Lattice MUST evaluate N candidate agent revisions in bounded parallel batches over a pinned cohort of `ca://` cassettes, computing objective pass rate, schema validity, latency percentiles, measured cost, and authority delta. Promoting a candidate into `agent_revision` MUST fail closed if any declared gate threshold fails, if the receipt subject digest disagrees, or if the candidate requests any authority outside the baseline grant set.

#### Scenario: Authority-expanding or regressing revision is blocked from promotion
r[lattice.agent_econ.hermetic_eval_promotion.scenario.gate_enforced]
- GIVEN two candidate agent revisions evaluated across a pinned cassette cohort where Candidate A passes accuracy and cost thresholds with equal authority and Candidate B passes accuracy but adds an extra HTTP host grant
- WHEN promotion admission evaluates both `MatrixGateReceipt` artifacts
- THEN Candidate A MUST be admissible for atomic promotion and Candidate B MUST be refused with `AuthorityExpansionDenied`

### Requirement: Confidence-gated fast-path Wasm distillation with frontier fallback
r[lattice.agent_econ.fast_path_distillation] Eligible schema-typed agent nodes MUST support an opt-in pinned `Tier0WasmPure` (or reviewed small-model) fast path evaluated before the frontier model. Lattice MUST accept the fast-path output only when its reported `confidence_bps` meets or exceeds `min_confidence_bps` and the output satisfies the node's `EdgeContractSpec`; otherwise Lattice MUST deterministically fall back to the frontier model and persist a durable decision record (`FastPathAccepted` or `FastPathFallback`) for replay.

#### Scenario: High-confidence fast path skips frontier call; low-confidence falls back cleanly
r[lattice.agent_econ.fast_path_distillation.scenario.confidence_routing]
- GIVEN a distilled `Tier0WasmPure` fast path with `min_confidence_bps = 9000`
- WHEN input 1 produces a schema-valid output with `confidence_bps = 9600` and input 2 produces `confidence_bps = 7200`
- THEN input 1 MUST resolve via the Wasm fast path with zero frontier model calls and record `FastPathAccepted`, while input 2 MUST fall back to the frontier model and record `FastPathFallback`

### Requirement: Shadow-parity drift circuit breaker
r[lattice.agent_econ.distillation_drift_breaker] When deterministic shadow sampling is enabled on a distilled node, Lattice MUST compare normalized fast-path outputs against frontier outputs over a bounded sliding window and automatically demote the fast path to `Demoted` (routing subsequent runs directly to the frontier model with a persisted receipt) whenever observed disagreement exceeds `max_drift_bps`.

#### Scenario: Excess shadow disagreement demotes fast path automatically
r[lattice.agent_econ.distillation_drift_breaker.scenario.auto_demote]
- GIVEN a distilled node configured with `max_drift_bps = 500` over a 20-sample window
- WHEN seeded shadow evaluations record 2 disagreements (1000 bps)
- THEN the pure drift breaker MUST transition the node's fast path to `Demoted`, persist a durable demotion receipt, and route subsequent runs directly to the frontier model until a new revision is qualified
