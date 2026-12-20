// Octet: Rising-Tide promotion gates keep closed wire enums, explicit non-substitutable provenance
// rules, and deterministic multi-host independence checks in one pure no-std module.
#![allow(
    unknown_lints,
    non_trait_imports,
    bool_naming,
    compound_condition,
    missing_const_fn,
    fragile_exhaustive_enum_match,
    reason = "public Rising-Tide wire field names are fixed by contract; exhaustive provenance and host checks fail closed"
)]

use alloc::collections::BTreeMap;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::net::IpAddr;
use core::str::FromStr;

/// Canonical wire schema identifier for Rising-Tide promotion gate policies.
pub const RISING_TIDE_GATE_SCHEMA: &str = "lattice.rising-tide-promotion-gate.v1";

/// Strict, non-substitutable evidence provenance classification for workflow qualification.
///
/// Provenance classes are independent categories, never a ladder: every class satisfies only
/// itself. Cassette replay can never substitute for fresh execution or VM qualification, and
/// bare-metal execution cannot silently substitute for a VM qualification row.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize
)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceProvenanceClass {
    FreshPhysicalHost,
    DeterministicChaosControlVm,
    HermeticLocalVm,
    CassetteReplay,
}

impl EvidenceProvenanceClass {
    /// Returns `true` only when `self` exactly satisfies `required` without cross-class
    /// substitution.
    #[must_use]
    pub const fn satisfies(self, required: Self) -> bool {
        match (self, required) {
            (Self::FreshPhysicalHost, Self::FreshPhysicalHost)
            | (Self::DeterministicChaosControlVm, Self::DeterministicChaosControlVm)
            | (Self::HermeticLocalVm, Self::HermeticLocalVm)
            | (Self::CassetteReplay, Self::CassetteReplay) => true,
            (
                Self::FreshPhysicalHost,
                Self::DeterministicChaosControlVm | Self::HermeticLocalVm | Self::CassetteReplay,
            )
            | (
                Self::DeterministicChaosControlVm,
                Self::FreshPhysicalHost | Self::HermeticLocalVm | Self::CassetteReplay,
            )
            | (
                Self::HermeticLocalVm,
                Self::FreshPhysicalHost | Self::DeterministicChaosControlVm | Self::CassetteReplay,
            )
            | (
                Self::CassetteReplay,
                Self::FreshPhysicalHost | Self::DeterministicChaosControlVm | Self::HermeticLocalVm,
            ) => false,
        }
    }

    /// Canonical snake-case wire label for this provenance class.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FreshPhysicalHost => "fresh_physical_host",
            Self::DeterministicChaosControlVm => "deterministic_chaos_control_vm",
            Self::HermeticLocalVm => "hermetic_local_vm",
            Self::CassetteReplay => "cassette_replay",
        }
    }
}

impl fmt::Display for EvidenceProvenanceClass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Fail-closed Rising-Tide promotion gate policy for fleet qualification workflows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RisingTidePromotionGate {
    pub required_provenance: EvidenceProvenanceClass,
    pub min_distinct_physical_hosts: u16,
    pub forbid_shell_glue: bool,
    pub require_non_claims: bool,
    pub fail_closed_on_stage_error: bool,
}

impl RisingTidePromotionGate {
    /// Strict multi-host fresh physical host qualification gate with all anti-substitution and
    /// zero-glue invariants enabled.
    #[must_use]
    pub const fn fresh_multi_host(min_distinct_physical_hosts: u16) -> Self {
        Self {
            required_provenance: EvidenceProvenanceClass::FreshPhysicalHost,
            min_distinct_physical_hosts,
            forbid_shell_glue: true,
            require_non_claims: true,
            fail_closed_on_stage_error: true,
        }
    }

    /// Strict deterministic ChaosControl VM qualification gate with all zero-glue and fail-closed
    /// invariants enabled.
    #[must_use]
    pub const fn chaos_control_vm() -> Self {
        Self {
            required_provenance: EvidenceProvenanceClass::DeterministicChaosControlVm,
            min_distinct_physical_hosts: 0,
            forbid_shell_glue: true,
            require_non_claims: true,
            fail_closed_on_stage_error: true,
        }
    }

    /// Strict hermetic local VM qualification gate with all zero-glue and fail-closed invariants
    /// enabled.
    #[must_use]
    pub const fn hermetic_local_vm() -> Self {
        Self {
            required_provenance: EvidenceProvenanceClass::HermeticLocalVm,
            min_distinct_physical_hosts: 0,
            forbid_shell_glue: true,
            require_non_claims: true,
            fail_closed_on_stage_error: true,
        }
    }
}

/// Execution outcome reported by one observed qualification stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageExecutionStatus {
    Passed,
    Failed,
    Skipped,
    Cancelled,
    TimedOut,
    Pending,
}

