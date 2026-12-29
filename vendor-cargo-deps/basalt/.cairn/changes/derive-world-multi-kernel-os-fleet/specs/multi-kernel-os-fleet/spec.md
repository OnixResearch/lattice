# Kernel-Agnostic Multi-OS & Fleet Generation Continuum Specification

## Purpose

Defines the mandatory policy-projection admission, fail-closed substrate capability lowering, and zero-exclusion whole-generation sealing contracts for Derive-the-World Wave 12.

## Requirements

### Requirement: Mandatory Basalt Policy Projection Admission
Every OnixOS host generation derivation MUST carry a Basalt policy projection admitted prior to enforcement, using canonical lowercase 64-hex BLAKE3 digests (`content-identity-core`), and MUST deny non-admitted or invalid policies fail-closed.

#### Scenario: Non-admitted policy blocks host generation lowering
- **GIVEN** a host intent referencing a policy projection that failed Basalt admission
- **WHEN** Wave 12 lowering executes
- **THEN** lowering terminates fail-closed and never emits a `composefs` generation seal.

### Requirement: Fail-Closed Multi-Kernel Lowering & Zero-Exclusion Generation Sealing
`TargetProfile`, `ServiceIR`, `NetworkPolicyIR` (`nftables` / `pf`), and `BootGenerationIR` MUST pass `SubstrateCapabilityMatrix` validation and emit a zero-exclusion sealed generation root (`GENERATION_SEAL=ZERO_EXCLUSION`).

#### Scenario: Unsupported substrate capability or seal exclusion fails gate
- **GIVEN** a host generation with either an unsupported capability on the target substrate or a non-empty watchdog exclusion list
- **WHEN** the Wave 12 sealing check executes
- **THEN** the gate emits `GENERATION_SEAL=FAIL` and halts deployment.
