//! Kernel-agnostic multi-OS generation sealing and cohort-before-metal gating.
//!
//! Binds canonical lowercase 64-hex `BLAKE3` digests (`content-identity-core`) to
//! `OnixOS` generation seal roots, mandatory `BasaltPolicyProjection` admission
//! receipts, bound-action approval matrices, deterministic execution brakes,
//! multi-kernel lowering (`nftables` + `pf`), and `ChaosControl` Wave 10 3-node
//! cohort boot readiness prior to `onix-deploy`.
//!
//! All evaluation is pure, deterministic, clock-free, and network-free. Any
//! non-zero watchdog exclusion, tripped execution brake, unbound or substituted
//! transition action, unsupported substrate capability, missing `nftables`/`pf`
//! lowering receipt, or missing/failed 3-node cohort boot proof fails closed.

use crate::policy_projection::validate_projection;
use crate::{
    AdmittedPolicy, Policy, SUPPORTED_SCHEMA_VERSION, bounded_non_empty_text,
    is_canonical_blake3_hex,
};
use serde::{Deserialize, Serialize};
use snafu::Snafu;
use std::collections::{BTreeMap, BTreeSet};

/// Wire schema version for sealed `OnixOS` generation roots.
pub const GENERATION_SEAL_SCHEMA_V1: &str = "basalt.generation-seal.v1";

/// Wire schema version for floating host derivation receipts.
pub const FLOATING_HOST_DERIVATION_SCHEMA_V1: &str = "basalt.floating-host-derivation.v1";

/// Canonical marker emitted when a generation seals with zero exclusions.
pub const GENERATION_SEAL_ZERO_EXCLUSION_MARKER: &str = "GENERATION_SEAL=ZERO_EXCLUSION";

/// Canonical marker emitted when a generation seal fails closed.
pub const GENERATION_SEAL_FAIL_MARKER: &str = "GENERATION_SEAL=FAIL";

/// Required `ChaosControl` Wave 10 cohort identifier before `onix-deploy`.
pub const WAVE10_COHORT_WAVE_ID: &str = "wave10-chaoscontrol-hypervisor";

/// Minimum number of distinct passing cohort nodes required prior to `onix-deploy`.
pub const MIN_COHORT_NODES: usize = 3;

/// Maximum byte length of bounded ASCII text fields on generation-seal records.
pub const MAX_GENERATION_SEAL_FIELD_BYTES: usize = 512;

/// Maximum number of approvals admitted in a single [`BoundActionApprovalMatrix`].
pub const MAX_APPROVAL_MATRIX_ENTRIES: usize = 256;

/// Maximum number of blocked argv prefixes admitted in an [`ExecutionBrakePolicy`].
pub const MAX_BLOCKED_ARGV_PREFIXES: usize = 128;

/// Maximum number of services admitted in a single floating host derivation.
pub const MAX_DERIVATION_SERVICES: usize = 128;

/// Maximum number of firewall rules admitted in a [`NetworkPolicyIR`].
pub const MAX_NETWORK_RULES: usize = 512;

/// Maximum number of cohort node boot proofs admitted in a [`ChaosControlCohortReadiness`].
pub const MAX_COHORT_PROOFS: usize = 64;

/// Domain-separation tag for admitted policy projection receipts.
pub const POLICY_PROJECTION_RECEIPT_DOMAIN_V1: &str = "basalt.policy-projection-receipt.v1";

/// Domain-separation tag for sealed generation root digests.
pub const GENERATION_SEAL_ROOT_DOMAIN_V1: &str = "basalt.generation-seal-root.v1";

/// Domain-separation tag for bound host transition effect digests.
pub const HOST_TRANSITION_EFFECT_DOMAIN_V1: &str = "basalt.host-transition-effect.v1";

/// Domain-separation tag for admitted host transition receipts.
pub const HOST_TRANSITION_RECEIPT_DOMAIN_V1: &str = "basalt.host-transition-receipt.v1";

/// Domain-separation tag for floating host derivation receipts.
pub const FLOATING_HOST_DERIVATION_DOMAIN_V1: &str = "basalt.floating-host-derivation.v1";

/// Zero-exclusion generation seal verdict (`GENERATION_SEAL=ZERO_EXCLUSION|FAIL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GenerationSealStatus {
    /// Whole generation tree sealed with zero watchdog exclusions.
    ZeroExclusion,
    /// Generation seal rejected fail-closed.
    Fail,
}

impl GenerationSealStatus {
    /// Return the stable status label (`"ZERO_EXCLUSION"` or `"FAIL"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZeroExclusion => "ZERO_EXCLUSION",
            Self::Fail => "FAIL",
        }
    }

    /// Return the full wire marker (`GENERATION_SEAL=ZERO_EXCLUSION` or `GENERATION_SEAL=FAIL`).
    #[must_use]
    pub const fn as_marker(self) -> &'static str {
        match self {
            Self::ZeroExclusion => GENERATION_SEAL_ZERO_EXCLUSION_MARKER,
            Self::Fail => GENERATION_SEAL_FAIL_MARKER,
        }
    }

    /// Return `true` when the seal status is [`Self::ZeroExclusion`].
    #[must_use]
    pub const fn is_zero_exclusion(self) -> bool {
        matches!(self, Self::ZeroExclusion)
    }
}

/// Host generation lifecycle transition governed by the bound-action approval matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostTransitionKind {
    /// Activate a newly derived host generation.
    Activate,
    /// Roll back a host to a prior verified generation.
    Rollback,
}

impl HostTransitionKind {
    /// Return the stable wire label (`"activate"` or `"rollback"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Activate => "activate",
            Self::Rollback => "rollback",
        }
    }
}

/// Target CPU architecture supported by multi-arch fleet derivations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetArch {
    /// 64-bit `x86_64` host target.
    X86_64,
    /// 64-bit `aarch64` host target (for example `britton-mac-pro`).
    Aarch64,
}

impl TargetArch {
    /// Return the stable architecture label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

/// Target operating-system kernel family for kernel-agnostic lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKernel {
    /// Linux kernel (`linux-systemd` + `nftables`).
    Linux,
    /// BSD kernel (`bsd-rc` + `pf`).
    Bsd,
}

impl TargetKernel {
    /// Return the stable kernel label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Bsd => "bsd",
        }
    }
}

/// Target service supervisor substrate lowered from [`ServiceIR`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSupervisor {
    /// Linux `systemd` supervisor adapter.
    LinuxSystemd,
    /// BSD `rc` supervisor adapter.
    BsdRc,
}

impl ServiceSupervisor {
    /// Return the stable supervisor substrate identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxSystemd => "linux-systemd",
            Self::BsdRc => "bsd-rc",
        }
    }
}

/// Target packet-filter firewall backend lowered from [`NetworkPolicyIR`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FirewallBackend {
    /// Linux `nftables` firewall backend.
    Nftables,
    /// BSD `pf` firewall backend.
    Pf,
}

impl FirewallBackend {
    /// Return the stable firewall backend identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nftables => "nftables",
            Self::Pf => "pf",
        }
    }
}

/// Action applied by a kernel-neutral [`NetworkPolicyRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkRuleAction {
    /// Admit matching packets.
    Allow,
    /// Drop or reject matching packets.
    Deny,
}

impl NetworkRuleAction {
    /// Return the stable action label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// Armed/tripped state of an [`ExecutionBrakePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionBrakeState {
    /// Brake is armed and evaluating transition constraints normally.
    Armed,
    /// Brake is tripped and denies every transition fail-closed.
    Tripped,
}

impl ExecutionBrakeState {
    /// Return the stable brake state label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Armed => "armed",
            Self::Tripped => "tripped",
        }
    }
}

/// Post-effect observation enforcement requirement on an [`ExecutionBrakePolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostEffectVerificationMode {
    /// Transition requires matching post-effect observed-state digest verification.
    Required,
    /// Post-effect observed-state digest verification is optional.
    Optional,
}

/// Admission receipt proving a [`Policy`] passed `BasaltPolicyProjection` validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BasaltPolicyProjectionReceipt {
    /// Verified Basalt policy schema version.
    pub schema_version: String,
    /// Contract identifier selected for this generation seal.
    pub contract_id: String,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the admitted policy projection.
    pub policy_projection_blake3: String,
    /// Whether `validate_projection` accepted the policy.
    pub admitted: bool,
}

impl BasaltPolicyProjectionReceipt {
    /// Admit a [`Policy`] through [`AdmittedPolicy::admit`] and mint its canonical projection receipt.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError::InvalidPolicyProjection`] when the policy fails
    /// projection admission, [`GenerationSealError::InvalidField`] when `contract_id` is
    /// invalid, or [`GenerationSealError::UnknownPolicyContract`] when `contract_id` is absent.
    pub fn admit(
        policy: &Policy,
        contract_id: impl Into<String>,
    ) -> Result<Self, GenerationSealError> {
        let contract_id = contract_id.into();
        validate_text_field("contract_id", &contract_id)?;
        let admitted = AdmittedPolicy::admit(policy.clone())
            .map_err(|_| GenerationSealError::InvalidPolicyProjection)?;
        if admitted.as_policy().contract(&contract_id).is_none() {
            return Err(GenerationSealError::UnknownPolicyContract { contract_id });
        }
        let policy_projection_blake3 =
            compute_policy_projection_digest(admitted.as_policy(), &contract_id);
        Ok(Self {
            schema_version: admitted.as_policy().schema_version.clone(),
            contract_id,
            policy_projection_blake3,
            admitted: true,
        })
    }

    /// Validate this receipt fail-closed without needing the full policy document.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] if admission is `false`, schema mismatches, or the
    /// digest is not canonical lowercase 64-hex `BLAKE3`.
    pub fn validate(&self) -> Result<(), GenerationSealError> {
        if !self.admitted {
            return Err(GenerationSealError::PolicyProjectionNotAdmitted);
        }
        if self.schema_version != SUPPORTED_SCHEMA_VERSION {
            return Err(GenerationSealError::UnsupportedSchemaVersion {
                expected: SUPPORTED_SCHEMA_VERSION,
                actual: self.schema_version.clone(),
            });
        }
        validate_text_field("policy_projection.contract_id", &self.contract_id)?;
        validate_digest(
            "policy_projection.policy_projection_blake3",
            &self.policy_projection_blake3,
        )?;
        Ok(())
    }