impl StageExecutionStatus {
    /// Returns `true` only when the stage explicitly passed.
    #[must_use]
    pub const fn is_passed(self) -> bool {
        match self {
            Self::Passed => true,
            Self::Failed | Self::Skipped | Self::Cancelled | Self::TimedOut | Self::Pending => false,
        }
    }

    /// Canonical snake-case wire label for this execution status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Pending => "pending",
        }
    }
}

impl fmt::Display for StageExecutionStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One physical host endpoint observed during fresh multi-host execution.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostEndpointObservation {
    pub physical_host_id: String,
    pub routable_address: String,
}

/// Evidence facts observed for a single qualification stage evaluated by a Rising-Tide gate.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageEvidenceObservation {
    pub stage_id: String,
    pub status: StageExecutionStatus,
    pub provenance: EvidenceProvenanceClass,
    pub executable: String,
    #[serde(default)]
    pub host_endpoints: Vec<HostEndpointObservation>,
    #[serde(default)]
    pub non_claims: Vec<String>,
}

/// Stable wire violation codes emitted when a Rising-Tide promotion gate refuses promotion.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize
)]
pub enum RisingTideViolationCode {
    #[serde(rename = "E_RT_EMPTY_STAGE_SET")]
    EmptyStageSet,
    #[serde(rename = "E_RT_PROVENANCE_SUBSTITUTION")]
    ProvenanceSubstitution,
    #[serde(rename = "E_RT_CASSETTE_REPLAY_NOT_FRESH")]
    CassetteReplayNotFresh,
    #[serde(rename = "E_RT_SAME_HOST_SUBSTITUTION")]
    SameHostSubstitution,
    #[serde(rename = "E_RT_SHELL_GLUE_FORBIDDEN")]
    ShellGlueForbidden,
    #[serde(rename = "E_RT_MISSING_NON_CLAIMS")]
    MissingNonClaims,
    #[serde(rename = "E_RT_STAGE_FAILED_NO_PROMOTION")]
    StageFailedNoPromotion,
}

impl RisingTideViolationCode {
    /// Stable wire error code string.
    #[must_use]
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::EmptyStageSet => "E_RT_EMPTY_STAGE_SET",
            Self::ProvenanceSubstitution => "E_RT_PROVENANCE_SUBSTITUTION",
            Self::CassetteReplayNotFresh => "E_RT_CASSETTE_REPLAY_NOT_FRESH",
            Self::SameHostSubstitution => "E_RT_SAME_HOST_SUBSTITUTION",
            Self::ShellGlueForbidden => "E_RT_SHELL_GLUE_FORBIDDEN",
            Self::MissingNonClaims => "E_RT_MISSING_NON_CLAIMS",
            Self::StageFailedNoPromotion => "E_RT_STAGE_FAILED_NO_PROMOTION",
        }
    }
}

impl fmt::Display for RisingTideViolationCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_code())
    }
}

/// One typed Rising-Tide gate violation blocking promotion.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RisingTideViolation {
    pub code: RisingTideViolationCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    pub detail: String,
}

/// Deterministic, fail-closed verdict returned by [`evaluate_rising_tide_promotion_gate`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RisingTideGateVerdict {
    pub promoted: bool,
    pub required_provenance: EvidenceProvenanceClass,
    pub observed_stage_count: u32,
    pub distinct_physical_host_count: u16,
    pub distinct_routable_address_count: u16,
    pub violations: Vec<RisingTideViolation>,
}

impl RisingTideGateVerdict {
    /// Returns `true` only when every required Rising-Tide gate invariant passed with zero
    /// violations.
    #[must_use]
    pub const fn is_promoted(&self) -> bool {
        self.promoted
    }

    /// Returns `true` when the verdict contains at least one violation with `code`.
    #[must_use]
    pub fn has_violation(&self, code: RisingTideViolationCode) -> bool {
        self.violations.iter().any(|violation| violation.code == code)
    }

    /// Converts the verdict into `Ok(())` when promoted, or `Err(violations)` when refused.
    pub fn as_result(&self) -> Result<(), &[RisingTideViolation]> {
        if self.promoted { Ok(()) } else { Err(&self.violations) }
    }
}

