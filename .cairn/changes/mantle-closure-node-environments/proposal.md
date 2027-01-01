# Hermetic Mantle Closures as First-Class Workflow Node Environments

## Why

Lattice currently invokes Mantle strictly as a leaf build operation (`src/operation/runtime/mantle/`) while general shell, test, GPU, and coding-agent nodes execute against ambient host toolchains keyed by a coarse `toolchain_fingerprint` string. Ambient host environments break cross-machine determinism, prevent step-cache reuse between hosts with slightly different `PATH` setups, and force fleet workers to pre-bake large container images before accepting remote work.

Elevating hermetic Mantle store closures (`mantle://<closure-digest>`) to first-class node execution environments—provisioned on demand through `mantle-iroh-mesh::self_populating_store` and mounted read-only or via copy-on-write reflinks into Tier 1 Landlock and Tier 2 microVM sandboxes—yields deterministic cross-fleet cache keys, sub-second zero-Docker worker provisioning, and reproducible execution across desktop, CI, and Spark GPU nodes.

## What Changes

- Add an optional, typed `environment = MantleClosure { closure_digest, store_root_digest, profile_uri, mount_mode }` specification to workflow nodes and bind its digest canonically into `workflow_revision` and `CaStepCache` keys. `r[lattice.mantle_env.node_closure_binding]`
- Provision missing Mantle closures on fleet workers on demand via `mantle-iroh-mesh::self_populating_store` and `mantle-store-contract`, pulling only missing 16 KiB `ca-bao.16k.v1` chunks from allowlisted peers with zero container registry dependency. `r[lattice.mantle_env.on_demand_iroh_provisioning]`
- Materialize verified Mantle closures cleanly into both Tier 1 Landlock (`allowed_roots` read-only bind/reflink + scrubbed `PATH` restricted strictly to closure `/bin`) and Tier 2 Cloud Hypervisor microVM (`virtio-blk-raw` read-only image), failing closed when a closure is missing or fails digest verification. `r[lattice.mantle_env.confined_materialization]`
- Replace heuristic host `toolchain_fingerprint` strings with exact `closure_digest` identity in cross-host step caching and emit `MantleEnvironmentReceipt` (`lattice.mantle-env-receipt.v1`) on every durable attempt. `r[lattice.mantle_env.deterministic_fleet_cache_key]`

## Impact

- New: `crates/lattice-core/src/mantle_env.rs` (pure closure reference validation, canonical cache-key projection, and scrubbed-env synthesis), `src/fleet/mantle_closure_provisioner.rs` (Iroh `self_populating_store` puller and read-only/reflink materializer), `docs/mantle-closure-environments.md`.
- Changed: `src/workflow_format/` (optional node `environment` Nickel contract), `src/engine/executor.rs` and `src/capability/` (Tier 1 Landlock and Tier 2 microVM closure mounting), `src/operation_pack/ca_plane.rs` (include `closure_digest` in `CaStepCache` key framing), `src/pre_commit_cas.rs` (prefer `closure_digest` over ambient toolchain probe when declared).
- Compatibility: Workflows without an explicit `environment` closure retain existing host execution behavior; nodes declaring a Mantle closure fail closed if the closure cannot be verified or provisioned.

## Out of Scope

- Evaluating arbitrary untrusted Nix/Mantle build expressions dynamically inside a running worker without pre-admitted derivation authority.
- Supporting writable mutation of shared Mantle store paths from inside workflow nodes (store closures are strictly read-only).
- Replacing NixOS host deployment (`onix-deploy`) with Lattice workflow closures.