    /// Verify that this receipt matches a live [`Policy`] document.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when the live policy fails projection admission,
    /// lacks the contract, or hashes to a different projection digest.
    pub fn verify_against_policy(&self, policy: &Policy) -> Result<(), GenerationSealError> {
        self.validate()?;
        if !validate_projection(policy).is_accepted() {
            return Err(GenerationSealError::InvalidPolicyProjection);
        }
        if policy.contract(&self.contract_id).is_none() {
            return Err(GenerationSealError::UnknownPolicyContract {
                contract_id: self.contract_id.clone(),
            });
        }
        let actual = compute_policy_projection_digest(policy, &self.contract_id);
        if actual != self.policy_projection_blake3 {
            return Err(GenerationSealError::PolicyProjectionDigestMismatch {
                expected: self.policy_projection_blake3.clone(),
                actual,
            });
        }
        Ok(())
    }
}

/// Sealed `OnixOS` generation root bound to a `BasaltPolicyProjectionReceipt` and
/// zero-exclusion watchdog manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationSealRoot {
    /// Wire schema version (`"basalt.generation-seal.v1"`).
    pub schema_version: String,
    /// Target host name owning this generation.
    pub host: String,
    /// Monotonic non-zero generation identifier.
    pub generation_id: u64,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the materialized generation tree.
    pub tree_root_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the watchdog manifest.
    pub watchdog_manifest_blake3: String,
    /// Paths excluded from whole-generation sealing; must be empty for `ZeroExclusion`.
    pub excluded_paths: Vec<String>,
    /// Admitted `BasaltPolicyProjection` receipt bound to this generation.
    pub policy_projection: BasaltPolicyProjectionReceipt,
    /// Computed seal status (`ZeroExclusion` iff `excluded_paths` is empty).
    pub status: GenerationSealStatus,
    /// Canonical lowercase 64-hex `BLAKE3` digest sealing all fields above.
    pub seal_digest: String,
}

impl GenerationSealRoot {
    /// Construct and seal a generation root.
    ///
    /// If `excluded_paths` is non-empty, `status` is recorded as [`GenerationSealStatus::Fail`]
    /// so callers observe `GENERATION_SEAL=FAIL`, and subsequent verification fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when host, generation id, digests, exclusion paths,
    /// or policy projection receipt fail structural validation.
    pub fn seal(
        host: impl Into<String>,
        generation_id: u64,
        tree_root_blake3: impl Into<String>,
        watchdog_manifest_blake3: impl Into<String>,
        excluded_paths: Vec<String>,
        policy_projection: BasaltPolicyProjectionReceipt,
    ) -> Result<Self, GenerationSealError> {
        let host = host.into();
        let tree_root_blake3 = tree_root_blake3.into();
        let watchdog_manifest_blake3 = watchdog_manifest_blake3.into();

        validate_text_field("host", &host)?;
        if generation_id == 0 {
            return Err(GenerationSealError::ZeroGenerationId);
        }
        validate_digest("tree_root_blake3", &tree_root_blake3)?;
        validate_digest("watchdog_manifest_blake3", &watchdog_manifest_blake3)?;
        for path in &excluded_paths {
            validate_text_field("excluded_paths", path)?;
        }
        policy_projection.validate()?;

        let status = if excluded_paths.is_empty() {
            GenerationSealStatus::ZeroExclusion
        } else {
            GenerationSealStatus::Fail
        };

        let mut root = Self {
            schema_version: GENERATION_SEAL_SCHEMA_V1.to_owned(),
            host,
            generation_id,
            tree_root_blake3,
            watchdog_manifest_blake3,
            excluded_paths,
            policy_projection,
            status,
            seal_digest: String::new(),
        };
        root.seal_digest = compute_generation_seal_digest(&root);
        Ok(root)
    }

    /// Return the wire marker (`GENERATION_SEAL=ZERO_EXCLUSION` or `GENERATION_SEAL=FAIL`).
    #[must_use]
    pub const fn status_marker(&self) -> &'static str {
        self.status.as_marker()
    }

    /// Verify schema, canonical digests, policy projection, zero exclusions, and `seal_digest`.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] fail-closed if any invariant fails or exclusions are non-empty.
    pub fn verify_zero_exclusion(&self) -> Result<(), GenerationSealError> {
        if self.schema_version != GENERATION_SEAL_SCHEMA_V1 {
            return Err(GenerationSealError::UnsupportedSchemaVersion {
                expected: GENERATION_SEAL_SCHEMA_V1,
                actual: self.schema_version.clone(),
            });
        }
        validate_text_field("host", &self.host)?;
        if self.generation_id == 0 {
            return Err(GenerationSealError::ZeroGenerationId);
        }
        validate_digest("tree_root_blake3", &self.tree_root_blake3)?;
        validate_digest("watchdog_manifest_blake3", &self.watchdog_manifest_blake3)?;
        validate_digest("seal_digest", &self.seal_digest)?;
        self.policy_projection.validate()?;

        let actual_digest = compute_generation_seal_digest(self);
        if self.seal_digest != actual_digest {
            return Err(GenerationSealError::SealDigestMismatch {
                expected: self.seal_digest.clone(),
                actual: actual_digest,
            });
        }
        if !self.excluded_paths.is_empty() || !self.status.is_zero_exclusion() {
            return Err(GenerationSealError::NonZeroExclusions {
                count: self.excluded_paths.len(),
                marker: GENERATION_SEAL_FAIL_MARKER,
            });
        }
        Ok(())
    }
}