/// Pure, deterministic, fail-closed evaluation of a [`RisingTidePromotionGate`] over observed
/// workflow stages.
#[must_use]
pub fn evaluate_rising_tide_promotion_gate(
    gate: &RisingTidePromotionGate,
    observations: &[StageEvidenceObservation],
) -> RisingTideGateVerdict {
    if observations.is_empty() {
        return RisingTideGateVerdict {
            promoted: false,
            required_provenance: gate.required_provenance,
            observed_stage_count: 0,
            distinct_physical_host_count: 0,
            distinct_routable_address_count: 0,
            violations: vec![RisingTideViolation {
                code: RisingTideViolationCode::EmptyStageSet,
                stage_id: None,
                detail: String::from("promotion gate requires at least one observed stage"),
            }],
        };
    }

    let mut violations = Vec::new();
    let mut host_summary = HostIndependenceSummary::new();

    for stage in observations {
        evaluate_stage(gate, stage, &mut violations);
        host_summary.record_endpoints(&stage.host_endpoints);
    }

    let distinct_physical_host_count = saturating_u16(host_summary.distinct_hosts.len());
    let distinct_routable_address_count = saturating_u16(host_summary.distinct_addresses.len());

    if gate.required_provenance == EvidenceProvenanceClass::FreshPhysicalHost && gate.min_distinct_physical_hosts > 0 {
        evaluate_multi_host_independence(
            gate.min_distinct_physical_hosts,
            &host_summary,
            distinct_physical_host_count,
            distinct_routable_address_count,
            &mut violations,
        );
    }

    RisingTideGateVerdict {
        promoted: violations.is_empty(),
        required_provenance: gate.required_provenance,
        observed_stage_count: saturating_u32(observations.len()),
        distinct_physical_host_count,
        distinct_routable_address_count,
        violations,
    }
}

fn evaluate_stage(
    gate: &RisingTidePromotionGate,
    stage: &StageEvidenceObservation,
    violations: &mut Vec<RisingTideViolation>,
) {
    if gate.fail_closed_on_stage_error && !stage.status.is_passed() {
        violations.push(RisingTideViolation {
            code: RisingTideViolationCode::StageFailedNoPromotion,
            stage_id: Some(stage.stage_id.clone()),
            detail: format!(
                "stage status `{}` is not `passed`; fail-closed gate refuses promotion",
                stage.status.as_str()
            ),
        });
    }

    if !stage.provenance.satisfies(gate.required_provenance) {
        let code = if stage.provenance == EvidenceProvenanceClass::CassetteReplay {
            RisingTideViolationCode::CassetteReplayNotFresh
        } else {
            RisingTideViolationCode::ProvenanceSubstitution
        };
        violations.push(RisingTideViolation {
            code,
            stage_id: Some(stage.stage_id.clone()),
            detail: format!(
                "observed provenance `{}` cannot satisfy required provenance `{}`",
                stage.provenance.as_str(),
                gate.required_provenance.as_str()
            ),
        });
    }

    if gate.forbid_shell_glue && is_forbidden_shell_glue_executable(&stage.executable) {
        violations.push(RisingTideViolation {
            code: RisingTideViolationCode::ShellGlueForbidden,
            stage_id: Some(stage.stage_id.clone()),
            detail: format!("stage executable `{}` is forbidden shell or script glue", stage.executable),
        });
    }

    if gate.require_non_claims && !has_valid_non_claims(&stage.non_claims) {
        violations.push(RisingTideViolation {
            code: RisingTideViolationCode::MissingNonClaims,
            stage_id: Some(stage.stage_id.clone()),
            detail: String::from("stage must declare at least one non-empty non-claim"),
        });
    }
}

struct HostIndependenceSummary {
    distinct_hosts: BTreeSet<String>,
    distinct_addresses: BTreeSet<String>,
    address_owners: BTreeMap<String, String>,
    has_invalid_or_loopback_endpoint: bool,
    has_shared_address_across_hosts: bool,
}

impl HostIndependenceSummary {
    const fn new() -> Self {
        Self {
            distinct_hosts: BTreeSet::new(),
            distinct_addresses: BTreeSet::new(),
            address_owners: BTreeMap::new(),
            has_invalid_or_loopback_endpoint: false,
            has_shared_address_across_hosts: false,
        }
    }

    fn record_endpoints(&mut self, endpoints: &[HostEndpointObservation]) {
        for endpoint in endpoints {
            let Some(host_id) = normalize_physical_host_id(&endpoint.physical_host_id) else {
                self.has_invalid_or_loopback_endpoint = true;
                continue;
            };
            let Some(routable_address) = normalize_routable_address(&endpoint.routable_address) else {
                self.has_invalid_or_loopback_endpoint = true;
                continue;
            };
            if let Some(existing_owner) = self.address_owners.get(&routable_address) {
                if existing_owner != &host_id {
                    self.has_shared_address_across_hosts = true;
                }
            } else {
                self.address_owners.insert(routable_address.clone(), host_id.clone());
            }
            self.distinct_hosts.insert(host_id);
            self.distinct_addresses.insert(routable_address);
        }
    }
}

