# Design: Hermetic Mantle Closures as First-Class Workflow Node Environments

## Context

`src/operation/runtime/mantle/shell.rs` already performs pure, zero-I/O admission for `mantle.workspace` leaf operations, and `vendor-cargo-deps/mantle/crates/mantle-iroh-mesh` provides `self_populating_store` and `store_mesh` (`/onix/store-blobs/1`, `/onix/store-lookup/1`, `onix.store-have.v1`) alongside `mantle-store-contract`. Separately, `tiered-zero-secret-confinement` establishes `Tier1HostBrokeredLandlock` and `Tier2MicroVmVsock`.

Connecting Mantle closures directly to Lattice node execution bridges the gap between hermetic build environments and multi-host workflow orchestration.

## Decision 1: Typed `MantleClosureSpec` bound to node identity and step-cache keys

`crates/lattice-core/src/mantle_env.rs` defines a closed, schema-validated `MantleClosureSpec`:
- `closure_digest`: 64-character lowercase hex BLAKE3 digest identifying the immutable Mantle store closure manifest (`mantle://<closure_digest>`).
- `target_platform`: explicit `(arch, os)` pair (e.g., `aarch64-linux`, `x86_64-linux`) automatically propagated into `FleetTaskQueue` capability tags so heterogeneous fleets route closures strictly to binary-compatible workers.
- `env_policy`: explicit scrubbed environment (`PATH` restricted solely to verified `<closure>/bin` entries, zero ambient host `PATH`/`LD_LIBRARY_PATH` leakage).

The canonical `CaStepCache` key frames `closure_digest` directly alongside `(workflow_revision, node_id, input_ca_digests)`, making cache hits cryptographically sound across distinct machines without host-specific toolchain heuristics.

## Decision 2: Zero-Docker on-demand provisioning via `self_populating_store`

When a fleet worker leases a node declaring `MantleClosureSpec`:
1. The worker checks its local Mantle store via `mantle-store-contract` for `closure_digest`.
2. On a local miss, `src/fleet/mantle_closure_provisioner.rs` queries allowlisted peers from `kiln.mantle-cas-peers.v1` using `mantle-iroh-mesh::self_populating_store` and streams only missing 16 KiB `ca-bao.16k.v1` chunks over the warm Iroh QUIC mesh.
3. Every chunk and the final closure manifest verify against `closure_digest` before registering the store path; corrupted chunks, missing peers, or exceeded byte/time budgets fail closed with `MantleEnvError::ProvisionFailed` and leave zero half-populated store paths.

## Decision 3: Read-only materialization into Tier 1 Landlock and Tier 2 microVM

Verified closures mount strictly read-only:
- **Tier 1 (`Tier1HostBrokeredLandlock`)**: Landlock grants read-only/execute access strictly to the verified Mantle closure roots plus the node's `allowed_roots`; child `PATH` contains only the closure's `bin/` directory, and ambient host binaries are unreachable.
- **Tier 2 (`Tier2MicroVmVsock`)**: The closure projects onto a read-only `virtio-blk-raw` store layer (or reflinked ephemeral overlay) mounted inside the `network: none` Cloud Hypervisor guest so untrusted coding agents execute inside a deterministic toolchain with zero host filesystem visibility.

## Decision 4: Durable `MantleEnvironmentReceipt`

Every attempt executing under a Mantle closure persists a `MantleEnvironmentReceipt` (`lattice.mantle-env-receipt.v1`) recording `closure_digest`, `target_platform`, `provisioning_source` (`LocalHit` | `IrohPeerPull { peer_id, chunks_fetched, bytes_fetched }`), `confinement_tier`, and `ambient_path_scrubbed: true`.

## Evidence classes

- Q0: Pure core unit tests covering `MantleClosureSpec` validation, deterministic `CaStepCache` key framing with `closure_digest`, automatic `arch:*` capability tag derivation, scrubbed `PATH` construction, and cross-platform mismatch refusal.
- Q1: Loopback 2-peer integration tests where Worker B starts with an empty Mantle store, pulls a real closure over `mantle-iroh-mesh` from Worker A, runs a Tier 1 Landlock node with scrubbed `PATH`, verifies ambient host tools are inaccessible, and demonstrates a cross-host `CaStepCache` hit on Worker C.

## Non-claims

- Pinning a Mantle closure enforces identical declared binary dependencies and scrubbed environment variables; it does not eliminate nondeterminism introduced by wall-clock timestamps, kernel random numbers, or external network responses inside impure user binaries.
- Read-only closure materialization relies on kernel Landlock/mount/VMM enforcement and does not defend against kernel or hypervisor privilege-escalation bugs.