/// Exact bound-action approval entry authorizing one host activation or rollback transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundActionApproval {
    /// Task identifier binding this approval so cross-task reuse is rejected.
    pub task_id: String,
    /// Exact target host authorized by this approval.
    pub host: String,
    /// Exact transition kind (`Activate` or `Rollback`).
    pub transition_kind: HostTransitionKind,
    /// Exact non-zero target generation authorized.
    pub target_generation: u64,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the admitted policy revision.
    pub policy_revision_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` effect digest binding target + sealed payload.
    pub effect_digest_blake3: String,
    /// Exclusive Unix timestamp expiry (half-open: `now_unix_s >= expires_at_exclusive_unix_s` fails).
    pub expires_at_exclusive_unix_s: u64,
}

impl BoundActionApproval {
    /// Validate field bounds and canonical digests on this approval entry.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when any field is malformed or generation is zero.
    pub fn validate(&self) -> Result<(), GenerationSealError> {
        validate_text_field("approval.task_id", &self.task_id)?;
        validate_text_field("approval.host", &self.host)?;
        if self.target_generation == 0 {
            return Err(GenerationSealError::ZeroGenerationId);
        }
        validate_digest(
            "approval.policy_revision_blake3",
            &self.policy_revision_blake3,
        )?;
        validate_digest("approval.effect_digest_blake3", &self.effect_digest_blake3)?;
        Ok(())
    }
}

/// Matrix of exact bound-action approvals enforced on every host activation and rollback.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundActionApprovalMatrix {
    /// Bounded list of exact bound-action approvals.
    pub approvals: Vec<BoundActionApproval>,
}

impl BoundActionApprovalMatrix {
    /// Construct a new matrix from a vector of approvals.
    #[must_use]
    pub const fn new(approvals: Vec<BoundActionApproval>) -> Self {
        Self { approvals }
    }

    /// Authorize `request` fail-closed against exact binding, staleness, and half-open expiry.
    ///
    /// # Errors
    ///
    /// Returns a specific [`GenerationSealError`] distinguishing `UnboundAction`,
    /// `CrossTaskApproval`, `TargetSubstitution`, `PayloadSubstitution`, `StaleGeneration`,
    /// `StalePolicyRevision`, and `ExpiredAtBoundary`.
    pub fn authorize_transition(
        &self,
        request: &HostTransitionRequest,
        expected_effect_digest: &str,
    ) -> Result<&BoundActionApproval, GenerationSealError> {
        if self.approvals.len() > MAX_APPROVAL_MATRIX_ENTRIES {
            return Err(GenerationSealError::CollectionLimitExceeded {
                field: "approval_matrix.approvals",
                count: self.approvals.len(),
                max: MAX_APPROVAL_MATRIX_ENTRIES,
            });
        }
        if self.approvals.is_empty() {
            return Err(GenerationSealError::UnboundAction {
                host: request.host.clone(),
                transition_kind: request.transition_kind,
            });
        }
        for approval in &self.approvals {
            approval.validate()?;
        }

        // Exact match on all binding coordinates first.
        if let Some(exact) = self.approvals.iter().find(|entry| {
            entry.task_id == request.task_id
                && entry.host == request.host
                && entry.transition_kind == request.transition_kind
                && entry.target_generation == request.target_generation
                && entry.policy_revision_blake3 == request.policy_revision_blake3
                && entry.effect_digest_blake3 == expected_effect_digest
        }) {
            if request.now_unix_s >= exact.expires_at_exclusive_unix_s {
                return Err(GenerationSealError::ExpiredAtBoundary {
                    now_unix_s: request.now_unix_s,
                    expires_at_exclusive_unix_s: exact.expires_at_exclusive_unix_s,
                });
            }
            return Ok(exact);
        }

        // Classify the closest adversarial mismatch fail-closed for deterministic audit diagnostics.
        if self.approvals.iter().any(|entry| {
            entry.host == request.host
                && entry.transition_kind == request.transition_kind
                && entry.effect_digest_blake3 == expected_effect_digest
                && entry.task_id != request.task_id
        }) {
            return Err(GenerationSealError::CrossTaskApproval {
                expected_task_id: request.task_id.clone(),
            });
        }
        if self.approvals.iter().any(|entry| {
            entry.task_id == request.task_id
                && (entry.host != request.host || entry.transition_kind != request.transition_kind)
        }) {
            return Err(GenerationSealError::TargetSubstitution {
                host: request.host.clone(),
                transition_kind: request.transition_kind,
            });
        }
        if self.approvals.iter().any(|entry| {
            entry.task_id == request.task_id
                && entry.host == request.host
                && entry.transition_kind == request.transition_kind
                && entry.target_generation != request.target_generation
        }) {
            return Err(GenerationSealError::StaleGeneration {
                requested: request.target_generation,
            });
        }
        if self.approvals.iter().any(|entry| {
            entry.task_id == request.task_id
                && entry.host == request.host
                && entry.transition_kind == request.transition_kind
                && entry.target_generation == request.target_generation
                && entry.policy_revision_blake3 != request.policy_revision_blake3
        }) {
            return Err(GenerationSealError::StalePolicyRevision);
        }
        if self.approvals.iter().any(|entry| {
            entry.task_id == request.task_id
                && entry.host == request.host
                && entry.transition_kind == request.transition_kind
                && entry.target_generation == request.target_generation
                && entry.policy_revision_blake3 == request.policy_revision_blake3
                && entry.effect_digest_blake3 != expected_effect_digest
        }) {
            return Err(GenerationSealError::PayloadSubstitution);
        }

        Err(GenerationSealError::UnboundAction {
            host: request.host.clone(),
            transition_kind: request.transition_kind,
        })
    }
}

/// Deterministic ARTEX execution brake policy enforced before host activation or rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionBrakePolicy {
    /// Whether the brake is armed or tripped.
    pub state: ExecutionBrakeState,
    /// Optional human-readable reason when the brake is tripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trip_reason: Option<String>,
    /// Disallowed command argv prefixes (e.g. `"rm -rf /"`, `"switch-to-configuration"`).
    pub blocked_argv_prefixes: Vec<String>,
    /// Explicit set of hosts permitted to undergo transitions under this brake policy.
    pub allowed_target_hosts: BTreeSet<String>,
    /// Maximum simultaneous transitions permitted (`>= 1`).
    pub max_concurrent_transitions: u32,
    /// Number of currently active transitions.
    pub active_transitions: u32,
    /// Whether post-effect observed-state digest verification is required.
    pub post_effect_mode: PostEffectVerificationMode,
}

impl ExecutionBrakePolicy {
    /// Validate and evaluate this brake policy against `request` fail-closed.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when the brake is tripped, target host is outside
    /// `allowed_target_hosts`, concurrency budget is exhausted, or `command_argv` matches a
    /// blocked argv prefix.
    pub fn enforce(&self, request: &HostTransitionRequest) -> Result<(), GenerationSealError> {
        if self.blocked_argv_prefixes.len() > MAX_BLOCKED_ARGV_PREFIXES {
            return Err(GenerationSealError::CollectionLimitExceeded {
                field: "execution_brake.blocked_argv_prefixes",
                count: self.blocked_argv_prefixes.len(),
                max: MAX_BLOCKED_ARGV_PREFIXES,
            });
        }
        if self.state == ExecutionBrakeState::Tripped {
            return Err(GenerationSealError::ExecutionBrakeTripped {
                reason: self
                    .trip_reason
                    .clone()
                    .unwrap_or_else(|| "execution brake tripped".to_owned()),
            });
        }
        if self.max_concurrent_transitions == 0
            || self.active_transitions >= self.max_concurrent_transitions
        {
            return Err(GenerationSealError::ConcurrencyBrakeTripped {
                active: self.active_transitions,
                max: self.max_concurrent_transitions,
            });
        }
        if !self.allowed_target_hosts.contains(&request.host) {
            return Err(GenerationSealError::TargetHostNotAllowedByBrake {
                host: request.host.clone(),
            });
        }
        if request.command_argv.is_empty() {
            return Err(GenerationSealError::InvalidField {
                field: "request.command_argv",
            });
        }
        let joined = request.command_argv.join(" ");
        for prefix in &self.blocked_argv_prefixes {
            validate_text_field("execution_brake.blocked_argv_prefixes", prefix)?;
            if joined.starts_with(prefix.as_str())
                || request
                    .command_argv
                    .iter()
                    .any(|arg| arg.starts_with(prefix.as_str()))
            {
                return Err(GenerationSealError::BlockedArgvPrefix {
                    prefix: prefix.clone(),
                });
            }
        }
        Ok(())
    }
}

/// Request to activate or roll back a host generation under bound approvals and brakes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostTransitionRequest {
    /// Task identifier owning this host transition.
    pub task_id: String,
    /// Target host name.
    pub host: String,
    /// Activation or rollback transition kind.
    pub transition_kind: HostTransitionKind,
    /// Target generation identifier (`> 0`).
    pub target_generation: u64,
    /// Current generation identifier on the host prior to transition.
    pub current_generation: u64,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the admitted policy revision.
    pub policy_revision_blake3: String,
    /// Zero-exclusion sealed generation root for `target_generation`.
    pub generation_seal: GenerationSealRoot,
    /// Command argv to be inspected by the ARTEX argv-prefix execution brake.
    pub command_argv: Vec<String>,
    /// Explicit evaluation timestamp in Unix seconds (clock-free).
    pub now_unix_s: u64,
}

/// Receipt emitted after a host activation or rollback passes sealing, approval, and brake gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostTransitionReceipt {
    /// Task identifier bound to this transition.
    pub task_id: String,
    /// Target host name.
    pub host: String,
    /// Transition kind (`Activate` or `Rollback`).
    pub transition_kind: HostTransitionKind,
    /// Target generation admitted.
    pub target_generation: u64,
    /// Expected post-effect observed-state digest (bound to generation tree root).
    pub expected_post_effect_blake3: String,
    /// Bound-action effect digest verified against the approval matrix.
    pub effect_digest_blake3: String,
    /// Generation seal status (always `ZeroExclusion` on admitted receipts).
    pub seal_status: GenerationSealStatus,
    /// Canonical lowercase 64-hex `BLAKE3` receipt digest.
    pub receipt_digest: String,
}

impl HostTransitionReceipt {
    /// Verify a post-effect observed-state digest (`Protocolis` pattern) before marking complete.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError::InvalidDigest`] if `observed_digest` is malformed or
    /// [`GenerationSealError::PostEffectObservationDiverged`] if it diverges from the sealed root.
    pub fn verify_post_effect_observation(
        &self,
        observed_digest: &str,
    ) -> Result<VerifiedTransitionObservation, GenerationSealError> {
        validate_digest("observed_post_effect_blake3", observed_digest)?;
        if observed_digest != self.expected_post_effect_blake3 {
            return Err(GenerationSealError::PostEffectObservationDiverged {
                expected: self.expected_post_effect_blake3.clone(),
                observed: observed_digest.to_owned(),
            });
        }
        Ok(VerifiedTransitionObservation {
            host: self.host.clone(),
            transition_kind: self.transition_kind,
            target_generation: self.target_generation,
            observed_state_blake3: observed_digest.to_owned(),
            receipt_digest: self.receipt_digest.clone(),
        })
    }
}

/// Verified post-effect transition completion attestation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedTransitionObservation {
    /// Target host name.
    pub host: String,
    /// Transition kind completed.
    pub transition_kind: HostTransitionKind,
    /// Target generation now observed on the host.
    pub target_generation: u64,
    /// Canonical lowercase 64-hex `BLAKE3` observed state digest.
    pub observed_state_blake3: String,
    /// Receipt digest of the admitted transition.
    pub receipt_digest: String,
}

/// Kernel-agnostic target host profile (`x86_64-linux`, `aarch64-linux` / `britton-mac-pro`, BSD).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetProfile {
    /// Profile identifier (for example `"x86_64-linux"` or `"aarch64-linux"`).
    pub profile_id: String,
    /// Fleet host name (for example `"aspen1"` or `"britton-mac-pro"`).
    pub host: String,
    /// Target CPU architecture.
    pub arch: TargetArch,
    /// Target OS kernel.
    pub kernel: TargetKernel,
    /// Service supervisor substrate.
    pub supervisor: ServiceSupervisor,
    /// Packet-filter firewall backend (`nftables` or `pf`).
    pub firewall: FirewallBackend,
    /// Canonical lowercase 64-hex `BLAKE3` `StoreRef` digest for the target profile closure.
    pub store_ref_blake3: String,
}

impl TargetProfile {
    /// Validate target profile fields and kernel/substrate consistency.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when fields are invalid or kernel/supervisor/firewall
    /// pairing is incompatible.
    pub fn validate(&self) -> Result<(), GenerationSealError> {
        validate_text_field("target_profile.profile_id", &self.profile_id)?;
        validate_text_field("target_profile.host", &self.host)?;
        validate_digest("target_profile.store_ref_blake3", &self.store_ref_blake3)?;
        let compatible = match self.kernel {
            TargetKernel::Linux => {
                self.supervisor == ServiceSupervisor::LinuxSystemd
                    && self.firewall == FirewallBackend::Nftables
            }
            TargetKernel::Bsd => {
                self.supervisor == ServiceSupervisor::BsdRc && self.firewall == FirewallBackend::Pf
            }
        };
        if !compatible {
            return Err(GenerationSealError::IncompatibleTargetSubstrate {
                kernel: self.kernel,
                supervisor: self.supervisor,
                firewall: self.firewall,
            });
        }
        Ok(())
    }
}

/// Kernel-neutral service intermediate representation lowered onto target supervisors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceIR {
    /// Stable service identifier.
    pub service_id: String,
    /// Canonical lowercase 64-hex `BLAKE3` executable `StoreRef` digest.
    pub exec_store_ref_blake3: String,
    /// Required supervisor/hardening capabilities verified against [`SubstrateCapabilityMatrix`].
    pub required_capabilities: BTreeSet<String>,
    /// Listening TCP/UDP ports declared by the service.
    pub ports: Vec<u16>,
}

impl ServiceIR {
    /// Validate `ServiceIR` structural fields.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when identifiers, digests, or capabilities are invalid.
    pub fn validate(&self) -> Result<(), GenerationSealError> {
        validate_text_field("service_ir.service_id", &self.service_id)?;
        validate_digest(
            "service_ir.exec_store_ref_blake3",
            &self.exec_store_ref_blake3,
        )?;
        for cap in &self.required_capabilities {
            validate_text_field("service_ir.required_capabilities", cap)?;
        }
        Ok(())
    }
}

/// Single rule inside a kernel-neutral [`NetworkPolicyIR`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkPolicyRule {
    /// Stable rule identifier.
    pub rule_id: String,
    /// Protocol token (`"tcp"`, `"udp"`, or `"icmp"`).
    pub protocol: String,
    /// Target port (`0` permitted for `icmp`).
    pub port: u16,
    /// Rule disposition (`Allow` or `Deny`).
    pub action: NetworkRuleAction,
    /// Firewall primitives required by this rule, checked against [`SubstrateCapabilityMatrix`].
    pub required_primitives: BTreeSet<String>,
}

/// Kernel-neutral firewall policy IR lowering to both Linux `nftables` and BSD `pf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkPolicyIR {
    /// Stable policy identifier.
    pub policy_id: String,
    /// Default ingress action.
    pub default_ingress: NetworkRuleAction,
    /// Bounded rule table.
    pub rules: Vec<NetworkPolicyRule>,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the lowered Linux `nftables` ruleset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowered_nftables_blake3: Option<String>,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the lowered BSD `pf` ruleset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowered_pf_blake3: Option<String>,
}