fn evaluate_multi_host_independence(
    min_distinct_physical_hosts: u16,
    summary: &HostIndependenceSummary,
    distinct_hosts: u16,
    distinct_addresses: u16,
    violations: &mut Vec<RisingTideViolation>,
) {
    if summary.has_invalid_or_loopback_endpoint {
        violations.push(RisingTideViolation {
            code: RisingTideViolationCode::SameHostSubstitution,
            stage_id: None,
            detail: String::from("fresh physical host qualification forbids empty, loopback, or unspecified endpoints"),
        });
    }

    if summary.has_shared_address_across_hosts {
        violations.push(RisingTideViolation {
            code: RisingTideViolationCode::SameHostSubstitution,
            stage_id: None,
            detail: String::from("distinct physical host IDs share the same routable address"),
        });
    }

    if distinct_hosts < min_distinct_physical_hosts || distinct_addresses < min_distinct_physical_hosts {
        violations.push(RisingTideViolation {
            code: RisingTideViolationCode::SameHostSubstitution,
            stage_id: None,
            detail: format!(
                "observed {distinct_hosts} distinct physical host(s) and {distinct_addresses} distinct routable address(es); gate requires at least {min_distinct_physical_hosts}"
            ),
        });
    }
}

/// Returns `true` when `executable` names forbidden shell or script glue (`.sh`, `.py`, `.bash`,
/// or `sh`/`bash`/`python`/`python3` basenames, including `env`-wrapped invocations or empty
/// commands).
#[must_use]
pub fn is_forbidden_shell_glue_executable(executable: &str) -> bool {
    let trimmed = executable.trim();
    if trimmed.is_empty() {
        return true;
    }
    let mut tokens = trimmed.split_whitespace();
    let Some(first) = tokens.next() else {
        return true;
    };
    if is_forbidden_executable_token(first) {
        return true;
    }
    if executable_basename_lowercase(first).as_deref() == Some("env") {
        for token in tokens {
            if token.starts_with('-') || token.contains('=') {
                continue;
            }
            return is_forbidden_executable_token(token);
        }
        return true;
    }
    false
}

fn is_forbidden_executable_token(token: &str) -> bool {
    let Some(basename) = executable_basename_lowercase(token) else {
        return true;
    };
    if basename.ends_with(".sh") || basename.ends_with(".py") || basename.ends_with(".bash") {
        return true;
    }
    if matches!(
        basename.as_str(),
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "ash" | "fish" | "python" | "python2" | "python3"
    ) {
        return true;
    }
    is_versioned_python_basename(&basename)
}

fn is_versioned_python_basename(basename: &str) -> bool {
    let Some(suffix) = basename.strip_prefix("python3.").or_else(|| basename.strip_prefix("python2.")) else {
        return false;
    };
    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.')
}

fn executable_basename_lowercase(token: &str) -> Option<String> {
    let trimmed = token.trim_matches(['"', '\'']);
    let basename = trimmed.rsplit(['/', '\\']).find(|segment| !segment.is_empty())?;
    Some(basename.to_ascii_lowercase())
}

fn has_valid_non_claims(non_claims: &[String]) -> bool {
    !non_claims.is_empty() && non_claims.iter().all(|claim| !claim.trim().is_empty())
}

fn normalize_physical_host_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace()) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn normalize_routable_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace()) {
        return None;
    }

    let host_part = extract_host_component(trimmed)?;
    let normalized_host = host_part.trim_end_matches('.').to_ascii_lowercase();
    if normalized_host.is_empty() {
        return None;
    }

    let without_zone = normalized_host.split_once('%').map_or(normalized_host.as_str(), |(address, _zone)| address);
    if let Ok(ip) = IpAddr::from_str(without_zone) {
        if is_loopback_or_unspecified_ip(ip) {
            return None;
        }
        return Some(ip.to_string());
    }

    if normalized_host == "localhost" || normalized_host.ends_with(".localhost") {
        return None;
    }
    Some(normalized_host)
}

fn extract_host_component(address: &str) -> Option<&str> {
    if let Some(after_open) = address.strip_prefix('[') {
        let (inside, remainder) = after_open.split_once(']')?;
        if remainder.is_empty() {
            return Some(inside);
        }
        let port = remainder.strip_prefix(':')?;
        if is_valid_port(port) {
            return Some(inside);
        }
        return None;
    }

    let colon_count = address.bytes().filter(|byte| *byte == b':').count();
    match colon_count {
        0 => Some(address),
        1 => {
            let (host, port) = address.split_once(':')?;
            if is_valid_port(port) { Some(host) } else { None }
        }
        _ => Some(address),
    }
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) && u16::from_str(port).is_ok()
}

fn is_loopback_or_unspecified_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|mapped| mapped.is_loopback() || mapped.is_unspecified())
        }
    }
}

fn saturating_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
