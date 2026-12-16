## Phase 1: WASM Operation-Pack Recipes, Iroh-CAS Memoizer & Immutable Frontier Profile

- [x] [serial] Define `mantle.vcs.wasm-pack-recipe.v1` contract over `lattice:operation-pack/operation@1.0.0` (`contracts/operation-pack-wasm.wit`, `policy/operation-packs.ncl`) and verify cross-arch `x86_64`/`aarch64` byte-identical replay. r[derive.lattice.wasm_pack_recipe]
- [x] [parallel] Extend `Memoizer` with an opt-in Iroh-CAS persistence adapter and output-hash early cutoff in Lattice's DAG executor while preserving authority and non-claim boundaries. r[derive.lattice.iroh_memo_cutoff]
- [x] [parallel] Admit the `ImmutableTreeSnapshot(tree_id)` resource-alias profile in `crates/lattice-core/src/frontier/planner.rs` for barrier-free Choregraph ready-frontier parallelism over `mantle-vcs` trees. r[derive.lattice.immutable_frontier]

## Phase 2: Agent-Revision FOD Binding, Typed Operations, Conditional Approval Bypass & Role Protocols

- [x] [serial] Bind `lattice.agent-revision-lifecycle.v1` (`agent_revision_id`, `qualification_ref`, `session_pin`) into `fod_inference` envelopes and implement `--upgrade-agent-revision` (oracle-gated via `agent_evaluation`) plus revocation-cascade queries. r[derive.lattice.agent_rev_fod] r[derive.lattice.revocation_cascade]
- [ ] [parallel] Add first-class typed Operation profiles (`mantle.vcs.replay`, `cairn.verify_recipe`, `egglog.saturate`, `noble.triple_kernel_check`, plus `pure-inet` canonicalizer packs) in `policy/operation-contracts.ncl`. r[derive.lattice.typed_ops]
- [ ] [parallel] Wire `Condition -> Approval -> Merge` skipped-branch bypass for `verified_derived` commits (`prohibit_self_approval: true`) and compile the Coordinator/Author/Verifier/Signer handshake as a Trellis Role Protocol. r[derive.lattice.approval_bypass] r[derive.lattice.role_protocol]

## Phase 3: Self-Deriving Workflows (`workflow-intent` Bridge) & Conformance Gate

- [x] [serial] Complete the typed Cairn obligation producer bridge (`lattice.workflow-intent.v1`) so `lattice workflow-intent compile` derives canonical execution DAGs from `.cairn/changes/derive-world-*` with `compare`-gated owner readmission. r[derive.lattice.self_deriving_dag]
- [x] [serial] Add negative conformance tests (revoked Agent Revision FOD admission, tampered WASM pack lock, self-approval attempt, undeclared mutable-file alias claiming immutable snapshot) failing closed. r[derive.lattice.wasm_pack_recipe] r[derive.lattice.revocation_cascade] r[derive.lattice.approval_bypass]