impl NetworkPolicyIR {
    /// Validate policy structure and require a valid lowering receipt for `firewall`.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when fields are malformed, rule bounds are exceeded,
    /// or the target firewall lowering digest is absent or non-canonical.
    pub fn validate_for_firewall(
        &self,
        firewall: FirewallBackend,
    ) -> Result<&str, GenerationSealError> {
        validate_text_field("network_policy_ir.policy_id", &self.policy_id)?;
        if self.rules.len() > MAX_NETWORK_RULES {
            return Err(GenerationSealError::CollectionLimitExceeded {
                field: "network_policy_ir.rules",
                count: self.rules.len(),
                max: MAX_NETWORK_RULES,
            });
        }
        for rule in &self.rules {
            validate_text_field("network_policy_ir.rule_id", &rule.rule_id)?;
            if !matches!(rule.protocol.as_str(), "tcp" | "udp" | "icmp") {
                return Err(GenerationSealError::InvalidField {
                    field: "network_policy_ir.protocol",
                });
            }
            for primitive in &rule.required_primitives {
                validate_text_field("network_policy_ir.required_primitives", primitive)?;
            }
        }
        let target_digest = match firewall {
            FirewallBackend::Nftables => self.lowered_nftables_blake3.as_deref(),
            FirewallBackend::Pf => self.lowered_pf_blake3.as_deref(),
        };
        let Some(digest) = target_digest else {
            return Err(GenerationSealError::MissingFirewallLoweringReceipt { firewall });
        };
        validate_digest("network_policy_ir.lowered_digest", digest)?;
        Ok(digest)
    }
}

/// Fail-closed capability matrix verifying service and firewall lowering per substrate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubstrateCapabilityMatrix {
    /// Capabilities supported by each [`ServiceSupervisor`].
    pub supervisor_capabilities: BTreeMap<ServiceSupervisor, BTreeSet<String>>,
    /// Primitives supported by each [`FirewallBackend`].
    pub firewall_primitives: BTreeMap<FirewallBackend, BTreeSet<String>>,
}

