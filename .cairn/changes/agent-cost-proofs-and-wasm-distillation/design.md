# Design: Static Agent Cost Proofs, Hermetic Eval Promotion Gates, and Fast-Path Wasm Distillation

## Context

Lattice already separates pure budget reservations and settlements in `crates/budget-ledger-core/`, manages immutable agent revision lifecycles in `src/agent_revision/`, executes identity-bound evaluations in `src/agent_evaluation/`, and supports one optional frozen fast policy on a `Condition` branch (`docs/typed-policy-operations.md`).

This design elevates those mechanisms into a closed-loop, mathematically bounded economics engine for agentic graphs.

## Decision 1: Pure static worst-case DAG cost & latency solver

`crates/budget-ledger-core/src/static_bounds.rs` evaluates a validated `Workflow` + pinned `ModelPricingTable` (BLAKE3-identified) with zero I/O:
- Every agent node declares explicit `max_input_tokens`, `max_output_tokens`, `max_retries`, `timeout_secs`, and (for matrix/guarded loops) `max_fanout` / `max_rounds`. Missing bounds on an agent node under a budgeted workflow fail closed with `UnboundedAgentNode`.
- Integer micro-dollar (`u128`) arithmetic with checked overflow (`checked_mul` / `checked_add`, zero floating-point drift) computes:
  - `worst_case_total_tokens` and `worst_case_cost_microusd` across all reachable branches (taking max over mutually exclusive `Condition` branches and sum over parallel fan-out).
  - `critical_path_wall_secs` across topological waves.
- If `worst_case_cost_microusd > workflow.budget.max_cost_microusd`, `lattice plan` and pre-run admission fail closed before dispatching node 1.

## Decision 2: Hermetic A/B/N revision matrix gating `agent_revision` promotion

`src/agent_evaluation/matrix.rs` accepts a pinned set of historical `ca://` run cassettes (input snapshots + ground-truth checks) and `N` candidate `agent_revision` digests:
1. Replays upstream non-target nodes deterministically from cassettes (zero external side effects) and evaluates each candidate revision in bounded parallel batches.
2. Computes deterministic metrics: objective pass rate, schema compliance rate, p50/p95 latency, measured `budget-ledger-core` cost, and **authority delta** (strictly required to be empty or a subset of the baseline revision).
3. Emits a signed, content-addressed `MatrixGateReceipt` (`lattice.agent-eval-matrix-gate.v1`) bound to `(candidate_revision, cassette_cohort_digest, pricing_table_digest, thresholds)`.
4. `agent_revision promote` rejects any candidate whose `MatrixGateReceipt` fails any threshold, targets a different revision digest, or expands authority.

## Decision 3: Confidence-gated fast-path distillation extending `typed-policy-operations`

For any workflow node with a declared output schema (`EdgeContractSpec`) and opt-in `fast_path` policy:
- **Offline mining (`lattice pack distill`)**: inspects a cohort of verified `ca://` cassettes to surface high-frequency deterministic input→output mappings or bounded decision rules, emitting a candidate `Tier0WasmPure` Operation Pack (or binding a reviewed small local model) plus a replay benchmark receipt comparing it against the historical frontier outputs.
- **Runtime dispatch**: evaluates the pinned fast path inside `Tier0WasmPure` first. The fast path returns `{ output, confidence_bps: u16 }` (basis points `0..=10_000`).
  - If `confidence_bps >= policy.min_confidence_bps` AND `output` passes the node's strict `EdgeContractSpec`, Lattice accepts the fast-path result in sub-millisecond time and records `FastPathAccepted` in the durable decision ledger.
  - Otherwise, Lattice immediately invokes the frontier model route and records `FastPathFallback { reason }`.
- **Zero authority expansion**: the fast path runs in `Tier0WasmPure` with zero imports and cannot emit undeclared intents.

## Decision 4: Deterministic shadow-parity drift circuit breaker

When `shadow_sample_bps > 0` (seeded deterministically from `(run_id, node_id)`—never ambient randomness), Lattice executes both the fast path and the frontier model on sampled runs and compares canonical normalized outputs. If rolling disagreement over a bounded window exceeds `max_drift_bps`, the pure circuit breaker flips the node's fast-path state to `Demoted { observed_drift_bps, window_size }`, persisting a durable receipt and routing subsequent invocations directly to the frontier model until an operator re-qualifies a new fast-path revision.

## Evidence classes

- Q0: Pure unit tests for checked micro-dollar upper-bound math, `Condition` vs parallel fan-out aggregation, unbounded-node refusal, matrix gate verdict refusal on authority expansion, confidence threshold routing, and drift circuit-breaker state transitions.
- Q1: Integration tests running a 3-candidate A/B/C matrix over scripted cassettes, promoting the winning revision via `agent_revision`, executing a distilled `Tier0WasmPure` fast path with verified fallback on low confidence, and triggering automatic demotion on injected output drift.

## Non-claims

- Static worst-case bounds prove an upper ceiling under declared per-node caps and the pinned pricing table; they do not predict actual provider billing changes or runtime model quality.
- Fast-path distillation and shadow sampling bound observed disagreement over the sampled window; they do not prove universal equivalence across unseen out-of-distribution inputs.
