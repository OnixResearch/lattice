# Unified Mantle Iroh Mesh and CA Store Specification

## ADDED Requirements

### Requirement: Single canonical `ca-bao.16k.v1` CA store across subsystems
r[lattice.mantle_iroh_unify.canonical_bao_store] Lattice MUST use `onix-ca-bao-core` (`ca-bao.16k.v1` 16 KiB Merkle trees) and `BaoBlobRef` as the single canonical content-addressed blob representation across DAG node I/O, Operation Packs, `node_result_cache`, and `pre_commit` proof caching. Duplicate custom Bao hashing domains MUST NOT remain in production code paths.

#### Scenario: Identical payload yields identical `ca://` root across all subsystems
r[lattice.mantle_iroh_unify.canonical_bao_store.scenario.cross_subsystem_identity]
- GIVEN an identical byte payload ingested by an Operation Pack, a DAG node memo entry, and a pre-commit proof artifact
- WHEN each subsystem computes its content-addressed reference
- THEN all three MUST produce the exact same `ca-bao.16k.v1` `bao_root_blake3` and share one deduplicated set of 16 KiB chunks in the local CA store

### Requirement: Warm persistent `mantle-iroh-mesh` transport adapter
r[lattice.mantle_iroh_unify.warm_mesh_transport] Lattice MUST implement `CaBlobTransportPort` using a warm persistent `mantle-iroh-mesh` (`UnifiedMeshNode` / `BaoCasStore`) adapter that reuses multiplexed QUIC connections to peers allowlisted in `kiln.mantle-cas-peers.v1`, replacing subprocess-per-blob `mantle share` and `mantle pull` invocations on mesh-enabled builds. Untrusted peers, exceeded transfer budgets, or chunk verification failures MUST fail closed with typed errors.

#### Scenario: Repeated peer fetches reuse warm QUIC session without spawning CLI subprocesses
r[lattice.mantle_iroh_unify.warm_mesh_transport.scenario.warm_multiplexed_fetch]
- GIVEN two allowlisted peers running the warm `mantle-iroh-mesh` adapter
- WHEN Peer B fetches multiple `BaoBlobRef` objects published by Peer A
- THEN transfers MUST complete over the persistent Iroh QUIC transport with per-chunk `ca-bao.16k.v1` verification and zero `mantle share` or `mantle pull` subprocess spawns
- AND any fetch targeting a peer absent from `kiln.mantle-cas-peers.v1` MUST fail closed before opening a network stream

### Requirement: Executor-wide output-hash early cutoff with authority preservation
r[lattice.mantle_iroh_unify.executor_early_cutoff] The DAG executor MUST integrate `iroh_cas_memo` output-hash early cutoff and Ed25519-verified `fleet_memo_crdt` lookup so that when an upstream node executes and emits an unchanged `bao_root_blake3`, downstream cacheable nodes short-circuit without re-execution. Verified cache hits and early cutoffs MUST NEVER bypass fresh effect authority, revocation checks, or durable approval gates.

#### Scenario: Unchanged upstream output triggers downstream early cutoff while preserving authority gates
r[lattice.mantle_iroh_unify.executor_early_cutoff.scenario.cutoff_preserves_authority]
- GIVEN a 3-node DAG `A -> B -> C` where `B` and `C` are declared `cacheable = true` and a prior verified run is recorded in the unified CA store
- WHEN node `A` re-executes on modified comments and produces the exact same `ca://` `bao_root_blake3` output
- THEN nodes `B` and `C` MUST resolve as `EarlyCutoffHit` with zero subprocess executions
- AND if node `C`'s required effect authority has been revoked, admission MUST still fail closed rather than returning a cached output

### Requirement: Unified zero-trust pre-commit proof mesh
r[lattice.mantle_iroh_unify.fleet_precommit_proof_mesh] Pre-commit node outputs, failure evidence, and `HEAD^{tree}` receipts MUST be stored as `ca-bao.16k.v1` `BaoBlobRef` entries, signed with pinned Ed25519 keys, and synchronized across peers via the warm `mantle-iroh-mesh` adapter. Unsigned or untrusted-signer proof entries MUST be rejected fail-closed.

#### Scenario: Peer worktree reuses signed pre-commit proof over warm Iroh mesh
r[lattice.mantle_iroh_unify.fleet_precommit_proof_mesh.scenario.signed_proof_reuse]
- GIVEN Worktree A has executed and Ed25519-signed a clean `pre-commit` node proof and `HEAD^{tree}` receipt in the unified CA store
- WHEN Worktree B on a peer host checks the same clean tree digest with Worktree A's public key pinned in `LATTICE_TRUSTED_PUBKEYS`
- THEN Worktree B MUST pull and verify the signed proof over `mantle-iroh-mesh` and skip re-running the verified node
- AND when the proof signature is forged or signed by an unpinned key, Worktree B MUST reject it fail-closed and execute locally
