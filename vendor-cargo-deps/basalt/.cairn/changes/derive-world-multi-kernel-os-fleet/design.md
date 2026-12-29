# Design: Wave 12 — Kernel-Agnostic Multi-OS & Fleet Generation Continuum

## Floating Host Derivation

```text
host_generation_blake3 = lower_and_seal(
    target_profile,                 # x86_64-linux / aarch64-linux / bsd
    service_ir + capability_contract,
    network_policy_ir,              # lowers to nftables OR pf
    boot_generation_ir,             # multi-kernel bundle + composefs projection
    basalt_admitted_policy_proj,    # mandatory admission + execution-brake matrix
    substrate_capability_matrix     # fail-closed capability verification
) -> (sealed_generation_root, zero_exclusion_watchdog_manifest)
```

## Key Invariants

1. **Mandatory Policy Projection Admission (`basalt`)**: Non-admitted or malformed policies deny before lowering or replay (`0e20778`, `b1e2626`). All BLAKE3 digests enforce canonical lowercase hex via `content-identity-core` (`d06b1c2`).
2. **Fail-Closed Substrate Capability Matrix (`onixos`)**: Any service credential mode, hardening option, or network primitive unsupported by the target substrate (`linux-systemd`, `nftables`, `pf`) fails closed at lowering time (`6e7505d9`, `5f10f9ed`, `0b181b12`).
3. **Zero-Exclusion Whole-Generation Sealing (`onixos`)**: `lib/host.ncl` and `lib/composefs.ncl` seal the complete post-`_top_script` materialized generation tree with zero watchdog exclusions (`99c68e2e`, `92a35ba8`).
4. **Cohort-Before-Metal Gate (`onix-core` + ChaosControl Wave 10)**: Multi-arch `mantle-fleet` artifacts boot inside ChaosControl's 3-node OnixOS cohort before `onix-deploy` switches physical hosts.
