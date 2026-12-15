# Self-Deriving Lattice Fabric Specification Delta

## Purpose

Unify Lattice's WASM operation packs, BLAKE3 DAG memoization, Choregraph ready-frontier scheduler, immutable agent revisions, durable approvals, typed operations, Trellis role protocols, and `workflow-intent` compiler with `mantle-vcs` so specs derive workflows and workflows derive content-addressed state end to end.

## ADDED Requirements

### Requirement: Deterministic commit recipes execute as import-free WASM operation packs

r[derive.lattice.wasm_pack_recipe] `mantle.vcs.wasm-pack-recipe.v1` recipes MUST target `lattice:operation-pack/operation@1.0.0` with `b3:<64 hex>` content locks, zero host imports, and byte-identical `tree_id` outputs across `x86_64-linux` and `aarch64-linux`.

### Requirement: Distributed DAG memoization applies output-hash early cutoff without weakening authority

r[derive.lattice.iroh_memo_cutoff] Lattice's `Memoizer` MUST support opt-in Iroh-CAS persistence and short-circuit downstream nodes whenever a re-executed upstream node emits an identical normalized BLAKE3 output digest, while continuing to enforce fresh authority, revocation, and approval checks.

### Requirement: Immutable tree snapshots unlock conflict-free ready-frontier parallelism

r[derive.lattice.immutable_frontier] `crates/lattice-core/src/frontier/planner.rs` MUST admit `ImmutableTreeSnapshot(tree_id)` resource-alias facts as mutually non-conflicting while retaining conservative conflict rules for mutable host `File(Read)` and write effects.

### Requirement: FOD commits bind immutable Lattice Agent Revisions with upgrade and revocation cascades

r[derive.lattice.agent_rev_fod] Every `fod_inference` commit MUST record its `lattice-worker-profile-revision-v2` identity and support oracle-gated `--upgrade-agent-revision` replay through `lattice agent-evaluation`.

#### Scenario: Revoking an Agent Revision enumerates all affected FOD commits fail-closed

r[derive.lattice.revocation_cascade]
- GIVEN an Agent Revision `R` permanently revoked in `lattice.agent-revision-lifecycle.v1`
- WHEN a workflow or Cairn readiness gate inspects FOD commits derived from `R`
- THEN new admission of `R` MUST fail closed and the revocation-cascade query MUST list every affected `drv_id` for automated `--re-infer` remediation

### Requirement: Typed operations, conditional approval bypass, and Trellis role protocols govern swarm execution

r[derive.lattice.typed_ops] Lattice MUST expose typed Operation profiles for `mantle.vcs.replay`, `cairn.verify_recipe`, `egglog.saturate`, `noble.triple_kernel_check`, and `pure-inet` transforms without shell interpolation.

#### Scenario: Verified mechanical commits bypass Approval while creative/FOD deltas durably suspend

r[derive.lattice.approval_bypass] r[derive.lattice.role_protocol]
- GIVEN a workflow with `Condition -> Approval (prohibit_self_approval: true) -> Merge` projected from a verified Trellis Role Protocol
- WHEN `cairn.verify_recipe` classifies a commit as `verified_derived`
- THEN `Condition` skips `Approval` and `Merge` completes automatically; whereas `irreducible_delta` or `fod_pinned_boundary` MUST suspend at `Approval` until a non-self Basalt/UCAN signature resumes it

### Requirement: Cairn obligation DAGs compile deterministically into Lattice execution plans

r[derive.lattice.self_deriving_dag] `lattice workflow-intent compile` MUST derive a canonical `lattice.workflow-intent-plan.v1` from normalized Cairn obligation graphs and require explicit owner readmission whenever `lattice workflow-intent compare` detects obligation drift.
