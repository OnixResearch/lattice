# Zero-Copy P2P Content-Addressed Fleet Execution over Iroh QUIC

## Why

Lattice already implements `ca-bao.16k.v1` 16 KiB Merkle trees (`onix-ca-bao-core`), `BaoBlobRef` with `iroh_blob_ticket` fields, Ed25519-signed `CaStepCache` bundles (`src/operation_pack/ca_plane.rs`), the `kiln.mantle-cas-peers.v1` Iroh-CAS memoization bridge (`src/node_result_cache/iroh_cas_memo.rs`), and capability-tagged `FleetTaskQueue` lease queues (`src/temporal_control/task_queue.rs`). However, general DAG node outputs are still serialized inline through local JSON/redb records, `iroh_blob_ticket` is not yet wired to a live peer-to-peer QUIC transport inside the executor, and dynamic matrix fan-out cannot yet dispatch across multi-host fleet workers with cross-machine verified step-cache short-circuiting.

Competitor orchestrators (Temporal, Airflow, Dagster, Prefect, Flyte) rely on central databases and object stores that serialize large payloads repeatedly and force redundant re-execution across hosts. Connecting Lattice's existing `ca://` Bao data plane, live Iroh QUIC streaming, and capability-tagged fleet dispatch delivers Nix/Bazel-grade cryptographic caching and zero-copy worker-to-worker streaming for arbitrary workflows and AI pipelines with zero central S3 or Postgres control plane.

## What Changes

- Make every DAG node input and output payload representable as a first-class `ca://` `BaoBlobRef` (`ca-bao.16k.v1`) with bounded inline threshold spill-to-CAS and incremental 16 KiB Merkle verification. `r[lattice.p2p_ca_fleet.ca_node_io]`
- Wire a live peer-to-peer Iroh QUIC blob fetch/publish adapter behind a clean `CaBlobTransportPort` so workers fetch missing `BaoBlobRef` chunks directly from peer workers via `iroh_blob_ticket` with strict per-chunk Bao proof verification, byte/time budgets, and fail-closed digest checking. `r[lattice.p2p_ca_fleet.iroh_quic_transport]`
- Connect dynamic `matrix`/`map` fan-out expansion to `FleetTaskQueue` capability-tagged dispatch (`gpu:*`, `arch:*`, `wasm`, `mem_gb:*`) with lease heartbeats, explicit fence tokens, and deterministic `Merge(All)` / `Merge(First)` joins. `r[lattice.p2p_ca_fleet.capability_matrix_dispatch]`
- Enable verified cross-machine `CaStepCache` lookup and Ed25519-signed bundle exchange inside the DAG executor so unchanged subtrees skip execution across hosts in milliseconds while failing closed on signature, key-trust, or Bao-root mismatch. `r[lattice.p2p_ca_fleet.cross_machine_step_cache]`

## Impact

- New: `crates/lattice-core/src/ca_transport_port.rs` (pure transport/cache admission policy and bounded transfer budgets), `src/engine/ca_io.rs` (automatic inline-vs-`ca://` payload framing), `src/fleet/iroh_blob_transport.rs` (imperative Iroh QUIC verified chunk streamer), `src/engine/matrix_fleet.rs` (dynamic matrix fan-out to `FleetTaskQueue` dispatcher), `docs/p2p-ca-fleet-execution.md`.
- Changed: `src/operation_pack/ca_plane.rs` (share unified `CaStepCache` across general DAG nodes and operation packs), `src/node_result_cache/iroh_cas_memo.rs` (unify `kiln.mantle-cas-peers.v1` peer allowlist and output-hash early cutoff with `CaBlobTransportPort`), `src/engine/executor.rs` (resolve `ca://` inputs and short-circuit verified cache hits before adapter dispatch), `src/temporal_control/task_queue.rs` (carry `BaoBlobRef` input/output pointers and worker capability tags).
- Compatibility: Workflows without `ca://` refs or fleet queues retain identical local execution semantics and run receipt formats. Offline/air-gapped hosts operate identically with P2P transport disabled.

## Out of Scope

- Public internet DHT discovery or unauthenticated anonymous peer fetching (peers MUST be explicitly trusted via pinned Ed25519/Iroh node allowlists).
- Automatic re-execution of `unknown` side-effecting nodes after worker lease loss (uncertainty remains durable per `docs/storage-commit-uncertainty.md`).
- Replacing Kiln as the fleet claim or machine-placement authority.
