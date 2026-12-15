## Self-Deriving Lattice Fabric Architecture (Wave 4)

```text
Cairn obligations (.cairn/changes/derive-world-*)
  --[lattice workflow-intent compile]--> canonical Choregraph/Lattice DAG (plan_id)
  --[frontier/planner.rs + mantle-tree-snapshot profile]--> barrier-free parallel dispatch
  --[WASM operation packs (b3:...) + Iroh-CAS Memoizer early cutoff]--> mantle-vcs commits (drv_id -> tree_id)
  --[cairn.verify_recipe Condition]-->
       verified_derived / .text early cutoff  --[skip Approval]--> Merge -> auto-land
       irreducible_delta / fod / .text change --[Approval gate]--> Basalt/UCAN signed resume -> Merge
```

### 1. WASM Operation-Pack Commit Recipes (`lattice:operation-pack/operation@1.0.0`)
- Pure transforms (AST codemods, `onix_egglog`, Nickel record patches, Pijul patchers) ship as import-free WASM Components locked via `lattice pack lock` with Mantle/Cairn/Basalt/Valence evidence.
- Execution takes `(parent_tree_bundle_bytes, typed_args_preserves)` and returns `(output_tree_bundle_bytes, receipt_digest)` with zero host syscalls, guaranteeing byte-identical `tree_id` replay on `x86_64-linux` (`aspen1..3`, `britton-desktop`) and `aarch64-linux` (`britton-mac-pro`).

### 2. Iroh-CAS `Memoizer` + Output-Hash Early Cutoff
- Keep `Memoizer`'s existing BLAKE3 key projection (`node_identity`, `operation_contract_revision`, `normalized_inputs`, `capability_context`) and back misses/writes with an explicit opt-in Iroh CAS store.
- When an upstream node re-executes and produces `output_digest_new == output_digest_prior`, Lattice's engine marks every downstream node whose input projection is unchanged as `early_cutoff_reused` without invoking its executor.
- Non-claim preserved: cache reuse never bypasses authority checks, revocation checks, or `Approval` policies.

### 3. Immutable `mantle-tree-snapshot` Ready-Frontier Profile
- Admits a closed resource-alias fact class `ImmutableTreeSnapshot(tree_id: Blake3)` in `crates/lattice-core/src/frontier/planner.rs`.
- Two operations reading the same or distinct `ImmutableTreeSnapshot` aliases do not conflict; live mutable `File(Read)` / host mutations retain conservative conflict semantics.

### 4. Agent-Revision-Bound FODs & Revocation Cascades
- `fod_inference` commit envelopes carry `(agent_revision_id, workflow_agent_revision_id, qualification_ref, session_pin)`.
- `lattice replay --upgrade-agent-revision <old>..<new>` replays selected FOD commits with a promoted revision and scores outputs with `lattice agent-evaluation`.
- Revoking an Agent Revision in `lattice.agent-revision-lifecycle.v1` exposes a deterministic query listing every affected FOD `drv_id` across enrolled repositories for Kiln remediation.

### 5. Typed Operations, Conditional `Approval` Bypass, `pure-inet`, & Trellis Role Protocols
- First-class typed Operation profiles (`mantle.vcs.replay`, `cairn.verify_recipe`, `egglog.saturate`, `noble.triple_kernel_check`, `pure-inet`) replace shell glue with `structured-input-projection` + `spawn_blocking`.
- `Condition` routes `verified_derived` commits around `Approval` into `Merge(First|Last|Collect)` (using skipped-branch merge semantics), while `irreducible_delta`, `fod_pinned_boundary`, and `.text`-changing `noble` commits durably suspend (`choregraph.lifecycle.durable-suspension.v1`) requiring a non-self Basalt/UCAN approval.
- Swarm Coordinator/Author/Verifier/Signer interactions compile from a Trellis global Role Protocol so deadlocks and self-approvals fail at compile time.
