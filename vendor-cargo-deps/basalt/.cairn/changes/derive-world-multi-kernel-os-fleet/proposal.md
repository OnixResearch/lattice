# Change: Derive-the-World Wave 12 — Kernel-Agnostic Multi-OS & Fleet Generation Continuum

## Why

Traditional host deployment treats OS configurations, firewall rules, service supervisors, and authorization policies as mutable per-distro scripts. Remote commits across the OS & policy stack now provide every primitive needed to turn an entire multi-kernel, multi-arch fleet into a **floating functional derivation**:

1. **`onixcomputer/OnixOS` (`0b181b12`, `3b504a38`, `6e7505d9`, `760cbb0d`, `92a35ba8`, `99c68e2e`)**: Shipped an 8-node kernel-agnostic system layer (`204fa410`): `TargetProfile` + `StoreRef` (`760cbb0d`), kernel-neutral `ServiceIR` + `CapabilityContract` + fail-closed `SubstrateCapabilityMatrix` + `linux-systemd` adapter (`6e7505d9`), kernel-neutral `NetworkPolicyIR` lowering to both Linux `nftables` and BSD `pf` + multi-kernel `BootGenerationIR` + `composefs` projection (`3b504a38`, `0b181b12`), and zero-exclusion whole-generation tree sealing (`99c68e2e`, `92a35ba8`).
2. **`onixcomputer/onix-core` (`3683a2e1`, `f62f3fd9`, `bc096d2e`)**: Runs real `x86_64` + `aarch64` (`britton-mac-pro`) `mantle-fleet` + `rustc-wrapper` hosts and `aspen1` Path B deployments.
3. **`OnixResearch/basalt` (`d06b1c2`, `4622660`, `2fa37ed`, `0e20778`, `b1e2626`)**: Unified `content-identity-core` BLAKE3 validation/decoding, mandatory policy projection admission before enforcement, and `add-bound-action-approval-matrix-and-execution-brakes`.
4. **`dots-onixos` (`d008200`)**: Declarative fleet agent-client modules bound to the same host derivations.

## Upstream Claim Coordination Note (Rising-Tide Hygiene)

`onixresearch/onixos .cairn` is currently held by active Kiln Raft claim `35383a28ec3020905dc9bb8afdee28f7c4876b6434f608d26e6938b8d9996b50` (`antigravity-e2105b03`, Node 3 `mantle-merkle-generation-and-onix-activate`). Per Rising-Tide rules, Wave 12 does not collide with that claim; it anchors its upstream policy-projection & execution-brake change here in `OnixResearch/basalt` and logs the exact `onixos` claim blocker for follow-up once released.

## What Changes

Bind Basalt's mandatory policy-projection admission and execution brakes to OnixOS's kernel-agnostic `TargetProfile`, `ServiceIR`, `NetworkPolicyIR` (`nftables`/`pf`), `BootGenerationIR`, and zero-exclusion `composefs` whole-generation sealing:
- Every host generation derivation requires an admitted Basalt policy projection (`content-identity-core` canonical lowercase BLAKE3 hex) and explicit execution-brake matrix before activation.
- Rebasing a shared service or firewall intent re-lowers across Linux and BSD substrates, fails closed on any `SubstrateCapabilityMatrix` violation, seals the whole generation tree with zero exclusions (`GENERATION_SEAL=ZERO_EXCLUSION`), and verifies in ChaosControl's 3-node cohort before `onix-deploy`.

## Impact

- Upstream dependency in `basalt`: `add-bound-action-approval-matrix-and-execution-brakes`.
- Downstream consumers: `OnixResearch/kiln` (`derive-world-multi-kernel-os-fleet`, `derive-world-wave12-multi-kernel-os.ncl`), `onixcomputer/OnixOS`, `onixcomputer/onix-core`, `dots-onixos`.
