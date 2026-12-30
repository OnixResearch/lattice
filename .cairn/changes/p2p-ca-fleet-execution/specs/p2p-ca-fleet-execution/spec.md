# P2P Content-Addressed Fleet Execution Specification

## ADDED Requirements

### Requirement: First-class `ca://` Bao node I/O
r[lattice.p2p_ca_fleet.ca_node_io] Lattice MUST support `ca://` `BaoBlobRef` (`ca-bao.16k.v1`) values as first-class DAG node inputs and outputs. Outputs exceeding an explicit configured `inline_spill_bytes` ceiling MUST spill deterministically into `LatticeCaBaoStore` and propagate their verified `BaoBlobRef` without copying raw bytes through `redb` workflow state.

#### Scenario: Large node output spills to verified CAS
r[lattice.p2p_ca_fleet.ca_node_io.scenario.spill_and_verify]
- GIVEN a workflow node whose output exceeds `inline_spill_bytes`
- WHEN the node completes and a downstream node consumes that output
- THEN Lattice MUST store the payload as 16 KiB `ca-bao.16k.v1` chunks in `LatticeCaBaoStore`, record only the `BaoBlobRef` in run state, and verify every chunk against `bao_root_blake3` before delivering bytes to the consumer

### Requirement: Fail-closed Iroh QUIC peer blob transport
r[lattice.p2p_ca_fleet.iroh_quic_transport] Lattice MUST provide an opt-in Iroh QUIC implementation of `CaBlobTransportPort` that fetches missing `BaoBlobRef` chunks from peer workers named by `iroh_blob_ticket`. Transport admission MUST fail closed on untrusted peers outside the configured allowlist, exceeded size or time budgets, or any chunk failing `ca-bao.16k.v1` Merkle verification, with zero fallback to unverified transport.

#### Scenario: Tampered chunk or untrusted peer fails closed
r[lattice.p2p_ca_fleet.iroh_quic_transport.scenario.fail_closed]
- GIVEN a remote peer serving a `BaoBlobRef` where either the peer identity is not in the trusted allowlist or one 16 KiB chunk contains a single flipped bit
- WHEN a worker attempts to fetch the blob over Iroh QUIC
- THEN the fetch MUST fail closed with a typed `CaTransportError`, commit zero partial chunks to `LatticeCaBaoStore`, and prevent downstream node execution

### Requirement: Capability-tagged dynamic matrix dispatch
r[lattice.p2p_ca_fleet.capability_matrix_dispatch] Dynamic `matrix`/`map` fan-out nodes MUST enforce an explicit `max_fanout` bound, dispatch each uncached work item onto `FleetTaskQueue` with required capability tags, bind each lease to a monotonic fence token, and join outputs deterministically by item index for `Merge(All)` or explicit cancellation for `Merge(First)`.

#### Scenario: Heterogeneous fleet matrix fan-out with stale-lease rejection
r[lattice.p2p_ca_fleet.capability_matrix_dispatch.scenario.capability_and_fence]
- GIVEN a matrix fan-out requiring capability tag `gpu:gb10` across a fleet with both `cpu` and `gpu:gb10` workers
- WHEN work items are dispatched and a timed-out worker attempts to commit a result using an expired lease fence token
- THEN only `gpu:gb10` workers MUST receive the lease, the stale worker's commit MUST be refused with a typed fence mismatch error, and `Merge(All)` MUST preserve deterministic index ordering

### Requirement: Cryptographically verified cross-machine step cache
r[lattice.p2p_ca_fleet.cross_machine_step_cache] For nodes explicitly marked `cacheable = true`, the executor MUST check local and trusted-peer Ed25519-signed `CaStepCache` entries keyed on `(workflow_revision, node_id, input_ca_digests, tool_digest, capability_context)` before worker dispatch. Unsigned, untrusted-signer, or digest-mismatched cache entries MUST fail closed and never short-circuit execution.

#### Scenario: Cross-worker cache hit skips redundant execution
r[lattice.p2p_ca_fleet.cross_machine_step_cache.scenario.signed_hit]
- GIVEN a cacheable matrix branch previously executed and signed by trusted Worker A
- WHEN Worker B runs the same workflow with identical input digests
- THEN Worker B MUST verify Worker A's Ed25519 cache bundle signature and output `BaoBlobRef` Merkle root, record `cache_hit = true` in the run receipt, and skip re-executing the node
- AND when the bundle signature is invalid or signed by an untrusted key, Worker B MUST reject the cache entry fail-closed
