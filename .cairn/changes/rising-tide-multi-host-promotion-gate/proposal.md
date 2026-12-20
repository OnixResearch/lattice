# Rising-Tide Multi-Host Evidence-Boundary & Anti-Substitution Promotion Gate

## Why

Aspen's `qualify-golden-multihost-fabric-proof` and the fleet-wide Rising-Tide Mandate designate `OnixResearch/lattice` as the single zero-glue fleet qualification orchestrator. Prior to this change, `lattice-workflow-contract` validated structural workflow admission and lifecycle observations, but did not encode a fail-closed Rising-Tide promotion gate preventing:

1. Cross-class evidence substitution (e.g., offering `cassette_replay` or `hermetic_local_vm` for `fresh_physical_host`, or offering bare-metal `fresh_physical_host` for a VM qualification row).
2. Same-host or loopback substitution for multi-host physical qualification (multiple endpoints on one physical host ID, distinct host IDs sharing one routable IP/host, or loopback/unspecified addresses).
3. Shell or Python glue executables (`.sh`, `.py`, `.bash`, `sh`, `bash`, `python`, `python3`, or `env`-wrapped invocations) masquerading as compiled zero-glue orchestration stages.
4. Promotion when any stage has a non-`passed` outcome, when an observation omits explicit `non_claims`, or when the observed stage set is empty.

## What Changes

- Add pure `#![no_std]` module `rising_tide` (`crates/lattice-workflow-contract/src/rising/tide.rs`, re-exported from `crates/lattice-workflow-contract/src/lib.rs`) providing:
  - `EvidenceProvenanceClass` (`FreshPhysicalHost`, `DeterministicChaosControlVm`, `HermeticLocalVm`, `CassetteReplay`) with exhaustive, strictly non-substitutable `satisfies(required) -> bool`.
  - `RisingTidePromotionGate` (`#[serde(deny_unknown_fields)]`) encoding `required_provenance`, `min_distinct_physical_hosts`, `forbid_shell_glue`, `require_non_claims`, and `fail_closed_on_stage_error`.
  - `StageExecutionStatus`, `HostEndpointObservation`, and `StageEvidenceObservation` (`#[serde(deny_unknown_fields)]`).
  - Pure `evaluate_rising_tide_promotion_gate(gate, observations) -> RisingTideGateVerdict` emitting typed `RisingTideViolation` entries with stable wire codes: `E_RT_EMPTY_STAGE_SET`, `E_RT_PROVENANCE_SUBSTITUTION`, `E_RT_CASSETTE_REPLAY_NOT_FRESH`, `E_RT_SAME_HOST_SUBSTITUTION`, `E_RT_SHELL_GLUE_FORBIDDEN`, `E_RT_MISSING_NON_CLAIMS`, and `E_RT_STAGE_FAILED_NO_PROMOTION`.
- Add comprehensive positive and fail-closed negative-control conformance tests in `crates/lattice-workflow-contract/tests/rising-tide-gate.rs`.

## Impact

- **Contract crate (`lattice-workflow-contract`)**: Strictly additive `#![no_std]` + `alloc` surface with `#![forbid(unsafe_code)]` and zero new dependencies; existing `source-boundary.rs` and `producer-fixtures.rs` guarantees remain intact.
- **Core crate (`lattice-core`)**: Unchanged; `lattice-core`'s admitted dependency boundary (`tests/test_lattice_core_boundary.rs`) is preserved with zero duplicated logic.
- **Consumers (Lattice, Aspen, Kiln)**: Can enforce identical fail-closed multi-host and ChaosControl VM promotion gates directly from the shared versioned contract crate.

## Non-Claims

- Evaluating a `RisingTidePromotionGate` does not independently attest host hardware identity or network routing; callers remain responsible for authenticated evidence collection from participating hosts or ChaosControl VMs.
- Passing a promotion gate does not establish release readiness outside the declared stage evidence and non-claims.