impl SubstrateCapabilityMatrix {
    /// Build the default `OnixOS` multi-kernel capability matrix (`linux-systemd`/`nftables` + `bsd-rc`/`pf`).
    #[must_use]
    pub fn default_multi_kernel() -> Self {
        let mut supervisor_capabilities = BTreeMap::new();
        supervisor_capabilities.insert(
            ServiceSupervisor::LinuxSystemd,
            [
                "credential.load",
                "hardening.no-new-privileges",
                "hardening.private-tmp",
                "hardening.protect-system-strict",
                "systemd.dynamic-user",
                "systemd.seccomp-filter",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        );
        supervisor_capabilities.insert(
            ServiceSupervisor::BsdRc,
            [
                "bsd.jail-isolation",
                "credential.load",
                "hardening.no-new-privileges",
                "hardening.private-tmp",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        );

        let mut firewall_primitives = BTreeMap::new();
        firewall_primitives.insert(
            FirewallBackend::Nftables,
            [
                "drop-default",
                "nat-masquerade",
                "rate-limit",
                "stateful-ct",
                "table-inet",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        );
        firewall_primitives.insert(
            FirewallBackend::Pf,
            ["anchor-rules", "drop-default", "nat-masquerade", "stateful-ct"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        );

        Self {
            supervisor_capabilities,
            firewall_primitives,
        }
    }

    /// Verify that `profile.supervisor` supports every capability declared on `service`.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError::UnsupportedSubstrateCapability`] fail-closed if any
    /// required capability is unsupported by `profile.supervisor`.
    pub fn verify_service(
        &self,
        profile: &TargetProfile,
        service: &ServiceIR,
    ) -> Result<(), GenerationSealError> {
        service.validate()?;
        let supported = self.supervisor_capabilities.get(&profile.supervisor);
        for capability in &service.required_capabilities {
            if !supported.is_some_and(|caps| caps.contains(capability)) {
                return Err(GenerationSealError::UnsupportedSubstrateCapability {
                    substrate: profile.supervisor.as_str(),
                    capability: capability.clone(),
                });
            }
        }
        Ok(())
    }

    /// Verify that `profile.firewall` supports every primitive declared in `network_policy`.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError::UnsupportedSubstrateCapability`] fail-closed if any
    /// required firewall primitive is unsupported by `profile.firewall`.
    pub fn verify_network_policy(
        &self,
        profile: &TargetProfile,
        network_policy: &NetworkPolicyIR,
    ) -> Result<(), GenerationSealError> {
        network_policy.validate_for_firewall(profile.firewall)?;
        let supported = self.firewall_primitives.get(&profile.firewall);
        for rule in &network_policy.rules {
            for primitive in &rule.required_primitives {
                if !supported.is_some_and(|prims| prims.contains(primitive)) {
                    return Err(GenerationSealError::UnsupportedSubstrateCapability {
                        substrate: profile.firewall.as_str(),
                        capability: primitive.clone(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// `composefs` read-only projection contract enforcing zero-exclusion generation sealing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposefsProjectionContract {
    /// Canonical lowercase 64-hex `BLAKE3` digest of the `erofs` image.
    pub erofs_image_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the `fs-verity` root.
    pub fsverity_root_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the post-`_top_script` materialized tree.
    pub post_top_script_tree_blake3: String,
    /// Excluded paths; must be empty to satisfy `GENERATION_SEAL=ZERO_EXCLUSION`.
    pub excluded_paths: Vec<String>,
    /// Whether the projected root filesystem is mounted read-only (must be `true`).
    pub read_only_root: bool,
}

impl ComposefsProjectionContract {
    /// Validate canonical digests, read-only root, and zero exclusions fail-closed.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when any digest is malformed, `read_only_root` is
    /// `false`, or `excluded_paths` is non-empty.
    pub fn validate(&self) -> Result<(), GenerationSealError> {
        validate_digest("composefs.erofs_image_blake3", &self.erofs_image_blake3)?;
        validate_digest("composefs.fsverity_root_blake3", &self.fsverity_root_blake3)?;
        validate_digest(
            "composefs.post_top_script_tree_blake3",
            &self.post_top_script_tree_blake3,
        )?;
        if !self.read_only_root {
            return Err(GenerationSealError::ComposefsNotReadOnly);
        }
        if !self.excluded_paths.is_empty() {
            return Err(GenerationSealError::NonZeroExclusions {
                count: self.excluded_paths.len(),
                marker: GENERATION_SEAL_FAIL_MARKER,
            });
        }
        Ok(())
    }
}

/// Multi-kernel boot generation IR pairing kernel/initrd/toplevel with `composefs` projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootGenerationIR {
    /// Monotonic non-zero generation identifier.
    pub generation_id: u64,
    /// Canonical lowercase 64-hex `BLAKE3` kernel image digest.
    pub kernel_image_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` initrd image digest.
    pub initrd_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` toplevel store reference digest.
    pub toplevel_store_ref_blake3: String,
    /// `composefs` read-only zero-exclusion projection contract.
    pub composefs_projection: ComposefsProjectionContract,
}

impl BootGenerationIR {
    /// Validate boot generation digests and embedded `composefs` contract.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] on zero generation id, invalid digests, or failed
    /// `composefs` contract validation.
    pub fn validate(&self) -> Result<(), GenerationSealError> {
        if self.generation_id == 0 {
            return Err(GenerationSealError::ZeroGenerationId);
        }
        validate_digest("boot_ir.kernel_image_blake3", &self.kernel_image_blake3)?;
        validate_digest("boot_ir.initrd_blake3", &self.initrd_blake3)?;
        validate_digest(
            "boot_ir.toplevel_store_ref_blake3",
            &self.toplevel_store_ref_blake3,
        )?;
        self.composefs_projection.validate()?;
        Ok(())
    }
}

/// Per-node boot verification proof inside `ChaosControl` Wave 10's 3-node `OnixOS` cohort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CohortNodeBootProof {
    /// Unique cohort node identifier (for example `"cohort-node-1"`).
    pub node_id: String,
    /// Architecture booted on this cohort node.
    pub arch: TargetArch,
    /// Canonical lowercase 64-hex `BLAKE3` generation tree root booted on this node.
    pub generation_tree_root_blake3: String,
    /// Canonical lowercase 64-hex `BLAKE3` deterministic boot transcript digest.
    pub determinism_digest_blake3: String,
    /// Whether the node booted cleanly and passed all health assertions.
    pub boot_passed: bool,
}

/// `ChaosControl` Wave 10 3-node cohort-before-metal readiness gate required before `onix-deploy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChaosControlCohortReadiness {
    /// Cohort wave identifier (must match [`WAVE10_COHORT_WAVE_ID`]).
    pub wave_id: String,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the cohort manifest.
    pub cohort_manifest_blake3: String,
    /// Minimum required passing cohort nodes (must be `>= 3`).
    pub required_node_count: usize,
    /// Individual cohort node boot proofs.
    pub node_proofs: Vec<CohortNodeBootProof>,
}

impl ChaosControlCohortReadiness {
    /// Verify cohort readiness against `expected_tree_root_blake3` prior to `onix-deploy`.
    ///
    /// # Errors
    ///
    /// Returns [`GenerationSealError`] when the wave id mismatches, fewer than 3 distinct
    /// nodes passed boot, any node failed boot, or any node booted a different generation root.
    pub fn verify_for_generation(
        &self,
        expected_tree_root_blake3: &str,
    ) -> Result<usize, GenerationSealError> {
        if self.wave_id != WAVE10_COHORT_WAVE_ID {
            return Err(GenerationSealError::InvalidCohortWaveId {
                expected: WAVE10_COHORT_WAVE_ID,
                actual: self.wave_id.clone(),
            });
        }
        validate_digest(
            "cohort.cohort_manifest_blake3",
            &self.cohort_manifest_blake3,
        )?;
        validate_digest("expected_tree_root_blake3", expected_tree_root_blake3)?;
        if self.node_proofs.len() > MAX_COHORT_PROOFS {
            return Err(GenerationSealError::CollectionLimitExceeded {
                field: "cohort.node_proofs",
                count: self.node_proofs.len(),
                max: MAX_COHORT_PROOFS,
            });
        }
        let min_required = self.required_node_count.max(MIN_COHORT_NODES);
        let mut verified_nodes = BTreeSet::new();
        for proof in &self.node_proofs {
            validate_text_field("cohort.node_id", &proof.node_id)?;
            validate_digest(
                "cohort.generation_tree_root_blake3",
                &proof.generation_tree_root_blake3,
            )?;
            validate_digest(
                "cohort.determinism_digest_blake3",
                &proof.determinism_digest_blake3,
            )?;
            if !proof.boot_passed {
                return Err(GenerationSealError::CohortNodeBootFailed {
                    node_id: proof.node_id.clone(),
                });
            }
            if proof.generation_tree_root_blake3 != expected_tree_root_blake3 {
                return Err(GenerationSealError::CohortGenerationMismatch {
                    node_id: proof.node_id.clone(),
                });
            }
            if !verified_nodes.insert(proof.node_id.as_str()) {
                return Err(GenerationSealError::DuplicateCohortNode {
                    node_id: proof.node_id.clone(),
                });
            }
        }
        if verified_nodes.len() < min_required {
            return Err(GenerationSealError::InsufficientCohortNodes {
                verified: verified_nodes.len(),
                required: min_required,
            });
        }
        Ok(verified_nodes.len())
    }
}

/// Complete floating host derivation input evaluated before `onix-deploy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloatingHostDerivation {
    /// Target host profile (`x86_64-linux`, `aarch64-linux` / `britton-mac-pro`, or BSD).
    pub target_profile: TargetProfile,
    /// Kernel-neutral services to lower onto `target_profile.supervisor`.
    pub services: Vec<ServiceIR>,
    /// Kernel-neutral firewall policy to lower onto `target_profile.firewall`.
    pub network_policy: NetworkPolicyIR,
    /// Multi-kernel boot generation IR + `composefs` projection contract.
    pub boot_generation: BootGenerationIR,
    /// Fail-closed substrate capability matrix.
    pub capability_matrix: SubstrateCapabilityMatrix,
    /// Host activation or rollback transition request carrying the generation seal root.
    pub transition_request: HostTransitionRequest,
    /// Bound-action approval matrix authorizing the transition.
    pub approval_matrix: BoundActionApprovalMatrix,
    /// Deterministic ARTEX execution brake policy.
    pub execution_brake: ExecutionBrakePolicy,
    /// `ChaosControl` Wave 10 3-node cohort-before-metal boot proof.
    pub cohort_readiness: ChaosControlCohortReadiness,
}

/// Sealed receipt proving a floating host derivation is eligible for `onix-deploy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloatingHostDerivationReceipt {
    /// Wire schema version (`"basalt.floating-host-derivation.v1"`).
    pub schema_version: String,
    /// Target host name.
    pub host: String,
    /// Target architecture.
    pub arch: TargetArch,
    /// Target kernel family.
    pub kernel: TargetKernel,
    /// Target firewall backend.
    pub firewall: FirewallBackend,
    /// Admitted generation identifier.
    pub generation_id: u64,
    /// Zero-exclusion generation seal status.
    pub generation_seal_status: GenerationSealStatus,
    /// Full wire marker (`GENERATION_SEAL=ZERO_EXCLUSION`).
    pub generation_seal_marker: String,
    /// Number of verified `ChaosControl` Wave 10 cohort nodes (`>= 3`).
    pub cohort_verified_nodes: usize,
    /// Admitted host transition receipt.
    pub transition_receipt: HostTransitionReceipt,
    /// Canonical lowercase 64-hex `BLAKE3` digest of the complete floating host derivation.
    pub host_generation_blake3: String,
}

/// Typed fail-closed errors for generation sealing, approvals, brakes, lowering, and cohort gates.
#[derive(Debug, Clone, PartialEq, Eq, Snafu)]
pub enum GenerationSealError {
    /// Policy failed `BasaltPolicyProjection` admission.
    #[snafu(display("policy failed BasaltPolicyProjection admission"))]
    InvalidPolicyProjection,
    /// Policy projection receipt was not admitted.
    #[snafu(display("policy projection receipt is not admitted"))]
    PolicyProjectionNotAdmitted,
    /// Policy did not declare the requested contract identifier.
    #[snafu(display("unknown Basalt policy contract {contract_id:?}"))]
    UnknownPolicyContract {
        /// Requested contract identifier.
        contract_id: String,
    },
    /// Policy projection digest differed from recomputed policy digest.
    #[snafu(display("policy projection digest mismatch: expected {expected}, actual {actual}"))]
    PolicyProjectionDigestMismatch {
        /// Expected digest carried in the receipt.
        expected: String,
        /// Recomputed digest from the policy.
        actual: String,
    },
    /// Wire schema version did not match the supported version.
    #[snafu(display("unsupported schema version {actual:?}, expected {expected:?}"))]
    UnsupportedSchemaVersion {
        /// Expected schema version.
        expected: &'static str,
        /// Observed schema version.
        actual: String,
    },
    /// Text field was empty, oversized, or contained control characters.
    #[snafu(display("invalid field {field}"))]
    InvalidField {
        /// Offending field name.
        field: &'static str,
    },
    /// Digest was not a canonical lowercase 64-hex `BLAKE3` string.
    #[snafu(display("invalid canonical lowercase 64-hex BLAKE3 digest for {field}"))]
    InvalidDigest {
        /// Field name carrying the invalid digest.
        field: &'static str,
    },
    /// Generation identifier was zero.
    #[snafu(display("generation_id must be non-zero"))]
    ZeroGenerationId,
    /// Bounded collection exceeded its configured ceiling.
    #[snafu(display("collection {field} count {count} exceeds maximum {max}"))]
    CollectionLimitExceeded {
        /// Offending collection field name.
        field: &'static str,
        /// Observed length.
        count: usize,
        /// Configured upper bound.
        max: usize,
    },
    /// Recomputed generation seal digest differed from claimed `seal_digest`.
    #[snafu(display("generation seal digest mismatch: expected {expected}, actual {actual}"))]
    SealDigestMismatch {
        /// Claimed digest.
        expected: String,
        /// Recomputed digest.
        actual: String,
    },
    /// One or more paths were excluded from whole-generation sealing (`GENERATION_SEAL=FAIL`).
    #[snafu(display("{marker}: generation seal rejected {count} excluded path(s)"))]
    NonZeroExclusions {
        /// Number of excluded paths detected.
        count: usize,
        /// Emitted wire marker (`GENERATION_SEAL=FAIL`).
        marker: &'static str,
    },
    /// Host transition did not match the sealed generation root's host or generation id.
    #[snafu(display("transition binding mismatch on field {field}"))]
    TransitionSealMismatch {
        /// Offending mismatched field.
        field: &'static str,
    },
    /// No bound-action approval matched the requested host transition.
    #[snafu(display("unbound host transition {transition_kind:?} for host {host:?}"))]
    UnboundAction {
        /// Requested host.
        host: String,
        /// Requested transition kind.
        transition_kind: HostTransitionKind,
    },
    /// Approval belonged to a different task identifier (`cross-task-approval`).
    #[snafu(display("cross-task approval rejected for task {expected_task_id:?}"))]
    CrossTaskApproval {
        /// Task identifier requested by the caller.
        expected_task_id: String,
    },
    /// Approval targeted a different host or transition kind (`target-substitution`).
    #[snafu(display("target substitution rejected for {transition_kind:?} on host {host:?}"))]
    TargetSubstitution {
        /// Requested host.
        host: String,
        /// Requested transition kind.
        transition_kind: HostTransitionKind,
    },
    /// Approval payload/effect digest differed (`payload-substitution`).
    #[snafu(display("payload substitution rejected: effect digest mismatch"))]
    PayloadSubstitution,
    /// Approval bound a different generation (`stale-generation`).
    #[snafu(display("stale generation approval rejected for generation {requested}"))]
    StaleGeneration {
        /// Requested target generation.
        requested: u64,
    },
    /// Approval bound a different policy revision (`stale-policy-revision`).
    #[snafu(display("stale policy revision rejected"))]
    StalePolicyRevision,
    /// Approval expired at or before `now_unix_s` (`expiry-boundary`).
    #[snafu(display(
        "approval expired at boundary: now {now_unix_s} >= expires_at_exclusive {expires_at_exclusive_unix_s}"
    ))]
    ExpiredAtBoundary {
        /// Evaluation timestamp.
        now_unix_s: u64,
        /// Exclusive expiry timestamp.
        expires_at_exclusive_unix_s: u64,
    },
    /// Execution brake was tripped.
    #[snafu(display("execution brake tripped: {reason}"))]
    ExecutionBrakeTripped {
        /// Recorded brake trip reason.
        reason: String,
    },
    /// Concurrency brake rejected the transition.
    #[snafu(display("concurrency brake tripped: active {active} >= max {max}"))]
    ConcurrencyBrakeTripped {
        /// Active transition count.
        active: u32,
        /// Maximum allowed concurrent transitions.
        max: u32,
    },
    /// Target host was outside the execution brake allowlist.
    #[snafu(display("host {host:?} is not permitted by execution brake allowlist"))]
    TargetHostNotAllowedByBrake {
        /// Rejected host.
        host: String,
    },
    /// Command argv matched a blocked ARTEX execution-brake prefix.
    #[snafu(display("command argv matched blocked execution-brake prefix {prefix:?}"))]
    BlockedArgvPrefix {
        /// Matched prefix.
        prefix: String,
    },
    /// Post-effect observed state diverged from the expected sealed generation root.
    #[snafu(display(
        "post-effect observed state diverged: expected {expected}, observed {observed}"
    ))]
    PostEffectObservationDiverged {
        /// Expected state digest.
        expected: String,
        /// Observed state digest.
        observed: String,
    },
    /// Target kernel was paired with an incompatible supervisor or firewall backend.
    #[snafu(display(
        "incompatible target substrate: kernel={kernel:?}, supervisor={supervisor:?}, firewall={firewall:?}"
    ))]
    IncompatibleTargetSubstrate {
        /// Target kernel.
        kernel: TargetKernel,
        /// Target supervisor.
        supervisor: ServiceSupervisor,
        /// Target firewall.
        firewall: FirewallBackend,
    },
    /// Required capability or firewall primitive is unsupported by the target substrate.
    #[snafu(display("substrate {substrate:?} does not support capability {capability:?}"))]
    UnsupportedSubstrateCapability {
        /// Target substrate name.
        substrate: &'static str,
        /// Unsupported capability identifier.
        capability: String,
    },
    /// `NetworkPolicyIR` lacked the lowered digest for the target firewall backend.
    #[snafu(display("missing lowered firewall receipt for backend {firewall:?}"))]
    MissingFirewallLoweringReceipt {
        /// Missing firewall backend.
        firewall: FirewallBackend,
    },
    /// `composefs` projection did not enforce a read-only root filesystem.
    #[snafu(display("composefs projection must enforce read_only_root = true"))]
    ComposefsNotReadOnly,
    /// `ChaosControl` cohort proof referenced an unexpected wave id.
    #[snafu(display("invalid cohort wave id {actual:?}, expected {expected:?}"))]
    InvalidCohortWaveId {
        /// Expected wave id.
        expected: &'static str,
        /// Observed wave id.
        actual: String,
    },
    /// Cohort node failed boot verification.
    #[snafu(display("ChaosControl cohort node {node_id:?} failed boot verification"))]
    CohortNodeBootFailed {
        /// Failed node identifier.
        node_id: String,
    },
    /// Cohort node booted a generation tree root different from the candidate generation.
    #[snafu(display("ChaosControl cohort node {node_id:?} booted mismatched generation root"))]
    CohortGenerationMismatch {
        /// Mismatched node identifier.
        node_id: String,
    },
    /// Cohort proof listed a duplicate node identifier.
    #[snafu(display("duplicate ChaosControl cohort node proof {node_id:?}"))]
    DuplicateCohortNode {
        /// Duplicate node identifier.
        node_id: String,
    },
    /// Fewer than the required number of distinct cohort nodes passed boot verification.
    #[snafu(display(
        "insufficient ChaosControl cohort boot proofs: verified {verified} < required {required}"
    ))]
    InsufficientCohortNodes {
        /// Passing distinct node count.
        verified: usize,
        /// Minimum required node count (`>= 3`).
        required: usize,
    },
}

