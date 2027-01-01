# Hermetic Mantle Closure Node Environments Specification

## ADDED Requirements

### Requirement: Typed Mantle closure binding on workflow nodes
r[lattice.mantle_env.node_closure_binding] Workflow nodes MUST support an optional typed `MantleClosureSpec` declaring `closure_digest`, `target_platform`, and scrubbed environment rules. The closure digest MUST be framed into `workflow_revision`, and `target_platform` MUST automatically derive matching fleet capability tags so workers of incompatible architectures never lease the node.

#### Scenario: Incompatible worker architecture refuses Mantle closure lease
r[lattice.mantle_env.node_closure_binding.scenario.platform_tag_routing]
- GIVEN a workflow node pinned to a `MantleClosureSpec` with `target_platform = "aarch64-linux"`
- WHEN the node is dispatched onto `FleetTaskQueue` with both `x86_64-linux` and `aarch64-linux` workers connected
- THEN only `aarch64-linux` workers MUST be eligible to lease the node, and an `x86_64-linux` worker MUST never receive the lease

### Requirement: On-demand zero-Docker closure provisioning over Iroh
r[lattice.mantle_env.on_demand_iroh_provisioning] When a worker lacks a declared `closure_digest` locally, Lattice MUST provision only the missing 16 KiB `ca-bao.16k.v1` chunks from allowlisted `kiln.mantle-cas-peers.v1` peers via `mantle-iroh-mesh::self_populating_store`. Missing peers, exceeded transfer budgets, or any Bao root mismatch MUST fail closed without exposing partial store entries.

#### Scenario: Cold worker provisions closure over Iroh and fails closed on corruption
r[lattice.mantle_env.on_demand_iroh_provisioning.scenario.cold_worker_pull]
- GIVEN Worker B with an empty local Mantle store and Worker A hosting a verified closure over `mantle-iroh-mesh`
- WHEN Worker B leases a node pinned to that `closure_digest`
- THEN Worker B MUST stream and verify all required chunks from Worker A before starting the node
- AND if a peer serves a corrupted chunk, Worker B MUST abort with `MantleEnvError::ProvisionFailed`, remove partial scratch state, and refuse node execution

### Requirement: Confined read-only closure materialization
r[lattice.mantle_env.confined_materialization] Verified Mantle closures MUST materialize strictly read-only inside `Tier1HostBrokeredLandlock` (with `PATH` scrubbed exclusively to closure binaries and zero ambient host `PATH` leakage) and `Tier2MicroVmVsock` (`virtio-blk-raw` read-only store layer). Attempts to mutate closure paths or escape into ambient host tools MUST fail closed.

#### Scenario: Tier 1 node runs strictly closure binaries with scrubbed environment
r[lattice.mantle_env.confined_materialization.scenario.scrubbed_tier1_exec]
- GIVEN a Tier 1 Landlock node bound to a verified `MantleClosureSpec`
- WHEN the node executes and attempts to invoke an ambient host binary outside the closure or write inside the closure store path
- THEN execution MUST succeed for closure binaries, fail closed for ambient host binaries and closure writes, and emit a `MantleEnvironmentReceipt` recording `ambient_path_scrubbed = true`

### Requirement: Deterministic cross-host cache keys bound to `closure_digest`
r[lattice.mantle_env.deterministic_fleet_cache_key] For cacheable nodes bound to a `MantleClosureSpec`, `CaStepCache` and `pre_commit` proof keys MUST frame the exact `closure_digest` in place of heuristic host `toolchain_fingerprint` strings, enabling verified cross-host cache hits and recording `MantleEnvironmentReceipt` on every durable attempt.

#### Scenario: Different hosts sharing identical Mantle closure hit step cache
r[lattice.mantle_env.deterministic_fleet_cache_key.scenario.cross_host_closure_hit]
- GIVEN Host A and Host B with differing ambient host toolchains but identical pinned `closure_digest` and `ca://` input roots
- WHEN Host A executes a cacheable node and signs the `CaStepCache` bundle and Host B runs the same workflow node
- THEN Host B MUST compute the identical step-cache key, verify the signed bundle, and record a cache hit without re-executing the node
