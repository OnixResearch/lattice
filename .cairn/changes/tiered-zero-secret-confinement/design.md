# Design: Tiered Zero-Secret Execution Confinement (Wasm, Landlock/Host-Broker, MicroVM)

## Context

Lattice already has:
- `src/operation_pack/wasm.rs` (`hardened-wasmtime-runtime`): zero-import Wasmtime component execution with fuel, memory, and stack bounds emitting pure `effect_intents`.
- `src/execution_binding/` and `docs/execution-backend-orchestration.md`: pure Animus backend selection selecting the weakest compatible backend from explicit requirement profiles without overriding Lattice authority.
- `src/vm_profile/` and `src/model_gateway/`: Cloud Hypervisor `network: none` guest execution with `vsock` forwarding and host-held credentials.
- `cap-std` and `bounded-exec`: directory-descriptor FS capabilities and bounded subprocess execution.

However, shell/HTTP/agent nodes currently inherit host syscall surface and receive resolved secrets via environment injection when configured, preventing Lattice from offering zero-secret confinement by default.

## Decision 1: Closed `ConfinementTier` lattice with strictly monotonic enforcement

`crates/lattice-core/src/confinement.rs` defines an ordered closed enum:
- `Tier0WasmPure` — import-free Wasmtime component; no host syscalls, no secrets, outputs `pure_result` or `effect_intents`.
- `Tier1HostBrokeredLandlock` — Linux Landlock FS allowlist matching `allowed_roots` + seccomp syscall filter + network namespace/proxy restriction + host-brokered HTTP/credential injection. Because `vendor-cargo-deps/bounded-exec` explicitly owns process mechanics only (leaving sandbox, seccomp, and namespace policy to consumers) and `[workspace.lints.rust]` enforces `unsafe_code = "forbid"`, Tier 1 applies Landlock/seccomp via an audited safe-Rust confinement crate or dedicated Linux confinement launcher binary spawned through `bounded-exec`, keeping zero `unsafe` code inside the Lattice workspace and leaving `bounded-exec` product-neutral.
- `Tier2MicroVmVsock` — ephemeral Cloud Hypervisor microVM (`network: none`) communicating solely via `vsock` to host `workflow-exchange` and `model-gateway`.
- `UnconfinedHost` — legacy trusted host process; refused unless the operator's authority profile explicitly sets `allow_unconfined_host = true` for that exact `workflow_revision` and node.

If a node's requirement profile mandates `Tier1` or `Tier2` and the host lacks kernel Landlock support or Cloud Hypervisor/KVM, admission MUST fail closed with `ConfinementUnavailable { required, observed }`—never silently falling back to `UnconfinedHost`.

## Decision 2: Zero-secret host HTTP/credential broker for Tier 1

Instead of injecting raw API keys (`OPENAI_API_KEY`, `GITHUB_TOKEN`) into child process environments:
1. The host starts a per-attempt Unix-socket (or loopback ephemeral) proxy (`src/capability/http_credential_broker.rs`) bound to the node's exact admitted `(scheme, host, port, path_prefix, method)` HTTP grants.
2. The child receives only `LATTICE_HTTP_BROKER_SOCKET` and opaque handle identifiers—never raw secret bytes.
3. For every outbound request, the host broker verifies the target against the admitted grant, resolves the credential in host memory via `secretspec` / `credentials.rs`, attaches the exact `Authorization` / header, enforces byte and timeout limits, scrubs any echoed credential from the response via `secret-screen-core`, and zeroes temporary secret buffers with `zeroize`.

Even a fully compromised Tier 1 subprocess cannot exfiltrate raw credentials or call unauthorized hosts.

## Decision 3: Seamless Tier 2 microVM dispatch for untrusted code and coding agents

Workflow nodes marked `untrusted = true` or requiring arbitrary shell/compiler toolchains with `isolation = microvm` are routed directly through the existing `vm_profile` (`lattice.vm-execution-profile.v1`), `vm_attempt_binding` (`lattice.vm-attempt-binding.v1`), guest `vsock` workflow exchange, and host `model_gateway`. Workspace inputs are mounted strictly via verified read-only or ephemeral copy-on-write `virtio-blk-raw` snapshots; outputs are extracted and verified back into `LatticeCaBaoStore` after VM teardown.

## Decision 4: Per-attempt confinement evidence receipts

Every durable attempt record stores `ConfinementReceipt`:
- `requested_tier`, `admitted_tier`, `enforced_mechanisms` (`wasmtime_zero_import`, `landlock_abi_vN`, `seccomp_bpf`, `host_http_broker`, `cloud_hypervisor_vsock`)
- `raw_secrets_injected_to_child: false` (verified invariant for Tiers 0/1/2)
- Explicit `non_claims` tailored to the exact enforced tier.

## Evidence classes

- Q0: Pure core tests proving strict tier ordering, zero silent downgrade, `allow_unconfined_host` fail-closed gating, and broker URL/header admission rules.
- Q1: Linux integration tests verifying (a) Tier 0 Wasmtime rejects any import, (b) Tier 1 Landlock blocks reads/writes outside `allowed_roots` and child env contains zero raw secret bytes while authorized brokered HTTP succeeds and unauthorized hosts return 403, and (c) Tier 2 refusal when KVM/CH is absent with zero fallback.

## Non-claims

- Tier 1 Landlock/seccomp confinement depends on the host Linux kernel ABI and does not protect against kernel privilege-escalation vulnerabilities.
- Tier 2 microVM confinement relies on the configured VMM (Cloud Hypervisor) and guest image integrity, and does not prove absence of hypervisor or hardware side-channel bugs.