/// Compute the deterministic lowercase 64-hex `BLAKE3` digest of an admitted policy projection.
#[must_use]
pub fn compute_policy_projection_digest(policy: &Policy, contract_id: &str) -> String {
    let mut frame = CanonicalFrame::new(POLICY_PROJECTION_RECEIPT_DOMAIN_V1);
    frame.text("schema_version", &policy.schema_version);
    frame.text("selected_contract_id", contract_id);
    frame.count("contract_count", policy.contracts.len());
    for (key, contract) in &policy.contracts {
        frame.text("contract_key", key);
        frame.text("contract_id", &contract.id);
        frame.text("description", &contract.description);
        frame.count("resource_prefix_count", contract.resource_prefixes.len());
        for prefix in &contract.resource_prefixes {
            frame.text("resource_prefix", prefix);
        }
        frame.count("ability_count", contract.abilities.len());
        for ability in &contract.abilities {
            frame.text("ability", ability);
        }
    }
    frame.count("backend_count", policy.backends.len());
    for (key, backend) in &policy.backends {
        frame.text("backend_key", key);
        frame.text("backend_id", &backend.id);
        frame.text("backend_description", &backend.description);
        frame.bytes(
            "supports_higher_order",
            &[u8::from(backend.supports_higher_order)],
        );
    }
    frame.finish_hex()
}

/// Compute the canonical lowercase 64-hex `BLAKE3` digest of a [`GenerationSealRoot`]
/// (excluding `seal_digest` itself).
#[must_use]
pub fn compute_generation_seal_digest(root: &GenerationSealRoot) -> String {
    let mut frame = CanonicalFrame::new(GENERATION_SEAL_ROOT_DOMAIN_V1);
    frame.text("schema_version", &root.schema_version);
    frame.text("host", &root.host);
    frame.u64_le("generation_id", root.generation_id);
    frame.text("tree_root_blake3", &root.tree_root_blake3);
    frame.text("watchdog_manifest_blake3", &root.watchdog_manifest_blake3);
    frame.count("excluded_path_count", root.excluded_paths.len());
    for path in &root.excluded_paths {
        frame.text("excluded_path", path);
    }
    frame.text(
        "policy_projection.schema_version",
        &root.policy_projection.schema_version,
    );
    frame.text(
        "policy_projection.contract_id",
        &root.policy_projection.contract_id,
    );
    frame.text(
        "policy_projection.policy_projection_blake3",
        &root.policy_projection.policy_projection_blake3,
    );
    frame.bytes(
        "policy_projection.admitted",
        &[u8::from(root.policy_projection.admitted)],
    );
    frame.text("status", root.status.as_str());
    frame.finish_hex()
}

/// Compute the canonical lowercase 64-hex `BLAKE3` bound-action effect digest for a host transition.
#[must_use]
pub fn compute_transition_effect_digest(
    host: &str,
    transition_kind: HostTransitionKind,
    target_generation: u64,
    seal_digest: &str,
    tree_root_blake3: &str,
) -> String {
    let mut frame = CanonicalFrame::new(HOST_TRANSITION_EFFECT_DOMAIN_V1);
    frame.text("host", host);
    frame.text("transition_kind", transition_kind.as_str());
    frame.u64_le("target_generation", target_generation);
    frame.text("seal_digest", seal_digest);
    frame.text("tree_root_blake3", tree_root_blake3);
    frame.finish_hex()
}

/// Evaluate a host activation or rollback transition against zero-exclusion sealing,
/// [`BoundActionApprovalMatrix`], and [`ExecutionBrakePolicy`] fail-closed.
///
/// # Errors
///
/// Returns [`GenerationSealError`] when the generation seal fails zero-exclusion verification,
/// the transition binds mismatched host/generation/policy fields, the approval matrix rejects
/// the action, or any execution brake trips.
pub fn evaluate_host_transition(
    request: &HostTransitionRequest,
    approval_matrix: &BoundActionApprovalMatrix,
    execution_brake: &ExecutionBrakePolicy,
) -> Result<HostTransitionReceipt, GenerationSealError> {
    validate_text_field("request.task_id", &request.task_id)?;
    validate_text_field("request.host", &request.host)?;
    if request.target_generation == 0 {
        return Err(GenerationSealError::ZeroGenerationId);
    }
    validate_digest(
        "request.policy_revision_blake3",
        &request.policy_revision_blake3,
    )?;

    // 1. Fail-closed on non-zero exclusions, tampered digest, or un-admitted policy projection.
    request.generation_seal.verify_zero_exclusion()?;

    // 2. Bind transition request tightly to the sealed generation root.
    if request.generation_seal.host != request.host {
        return Err(GenerationSealError::TransitionSealMismatch { field: "host" });
    }
    if request.generation_seal.generation_id != request.target_generation {
        return Err(GenerationSealError::TransitionSealMismatch {
            field: "generation_id",
        });
    }
    if request
        .generation_seal
        .policy_projection
        .policy_projection_blake3
        != request.policy_revision_blake3
    {
        return Err(GenerationSealError::TransitionSealMismatch {
            field: "policy_revision_blake3",
        });
    }

    // 3. Enforce deterministic ARTEX execution brakes before approval admission.
    execution_brake.enforce(request)?;

    // 4. Enforce exact bound-action approval matrix with half-open expiry.
    let effect_digest_blake3 = compute_transition_effect_digest(
        &request.host,
        request.transition_kind,
        request.target_generation,
        &request.generation_seal.seal_digest,
        &request.generation_seal.tree_root_blake3,
    );
    approval_matrix.authorize_transition(request, &effect_digest_blake3)?;

    let mut frame = CanonicalFrame::new(HOST_TRANSITION_RECEIPT_DOMAIN_V1);
    frame.text("task_id", &request.task_id);
    frame.text("host", &request.host);
    frame.text("transition_kind", request.transition_kind.as_str());
    frame.u64_le("target_generation", request.target_generation);
    frame.u64_le("current_generation", request.current_generation);
    frame.text("policy_revision_blake3", &request.policy_revision_blake3);
    frame.text("seal_digest", &request.generation_seal.seal_digest);
    frame.text("effect_digest_blake3", &effect_digest_blake3);
    frame.u64_le("now_unix_s", request.now_unix_s);

    Ok(HostTransitionReceipt {
        task_id: request.task_id.clone(),
        host: request.host.clone(),
        transition_kind: request.transition_kind,
        target_generation: request.target_generation,
        expected_post_effect_blake3: request.generation_seal.tree_root_blake3.clone(),
        effect_digest_blake3,
        seal_status: GenerationSealStatus::ZeroExclusion,
        receipt_digest: frame.finish_hex(),
    })
}

/// Evaluate a complete Wave 12 floating host derivation and gate `onix-deploy` admission.
///
/// Enforces:
/// 1. `TargetProfile` kernel/supervisor/firewall consistency (`x86_64-linux`, `aarch64-linux` /
///    `britton-mac-pro`, BSD `pf`).
/// 2. `ServiceIR` and `NetworkPolicyIR` fail-closed `SubstrateCapabilityMatrix` verification
///    and lowered `nftables`/`pf` receipt presence.
/// 3. `BootGenerationIR` and `ComposefsProjectionContract` zero-exclusion read-only projection
///    matching the sealed generation tree root.
/// 4. Mandatory `BasaltPolicyProjection` admission, `BoundActionApprovalMatrix`, and
///    `ExecutionBrakePolicy` on the host transition.
/// 5. `ChaosControl` Wave 10 3-node cohort-before-metal boot readiness prior to `onix-deploy`.
///
/// # Errors
///
/// Returns [`GenerationSealError`] fail-closed if any invariant fails.
pub fn evaluate_floating_host_derivation(
    derivation: &FloatingHostDerivation,
) -> Result<FloatingHostDerivationReceipt, GenerationSealError> {
    derivation.target_profile.validate()?;
    if derivation.services.len() > MAX_DERIVATION_SERVICES {
        return Err(GenerationSealError::CollectionLimitExceeded {
            field: "derivation.services",
            count: derivation.services.len(),
            max: MAX_DERIVATION_SERVICES,
        });
    }
    for service in &derivation.services {
        derivation
            .capability_matrix
            .verify_service(&derivation.target_profile, service)?;
    }
    derivation
        .capability_matrix
        .verify_network_policy(&derivation.target_profile, &derivation.network_policy)?;
    let lowered_fw_digest = derivation
        .network_policy
        .validate_for_firewall(derivation.target_profile.firewall)?;

    derivation.boot_generation.validate()?;
    if derivation.target_profile.host != derivation.transition_request.host {
        return Err(GenerationSealError::TransitionSealMismatch {
            field: "target_profile.host",
        });
    }
    if derivation.boot_generation.generation_id != derivation.transition_request.target_generation {
        return Err(GenerationSealError::TransitionSealMismatch {
            field: "boot_generation.generation_id",
        });
    }
    if derivation
        .boot_generation
        .composefs_projection
        .post_top_script_tree_blake3
        != derivation.transition_request.generation_seal.tree_root_blake3
    {
        return Err(GenerationSealError::TransitionSealMismatch {
            field: "composefs_projection.post_top_script_tree_blake3",
        });
    }

    let transition_receipt = evaluate_host_transition(
        &derivation.transition_request,
        &derivation.approval_matrix,
        &derivation.execution_brake,
    )?;

    let cohort_verified_nodes = derivation.cohort_readiness.verify_for_generation(
        &derivation
            .transition_request
            .generation_seal
            .tree_root_blake3,
    )?;

    let host_generation_blake3 = compute_floating_derivation_digest(
        derivation,
        lowered_fw_digest,
        &transition_receipt,
        cohort_verified_nodes,
    );

    Ok(FloatingHostDerivationReceipt {
        schema_version: FLOATING_HOST_DERIVATION_SCHEMA_V1.to_owned(),
        host: derivation.target_profile.host.clone(),
        arch: derivation.target_profile.arch,
        kernel: derivation.target_profile.kernel,
        firewall: derivation.target_profile.firewall,
        generation_id: derivation.boot_generation.generation_id,
        generation_seal_status: GenerationSealStatus::ZeroExclusion,
        generation_seal_marker: GENERATION_SEAL_ZERO_EXCLUSION_MARKER.to_owned(),
        cohort_verified_nodes,
        transition_receipt,
        host_generation_blake3,
    })
}

