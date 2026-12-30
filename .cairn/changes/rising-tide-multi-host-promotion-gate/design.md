# Design: Rising-Tide Multi-Host Evidence-Boundary & Anti-Substitution Promotion Gate

## Pure `#![no_std]` Contract Module (`crates/lattice-workflow-contract/src/rising/tide.rs`)

- **Schema**: `RISING_TIDE_GATE_SCHEMA = "lattice.rising-tide-promotion-gate.v1"`.
- **Boundary**: Pure `#![no_std]` + `alloc` with `#![forbid(unsafe_code)]`, zero new dependencies, re-exported from `crates/lattice-workflow-contract/src/lib.rs` so Lattice, Aspen, and Kiln share identical fail-closed promotion semantics without touching `lattice-core`'s admitted dependency boundary.

## Core Types & Fail-Closed Rules

1. **Non-Substitutable Provenance (`EvidenceProvenanceClass`)**:
   - Closed enum `{ FreshPhysicalHost, DeterministicChaosControlVm, HermeticLocalVm, CassetteReplay }`.
   - `satisfies(required)` is strictly diagonal (each class satisfies only itself; cassette replay never satisfies fresh/VM execution, and bare-metal never substitutes for a VM qualification row).
   - Emits `E_RT_CASSETTE_REPLAY_NOT_FRESH` when cassette replay is offered for a non-cassette target and `E_RT_PROVENANCE_SUBSTITUTION` for other cross-class mismatches.
2. **Multi-Host Physical Independence (`HostEndpointObservation`)**:
   - Validates `min_distinct_physical_hosts` across distinct normalized `host_id`s and distinct canonicalized non-loopback, non-unspecified routable addresses (rejecting IPv4/IPv6 loopback, unspecified addresses, multi-label hex host aliases, or duplicate addresses shared across host IDs with `E_RT_SAME_HOST_SUBSTITUTION`).
3. **Zero-Glue Stage Enforcement (`is_forbidden_shell_glue_executable`)**:
   - When `forbid_shell_glue` is enabled, rejects `.sh`, `.py`, `.bash`, `sh`, `bash`, `python`, `python3`, and `env`-wrapped (including split-string/signal flags) invocations with `E_RT_SHELL_GLUE_FORBIDDEN`.
4. **Fail-Closed Completeness & Stage Outcomes**:
   - Rejects empty observation sets (`E_RT_EMPTY_STAGE_SET`), missing `non_claims` when `require_non_claims` is set (`E_RT_MISSING_NON_CLAIMS`), and any non-`passed` stage when `fail_closed_on_stage_error` is set (`E_RT_STAGE_FAILED_NO_PROMOTION`).
   - All wire policy and observation structs enforce `#[serde(deny_unknown_fields)]`.

## Verification Plan

- Positive and negative-control conformance tests in `crates/lattice-workflow-contract/tests/rising-tide-gate.rs` covering every violation code, address canonicalization edge cases, and `env` wrapper evasion attempts.
- Existing `source-boundary.rs`, `producer-fixtures.rs`, and `lattice-core` dependency boundary tests remain green.
