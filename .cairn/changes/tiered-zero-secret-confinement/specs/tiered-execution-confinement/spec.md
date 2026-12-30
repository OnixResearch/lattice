# Tiered Execution Confinement Specification

## ADDED Requirements

### Requirement: Closed confinement tier selection without silent downgrade
r[lattice.confinement.tier_selection] Lattice MUST classify every executable node into one closed `ConfinementTier` (`Tier0WasmPure`, `Tier1HostBrokeredLandlock`, `Tier2MicroVmVsock`, or explicit opt-in `UnconfinedHost`). Admission MUST fail closed with `ConfinementUnavailable` whenever the host lacks required enforcement capabilities for the admitted tier, and MUST NEVER silently downgrade to a weaker tier or `UnconfinedHost`.

#### Scenario: Missing isolation capability fails closed without fallback
r[lattice.confinement.tier_selection.scenario.no_silent_downgrade]
- GIVEN a workflow node requiring `Tier1HostBrokeredLandlock` or `Tier2MicroVmVsock` on a host where the required kernel Landlock ABI or VMM/KVM capability is unavailable
- WHEN Lattice admits the node for execution
- THEN admission MUST fail closed with a typed `ConfinementUnavailable` error before any process spawns, and MUST NOT fall back to `UnconfinedHost`

### Requirement: Tier 0 import-free Wasmtime execution
r[lattice.confinement.tier0_wasm_pure] Nodes admitted as `Tier0WasmPure` MUST execute exclusively inside `hardened-wasmtime-runtime` against the import-free `lattice:operation-pack/operation@1.0.0` world with explicit fuel, memory, stack, and deadline bounds, returning only `pure_result` or typed `effect_intents` that re-enter Lattice effect authority.

#### Scenario: Pure Wasm node cannot access host resources
r[lattice.confinement.tier0_wasm_pure.scenario.zero_imports]
- GIVEN a Wasmtime component declaring a WASI filesystem, socket, clock, or environment import
- WHEN admitted under `Tier0WasmPure`
- THEN admission MUST reject the component before instantiation with zero host effects

### Requirement: Tier 1 Landlock filesystem confinement and zero-secret host HTTP broker
r[lattice.confinement.tier1_host_broker_landlock] Nodes admitted as `Tier1HostBrokeredLandlock` MUST execute through `bounded-exec` wrapped by a safe-Rust Linux Landlock/seccomp confinement launcher (preserving `unsafe_code = "forbid"` in the Lattice workspace and keeping `bounded-exec` product-neutral) with Landlock filesystem rules restricted strictly to declared `allowed_roots`, a restrictive seccomp profile, clear environment, and host-brokered HTTP credential injection so raw credential bytes are never present in child process environment variables or arguments.

#### Scenario: Child process accesses authorized API via broker without seeing raw secret
r[lattice.confinement.tier1_host_broker_landlock.scenario.zero_secret_broker]
- GIVEN a Tier 1 node granted access to `POST https://api.example.test/v1/items` with credential reference `cred:example_token` and `allowed_roots = ["/work/input"]`
- WHEN the child process inspects its own environment, calls the admitted endpoint through the host broker, attempts to call an unadmitted host, and attempts to read `/etc/passwd`
- THEN the child environment MUST contain zero bytes of the resolved secret, the admitted broker request MUST succeed with the host-injected header, the unadmitted host request MUST be refused by the broker with HTTP 403, and the `/etc/passwd` read MUST be denied by Landlock

### Requirement: Tier 2 ephemeral microVM dispatch over vsock
r[lattice.confinement.tier2_microvm_vsock] Nodes admitted as `Tier2MicroVmVsock` MUST bind an admitted `lattice.vm-execution-profile.v1` (`network: none`) and `lattice.vm-attempt-binding.v1`, route all model and workflow-exchange traffic strictly through host `vsock` gateways (`model_gateway` and `workflow_exchange`), enforce host-authoritative deadlines, and prohibit raw credentials inside the guest.

#### Scenario: Untrusted coding agent executes inside no-NIC microVM profile
r[lattice.confinement.tier2_microvm_vsock.scenario.guest_no_secret]
- GIVEN a workflow node configured with `confinement = "tier2_microvm"`
- WHEN Lattice prepares and binds the execution attempt
- THEN the bound attempt MUST enforce `network: false`, inject zero credentials into the guest, bind the host `model_gateway` vsock port, and refuse execution before launch if the host gateway is unreachable

### Requirement: Per-attempt confinement evidence receipts
r[lattice.confinement.evidence_receipts] Every persisted node attempt MUST record a metadata-only `ConfinementReceipt` stating the requested tier, admitted tier, observed enforcement mechanisms, `raw_secrets_injected_to_child` flag, and explicit scoped non-claims, omitting all secret material and private payloads.

#### Scenario: Run inspection surfaces exact confinement receipt
r[lattice.confinement.evidence_receipts.scenario.inspect_receipt]
- GIVEN completed runs across Tier 0, Tier 1, and explicit `UnconfinedHost` nodes
- WHEN `lattice runs show <run_id> --output json` inspects each run
- THEN every attempt record MUST report its exact `ConfinementReceipt` and scoped non-claims without leaking secret values or raw payloads
