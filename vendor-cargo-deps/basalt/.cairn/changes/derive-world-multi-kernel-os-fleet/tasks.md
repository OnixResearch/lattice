# Tasks: Derive-the-World Wave 12 — Kernel-Agnostic Multi-OS & Fleet Generation Continuum

## 1. Basalt Policy Projection & Execution-Brake Binding
- [x] 1.1 Bind `content-identity-core` canonical lowercase BLAKE3 digests to OnixOS generation seal roots and `BasaltPolicyProjection` admission receipts.
- [x] 1.2 Enforce bound-action approval matrix and execution brakes (`add-bound-action-approval-matrix-and-execution-brakes`) on every host activation and rollback transition.

## 2. Multi-Kernel Lowering & Zero-Exclusion Sealing Verification
- [x] 2.1 Verify `TargetProfile`, `ServiceIR`, `SubstrateCapabilityMatrix`, `NetworkPolicyIR` (`nftables` + `pf`), `BootGenerationIR`, and `composefs` projection contracts in Wave 12 Lattice workflow.
- [x] 2.2 Gate promotion on `GENERATION_SEAL=ZERO_EXCLUSION` and ChaosControl Wave 10 3-node cohort boot before `onix-deploy`.

## 3. OnixOS Follow-up After Active Claim Release
- [x] 3.1 Once Kiln claim `35383a28ec3020905dc9bb8afdee28f7c4876b6434f608d26e6938b8d9996b50` on `onixresearch/onixos .cairn` releases, link the peer Cairn node directly inside `onixcomputer/OnixOS` (linked at `6f09147f`).
