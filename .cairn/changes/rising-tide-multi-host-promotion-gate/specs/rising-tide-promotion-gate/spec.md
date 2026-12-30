# Rising-Tide Multi-Host Promotion Gate Requirements

## ADDED Requirements

### Requirement: Strictly non-substitutable evidence provenance classes

r[lattice.rising_tide.provenance_non_substitution] `evaluate_rising_tide_promotion_gate` MUST enforce strict non-substitutable `EvidenceProvenanceClass` matching where each class satisfies only itself, failing closed with `E_RT_CASSETTE_REPLAY_NOT_FRESH` when `cassette_replay` is offered for a non-cassette gate and `E_RT_PROVENANCE_SUBSTITUTION` for any other cross-class mismatch.

#### Scenario: Cassette replay is rejected for fresh physical host promotion

- **GIVEN** a `RisingTidePromotionGate` requiring `fresh_physical_host` provenance
- **WHEN** a stage observation supplies `cassette_replay` provenance
- **THEN** `evaluate_rising_tide_promotion_gate` MUST deny promotion and emit `E_RT_CASSETTE_REPLAY_NOT_FRESH`

#### Scenario: Bare-metal observation cannot substitute for ChaosControl VM qualification

- **GIVEN** a `RisingTidePromotionGate` requiring `deterministic_chaos_control_vm` provenance
- **WHEN** a stage observation supplies `fresh_physical_host` provenance
- **THEN** `evaluate_rising_tide_promotion_gate` MUST deny promotion and emit `E_RT_PROVENANCE_SUBSTITUTION`

### Requirement: Distinct physical host independence without loopback or address aliasing

r[lattice.rising_tide.multi_host_independence] `evaluate_rising_tide_promotion_gate` MUST require at least `min_distinct_physical_hosts` distinct physical host IDs backed by distinct canonical non-loopback, non-unspecified routable endpoints, failing closed with `E_RT_SAME_HOST_SUBSTITUTION` whenever endpoints share a host ID, share a canonical address, or use loopback/unspecified addresses.

#### Scenario: Distinct host IDs sharing one routable IP fail closed

- **GIVEN** a `RisingTidePromotionGate` with `min_distinct_physical_hosts = 2`
- **WHEN** two observed host endpoints report distinct host IDs that canonicalize to the same routable IP address or to a loopback address
- **THEN** `evaluate_rising_tide_promotion_gate` MUST deny promotion and emit `E_RT_SAME_HOST_SUBSTITUTION`

### Requirement: Zero-glue stage enforcement and fail-closed evidence completeness

r[lattice.rising_tide.zero_glue_and_fail_closed] `evaluate_rising_tide_promotion_gate` MUST fail closed on empty observation sets (`E_RT_EMPTY_STAGE_SET`), shell or Python glue executables including `env`-wrapped invocations when `forbid_shell_glue` is true (`E_RT_SHELL_GLUE_FORBIDDEN`), missing `non_claims` when `require_non_claims` is true (`E_RT_MISSING_NON_CLAIMS`), and any non-`passed` stage when `fail_closed_on_stage_error` is true (`E_RT_STAGE_FAILED_NO_PROMOTION`).

#### Scenario: Shell or Python glue executable is rejected

- **GIVEN** a `RisingTidePromotionGate` with `forbid_shell_glue = true`
- **WHEN** a stage observation records a `.sh`, `.py`, `bash`, `python3`, or `env`-wrapped glue executable
- **THEN** `evaluate_rising_tide_promotion_gate` MUST deny promotion and emit `E_RT_SHELL_GLUE_FORBIDDEN`

#### Scenario: Empty stage set, missing non-claims, or failed stage denies promotion

- **GIVEN** a strict `RisingTidePromotionGate` with `require_non_claims = true` and `fail_closed_on_stage_error = true`
- **WHEN** observations are empty, omit `non_claims`, or include a non-`passed` stage status
- **THEN** `evaluate_rising_tide_promotion_gate` MUST deny promotion and emit `E_RT_EMPTY_STAGE_SET`, `E_RT_MISSING_NON_CLAIMS`, or `E_RT_STAGE_FAILED_NO_PROMOTION` accordingly
