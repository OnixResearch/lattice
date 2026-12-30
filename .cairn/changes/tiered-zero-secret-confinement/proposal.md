# Tiered Zero-Secret Execution Confinement (Wasm, Landlock/Host-Broker, MicroVM)

## Why

`docs/go-to-market.md` currently concedes a major adoption blocker for enterprise and AI-agent deployments: *"Lattice is not a sandbox for untrusted workflows."* At the same time, the repository already contains almost every hardened isolation building block needed to invert that posture: import-free Wasmtime component packs (`hardened-wasmtime-runtime`), capability-based filesystem handles (`cap-std`), bounded subprocess execution (`bounded-exec`), and Cloud Hypervisor guest VM profiles with `vsock` model brokering (`src/vm_profile/`, `src/model_gateway/`).

Competitor agent and workflow runtimes force an ugly choice between unsandboxed host execution with ambient API keys (LangGraph, CrewAI, n8n) or slow multi-second container startups per step (Docker/E2B). Unifying Lattice's existing isolation primitives into an explicit, fail-closed **3-tier zero-secret confinement model**—where child workloads never hold raw credentials and cannot silently downgrade to weaker isolation—creates a decisive security and latency advantage.

## What Changes

- Define a closed `ConfinementTier` taxonomy (`Tier0WasmPure`, `Tier1HostBrokeredLandlock`, `Tier2MicroVmVsock`, plus explicit opt-in `UnconfinedHost` requiring dedicated operator override) integrated into `execution-backend-orchestration` with fail-closed admission and zero silent tier downgrade. `r[lattice.confinement.tier_selection]`
- Enforce **Tier 0** default routing for pure transforms, parsers, and tool adapters onto import-free Wasmtime components (`lattice:operation-pack/operation@1.0.0`) emitting typed `effect_intents` with sub-millisecond cold starts and zero FS/net/clock/env imports. `r[lattice.confinement.tier0_wasm_pure]`
- Harden **Tier 1** local host execution by combining `cap-std` directory-descriptor FS confinement, Linux Landlock/seccomp/netns confinement applied in a safe-Rust launcher boundary around `bounded-exec` (preserving `bounded-exec`'s process-mechanics-only boundary and workspace `unsafe_code = "forbid"`), and a **host-brokered HTTP/credential proxy** so child processes never receive raw API keys, bearer tokens, or ambient environment variables. `r[lattice.confinement.tier1_host_broker_landlock]`
- Wire **Tier 2** automatic ephemeral microVM dispatch for untrusted code execution and coding-agent nodes via `vm_profile` (`network: none`), `vsock` guest gateway, and host `model_gateway` with host-authoritative deadlines and budget enforcement. `r[lattice.confinement.tier2_microvm_vsock]`
- Record exact confinement-evidence receipts (`confinement_tier`, kernel/VMM enforcement observations, zero-secret broker verification, and scoped non-claims) in every persisted run attempt. `r[lattice.confinement.evidence_receipts]`

## Impact

- New: `crates/lattice-core/src/confinement.rs` (pure tier-selection matrix, downgrade refusal, and receipt schema), `src/capability/http_credential_broker.rs` (loopback/Unix-socket host HTTP proxy injecting credentials solely onto admitted URL/method tuples), `src/process/landlock_profile.rs` (safe-Rust Linux Landlock/seccomp policy builder and confinement launcher invoked via `bounded-exec` without violating `unsafe_code = "forbid"`), `docs/tiered-confinement.md`.
- Changed: `src/execution_binding/`, `src/operation/`, `src/credentials.rs` (default to host-brokered delivery rather than child env injection for Tier 1), `src/vm_profile/` (wire workflow-node Tier 2 dispatch), `docs/go-to-market.md` (replace blanket non-sandbox disclaimer with exact per-tier security boundaries and non-claims).
- Compatibility: Existing host-shell workflows opt into `UnconfinedHost` explicitly via operator profile (`allow_unconfined_host = true`) so nothing breaks silently while new workflows default to strict tiered confinement.

## Out of Scope

- Claiming formal kernel-bug immunity or side-channel (Spectre/Meltdown) resistance on shared physical hardware.
- Supporting Tier 1 Linux Landlock on non-Linux hosts (non-Linux platforms MUST fail closed when Tier 1 Landlock is required rather than silently downgrading).
- Unbounded arbitrary internet egress from Tier 2 microVMs.