fn compute_floating_derivation_digest(
    derivation: &FloatingHostDerivation,
    lowered_fw_digest: &str,
    transition_receipt: &HostTransitionReceipt,
    cohort_verified_nodes: usize,
) -> String {
    let mut frame = CanonicalFrame::new(FLOATING_HOST_DERIVATION_DOMAIN_V1);
    frame.text("schema_version", FLOATING_HOST_DERIVATION_SCHEMA_V1);
    frame.text("profile_id", &derivation.target_profile.profile_id);
    frame.text("host", &derivation.target_profile.host);
    frame.text("arch", derivation.target_profile.arch.as_str());
    frame.text("kernel", derivation.target_profile.kernel.as_str());
    frame.text("supervisor", derivation.target_profile.supervisor.as_str());
    frame.text("firewall", derivation.target_profile.firewall.as_str());
    frame.text("store_ref", &derivation.target_profile.store_ref_blake3);
    frame.count("service_count", derivation.services.len());
    for service in &derivation.services {
        frame.text("service_id", &service.service_id);
        frame.text("exec_store_ref", &service.exec_store_ref_blake3);
    }
    frame.text("network_policy_id", &derivation.network_policy.policy_id);
    frame.text("lowered_fw_digest", lowered_fw_digest);
    frame.u64_le("generation_id", derivation.boot_generation.generation_id);
    frame.text(
        "kernel_image_blake3",
        &derivation.boot_generation.kernel_image_blake3,
    );
    frame.text("initrd_blake3", &derivation.boot_generation.initrd_blake3);
    frame.text(
        "erofs_image_blake3",
        &derivation
            .boot_generation
            .composefs_projection
            .erofs_image_blake3,
    );
    frame.text(
        "fsverity_root_blake3",
        &derivation
            .boot_generation
            .composefs_projection
            .fsverity_root_blake3,
    );
    frame.text("transition_receipt_digest", &transition_receipt.receipt_digest);
    frame.text("cohort_wave_id", &derivation.cohort_readiness.wave_id);
    frame.text(
        "cohort_manifest_blake3",
        &derivation.cohort_readiness.cohort_manifest_blake3,
    );
    frame.count("cohort_verified_nodes", cohort_verified_nodes);
    frame.finish_hex()
}

fn validate_text_field(field: &'static str, value: &str) -> Result<(), GenerationSealError> {
    if bounded_non_empty_text(value, MAX_GENERATION_SEAL_FIELD_BYTES) {
        Ok(())
    } else {
        Err(GenerationSealError::InvalidField { field })
    }
}

fn validate_digest(field: &'static str, value: &str) -> Result<(), GenerationSealError> {
    if is_canonical_blake3_hex(value) {
        Ok(())
    } else {
        Err(GenerationSealError::InvalidDigest { field })
    }
}

struct CanonicalFrame(blake3::Hasher);

impl CanonicalFrame {
    fn new(domain: &str) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(domain.as_bytes());
        Self(hasher)
    }

    fn bytes(&mut self, label: &str, value: &[u8]) {
        self.part(label.as_bytes());
        self.part(value);
    }

    fn text(&mut self, label: &str, value: &str) {
        self.bytes(label, value.as_bytes());
    }

    fn u64_le(&mut self, label: &str, value: u64) {
        self.bytes(label, &value.to_le_bytes());
    }

    fn count(&mut self, label: &str, count: usize) {
        let encoded = u64::try_from(count).unwrap_or(u64::MAX);
        self.u64_le(label, encoded);
    }

    fn part(&mut self, value: &[u8]) {
        let length = u64::try_from(value.len()).unwrap_or(u64::MAX);
        self.0.update(&length.to_le_bytes());
        self.0.update(value);
    }

    fn finish_hex(self) -> String {
        self.0.finalize().to_hex().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_policy_json;

    fn hash_of(label: &str) -> String {
        blake3::hash(label.as_bytes()).to_hex().to_string()
    }

    fn sample_policy() -> Policy {
        parse_policy_json(
            r#"{
              "schema_version": "ucan-nickel-contracts.policy.v1",
              "contracts": {
                "onixos-activate": {
                  "id": "onixos-activate",
                  "description": "Activate sealed OnixOS host generations.",
                  "resource_prefixes": ["onixos://fleet/"],
                  "abilities": ["generation/activate", "generation/rollback"]
                }
              }
            }"#,
        )
        .expect("sample policy JSON must parse")
    }

    fn target_profile_for(host: &str, arch: TargetArch, kernel: TargetKernel) -> TargetProfile {
        let (supervisor, firewall, profile_id) = match (arch, kernel) {
            (TargetArch::X86_64, TargetKernel::Linux) => (
                ServiceSupervisor::LinuxSystemd,
                FirewallBackend::Nftables,
                "x86_64-linux",
            ),
            (TargetArch::Aarch64, TargetKernel::Linux) => (
                ServiceSupervisor::LinuxSystemd,
                FirewallBackend::Nftables,
                "aarch64-linux",
            ),
            (TargetArch::X86_64, TargetKernel::Bsd) => {
                (ServiceSupervisor::BsdRc, FirewallBackend::Pf, "x86_64-bsd")
            }
            (TargetArch::Aarch64, TargetKernel::Bsd) => (
                ServiceSupervisor::BsdRc,
                FirewallBackend::Pf,
                "aarch64-bsd",
            ),
        };
        TargetProfile {
            profile_id: profile_id.to_owned(),
            host: host.to_owned(),
            arch,
            kernel,
            supervisor,
            firewall,
            store_ref_blake3: hash_of(&format!("store-ref-{profile_id}")),
        }
    }

    fn cohort_proofs_for(arch: TargetArch, tree_root: &str) -> ChaosControlCohortReadiness {
        ChaosControlCohortReadiness {
            wave_id: WAVE10_COHORT_WAVE_ID.to_owned(),
            cohort_manifest_blake3: hash_of("wave10-cohort-manifest"),
            required_node_count: 3,
            node_proofs: (1..=3)
                .map(|index| CohortNodeBootProof {
                    node_id: format!("cohort-node-{index}"),
                    arch,
                    generation_tree_root_blake3: tree_root.to_owned(),
                    determinism_digest_blake3: hash_of(&format!("cohort-boot-{index}")),
                    boot_passed: true,
                })
                .collect(),
        }
    }

    fn sample_derivation(
        host: &str,
        arch: TargetArch,
        kernel: TargetKernel,
        transition_kind: HostTransitionKind,
    ) -> FloatingHostDerivation {
        let policy = sample_policy();
        let policy_projection =
            BasaltPolicyProjectionReceipt::admit(&policy, "onixos-activate").expect("admit policy");
        let tree_root = hash_of(&format!("{host}-gen-42-tree"));
        let generation_seal = GenerationSealRoot::seal(
            host,
            42,
            tree_root.clone(),
            hash_of(&format!("{host}-gen-42-watchdog")),
            Vec::new(),
            policy_projection.clone(),
        )
        .expect("seal generation");

        let effect_digest = compute_transition_effect_digest(
            host,
            transition_kind,
            42,
            &generation_seal.seal_digest,
            &generation_seal.tree_root_blake3,
        );
        let target_profile = target_profile_for(host, arch, kernel);
        let profile_id = target_profile.profile_id.clone();

        FloatingHostDerivation {
            target_profile,
            services: vec![ServiceIR {
                service_id: "mantle-fleet-agent".to_owned(),
                exec_store_ref_blake3: hash_of("mantle-fleet-agent-bin"),
                required_capabilities: ["credential.load", "hardening.no-new-privileges"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                ports: vec![443, 8443],
            }],
            network_policy: NetworkPolicyIR {
                policy_id: "fleet-ingress-v1".to_owned(),
                default_ingress: NetworkRuleAction::Deny,
                rules: vec![NetworkPolicyRule {
                    rule_id: "allow-https".to_owned(),
                    protocol: "tcp".to_owned(),
                    port: 443,
                    action: NetworkRuleAction::Allow,
                    required_primitives: ["drop-default", "stateful-ct"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                }],
                lowered_nftables_blake3: Some(hash_of("lowered-nftables-v1")),
                lowered_pf_blake3: Some(hash_of("lowered-pf-v1")),
            },
            boot_generation: BootGenerationIR {
                generation_id: 42,
                kernel_image_blake3: hash_of(&format!("{profile_id}-kernel")),
                initrd_blake3: hash_of(&format!("{profile_id}-initrd")),
                toplevel_store_ref_blake3: hash_of(&format!("{profile_id}-toplevel")),
                composefs_projection: ComposefsProjectionContract {
                    erofs_image_blake3: hash_of(&format!("{host}-erofs")),
                    fsverity_root_blake3: hash_of(&format!("{host}-fsverity")),
                    post_top_script_tree_blake3: tree_root.clone(),
                    excluded_paths: Vec::new(),
                    read_only_root: true,
                },
            },
            capability_matrix: SubstrateCapabilityMatrix::default_multi_kernel(),
            transition_request: HostTransitionRequest {
                task_id: "wave12-deploy-001".to_owned(),
                host: host.to_owned(),
                transition_kind,
                target_generation: 42,
                current_generation: 41,
                policy_revision_blake3: policy_projection.policy_projection_blake3.clone(),
                generation_seal,
                command_argv: vec!["onix-deploy".to_owned(), host.to_owned()],
                now_unix_s: 1_790_000_000,
            },
            approval_matrix: BoundActionApprovalMatrix::new(vec![BoundActionApproval {
                task_id: "wave12-deploy-001".to_owned(),
                host: host.to_owned(),
                transition_kind,
                target_generation: 42,
                policy_revision_blake3: policy_projection.policy_projection_blake3,
                effect_digest_blake3: effect_digest,
                expires_at_exclusive_unix_s: 1_790_000_600,
            }]),
            execution_brake: ExecutionBrakePolicy {
                state: ExecutionBrakeState::Armed,
                trip_reason: None,
                blocked_argv_prefixes: vec![
                    "rm -rf /".to_owned(),
                    "switch-to-configuration".to_owned(),
                ],
                allowed_target_hosts: std::iter::once(host.to_owned()).collect(),
                max_concurrent_transitions: 2,
                active_transitions: 0,
                post_effect_mode: PostEffectVerificationMode::Required,
            },
            cohort_readiness: cohort_proofs_for(arch, &tree_root),
        }
    }

    #[test]
    fn admits_x86_64_linux_aarch64_linux_and_bsd_pf_derivations() {
        let x86 = sample_derivation(
            "aspen1",
            TargetArch::X86_64,
            TargetKernel::Linux,
            HostTransitionKind::Activate,
        );
        let x86_receipt = evaluate_floating_host_derivation(&x86).expect("x86_64-linux admits");
        assert_eq!(
            x86_receipt.generation_seal_status,
            GenerationSealStatus::ZeroExclusion
        );
        assert_eq!(
            x86_receipt.generation_seal_marker,
            GENERATION_SEAL_ZERO_EXCLUSION_MARKER
        );
        assert_eq!(x86_receipt.cohort_verified_nodes, 3);
        assert!(is_canonical_blake3_hex(&x86_receipt.host_generation_blake3));

        // Verify post-effect observation succeeds on matching digest and fails on divergence.
        let verified = x86_receipt
            .transition_receipt
            .verify_post_effect_observation(
                &x86.transition_request.generation_seal.tree_root_blake3,
            )
            .expect("matching observation verifies");
        assert_eq!(verified.host, "aspen1");
        assert!(matches!(
            x86_receipt
                .transition_receipt
                .verify_post_effect_observation(&hash_of("diverged-host-state")),
            Err(GenerationSealError::PostEffectObservationDiverged { .. })
        ));

        let mac_pro = sample_derivation(
            "britton-mac-pro",
            TargetArch::Aarch64,
            TargetKernel::Linux,
            HostTransitionKind::Rollback,
        );
        let mac_receipt =
            evaluate_floating_host_derivation(&mac_pro).expect("aarch64 rollback admits");
        assert_eq!(mac_receipt.arch, TargetArch::Aarch64);
        assert_eq!(
            mac_receipt.transition_receipt.transition_kind,
            HostTransitionKind::Rollback
        );

        let bsd = sample_derivation(
            "edge-bsd-01",
            TargetArch::Aarch64,
            TargetKernel::Bsd,
            HostTransitionKind::Activate,
        );
        let bsd_receipt = evaluate_floating_host_derivation(&bsd).expect("bsd pf admits");
        assert_eq!(bsd_receipt.firewall, FirewallBackend::Pf);
    }

    #[test]
    fn non_zero_exclusions_emit_fail_marker_and_reject() {
        let mut derivation = sample_derivation(
            "aspen1",
            TargetArch::X86_64,
            TargetKernel::Linux,
            HostTransitionKind::Activate,
        );
        let failed_seal = GenerationSealRoot::seal(
            "aspen1",
            42,
            derivation
                .transition_request
                .generation_seal
                .tree_root_blake3
                .clone(),
            hash_of("watchdog"),
            vec!["/etc/mutable-secret".to_owned()],
            derivation
                .transition_request
                .generation_seal
                .policy_projection
                .clone(),
        )
        .expect("seal constructs fail status");
        assert_eq!(failed_seal.status, GenerationSealStatus::Fail);
        assert_eq!(failed_seal.status_marker(), GENERATION_SEAL_FAIL_MARKER);

        derivation.transition_request.generation_seal = failed_seal;
        assert_eq!(
            evaluate_floating_host_derivation(&derivation),
            Err(GenerationSealError::NonZeroExclusions {
                count: 1,
                marker: GENERATION_SEAL_FAIL_MARKER,
            })
        );
    }

    #[test]
    fn rejects_all_six_bound_action_adversarial_classes() {
        let base = sample_derivation(
            "britton-mac-pro",
            TargetArch::Aarch64,
            TargetKernel::Linux,
            HostTransitionKind::Activate,
        );

        // 1. Cross-task approval reuse
        let mut cross_task = base.clone();
        cross_task.approval_matrix.approvals[0].task_id = "other-task".to_owned();
        assert!(matches!(
            evaluate_floating_host_derivation(&cross_task),
            Err(GenerationSealError::CrossTaskApproval { .. })
        ));

        // 2. Target substitution (wrong host or rollback vs activate)
        let mut target_sub = base.clone();
        target_sub.approval_matrix.approvals[0].transition_kind = HostTransitionKind::Rollback;
        assert!(matches!(
            evaluate_floating_host_derivation(&target_sub),
            Err(GenerationSealError::TargetSubstitution { .. })
        ));

        // 3. Stale generation
        let mut stale_gen = base.clone();
        stale_gen.approval_matrix.approvals[0].target_generation = 41;
        assert!(matches!(
            evaluate_floating_host_derivation(&stale_gen),
            Err(GenerationSealError::StaleGeneration { requested: 42 })
        ));

        // 4. Stale policy revision
        let mut stale_policy = base.clone();
        stale_policy.approval_matrix.approvals[0].policy_revision_blake3 = hash_of("old-policy");
        assert_eq!(
            evaluate_floating_host_derivation(&stale_policy),
            Err(GenerationSealError::StalePolicyRevision)
        );

        // 5. Payload substitution
        let mut payload_sub = base.clone();
        payload_sub.approval_matrix.approvals[0].effect_digest_blake3 = hash_of("tampered-effect");
        assert_eq!(
            evaluate_floating_host_derivation(&payload_sub),
            Err(GenerationSealError::PayloadSubstitution)
        );

        // 6. Half-open expiry boundary (`now == expires_at_exclusive`)
        let mut expired = base;
        expired.transition_request.now_unix_s =
            expired.approval_matrix.approvals[0].expires_at_exclusive_unix_s;
        assert!(matches!(
            evaluate_floating_host_derivation(&expired),
            Err(GenerationSealError::ExpiredAtBoundary { .. })
        ));
    }

    #[test]
    fn execution_brakes_and_substrate_matrix_fail_closed() {
        let base = sample_derivation(
            "edge-bsd-01",
            TargetArch::Aarch64,
            TargetKernel::Bsd,
            HostTransitionKind::Activate,
        );

        let mut tripped = base.clone();
        tripped.execution_brake.state = ExecutionBrakeState::Tripped;
        tripped.execution_brake.trip_reason = Some("thermal-halt".to_owned());
        assert_eq!(
            evaluate_floating_host_derivation(&tripped),
            Err(GenerationSealError::ExecutionBrakeTripped {
                reason: "thermal-halt".to_owned(),
            })
        );

        let mut blocked_argv = base.clone();
        blocked_argv.transition_request.command_argv =
            vec!["switch-to-configuration".to_owned(), "switch".to_owned()];
        assert_eq!(
            evaluate_floating_host_derivation(&blocked_argv),
            Err(GenerationSealError::BlockedArgvPrefix {
                prefix: "switch-to-configuration".to_owned(),
            })
        );

        // Unsupported systemd capability on BSD substrate fails closed.
        let mut unsupported_cap = base.clone();
        unsupported_cap.services[0]
            .required_capabilities
            .insert("systemd.dynamic-user".to_owned());
        assert_eq!(
            evaluate_floating_host_derivation(&unsupported_cap),
            Err(GenerationSealError::UnsupportedSubstrateCapability {
                substrate: "bsd-rc",
                capability: "systemd.dynamic-user".to_owned(),
            })
        );

        // Missing pf lowering receipt fails closed.
        let mut missing_pf = base;
        missing_pf.network_policy.lowered_pf_blake3 = None;
        assert_eq!(
            evaluate_floating_host_derivation(&missing_pf),
            Err(GenerationSealError::MissingFirewallLoweringReceipt {
                firewall: FirewallBackend::Pf,
            })
        );
    }

    #[test]
    fn cohort_before_metal_and_policy_projection_reject_invalid_inputs() {
        let base = sample_derivation(
            "aspen1",
            TargetArch::X86_64,
            TargetKernel::Linux,
            HostTransitionKind::Activate,
        );

        // Fewer than 3 cohort nodes fails closed.
        let mut two_nodes = base.clone();
        two_nodes.cohort_readiness.node_proofs.pop();
        assert_eq!(
            evaluate_floating_host_derivation(&two_nodes),
            Err(GenerationSealError::InsufficientCohortNodes {
                verified: 2,
                required: 3,
            })
        );

        // Failed cohort node boot fails closed.
        let mut failed_boot = base.clone();
        failed_boot.cohort_readiness.node_proofs[1].boot_passed = false;
        assert_eq!(
            evaluate_floating_host_derivation(&failed_boot),
            Err(GenerationSealError::CohortNodeBootFailed {
                node_id: "cohort-node-2".to_owned(),
            })
        );

        // Non-canonical uppercase BLAKE3 digest rejected by content-identity-core.
        let policy = sample_policy();
        let receipt =
            BasaltPolicyProjectionReceipt::admit(&policy, "onixos-activate").expect("admit");
        let uppercase = base
            .transition_request
            .generation_seal
            .tree_root_blake3
            .to_uppercase();
        assert_eq!(
            GenerationSealRoot::seal(
                "aspen1",
                42,
                uppercase,
                hash_of("watchdog"),
                Vec::new(),
                receipt,
            ),
            Err(GenerationSealError::InvalidDigest {
                field: "tree_root_blake3",
            })
        );
    }
}
