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
use core::net::Ipv6Addr;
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
        return is_forbidden_env_invocation(tokens);
    }
    false
}

fn is_forbidden_env_invocation<'a>(mut tokens: impl Iterator<Item = &'a str>) -> bool {
    let mut parsing_options = true;
    let mut pending_token: Option<&'a str> = None;
    while let Some(raw_token) = pending_token.take().or_else(|| tokens.next()) {
        let token = raw_token.trim_matches(['"', '\'']);
        if token.is_empty() {
            continue;
        }
        if parsing_options {
            if token == "--" {
                parsing_options = false;
                continue;
            }
            if let Some(attached) = extract_attached_split_string(token) {
                pending_token = Some(attached);
                continue;
            }
            if env_option_takes_separate_value(token) {
                if tokens.next().is_none() {
                    return true;
                }
                continue;
            }
            if token.starts_with('-') {
                continue;
            }
        }
        if token.contains('=') {
            continue;
        }
        return is_forbidden_executable_token(token);
    }
    true
}

fn extract_attached_split_string(token: &str) -> Option<&str> {
    if let Some(split_arg) = token.strip_prefix("--split-string=") {
        return Some(split_arg);
    }
    if let Some(short_flags) = token.strip_prefix('-')
        && !short_flags.starts_with('-')
        && let Some((prefix, rest)) = short_flags.split_once('S')
        && !rest.is_empty()
        && prefix.chars().all(|flag| matches!(flag, 'i' | '0' | 'v'))
    {
        return Some(rest);
    }
    None
}

fn env_option_takes_separate_value(token: &str) -> bool {
    if matches!(token, "-u" | "-C" | "-a" | "-f" | "--unset" | "--chdir" | "--argv0" | "--file") {
        return true;
    }
    if let Some(short_flags) = token.strip_prefix('-')
        && !short_flags.starts_with('-')
        && short_flags.len() > 1
    {
        let mut chars = short_flags.chars();
        if let Some(last) = chars.next_back()
            && matches!(last, 'u' | 'C' | 'a' | 'f')
            && chars.all(|flag| matches!(flag, 'i' | '0' | 'v'))
        {
            return true;
        }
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

enum ExtractedHost<'a> {
    BracketedIpv6(&'a str),
    Unbracketed(&'a str),
}

fn normalize_routable_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace()) {
        return None;
    }

    match extract_host_component(trimmed)? {
        ExtractedHost::BracketedIpv6(inner) => normalize_ipv6_with_optional_zone(inner),
        ExtractedHost::Unbracketed(inner) => {
            if inner.contains('%') {
                return normalize_ipv6_with_optional_zone(inner);
            }
            if let Ok(ip) = IpAddr::from_str(inner) {
                return canonicalize_routable_ip(ip).map(|canonical| canonical.to_string());
            }
            let lowercase = inner.to_ascii_lowercase();
            let hostname = lowercase.strip_suffix('.').unwrap_or(&lowercase);
            if !is_valid_rfc1123_hostname(hostname) {
                return None;
            }
            if hostname == "localhost" || hostname.ends_with(".localhost") {
                return None;
            }
            Some(hostname.to_string())
        }
    }
}

fn normalize_ipv6_with_optional_zone(raw: &str) -> Option<String> {
    let address = match raw.split_once('%') {
        Some((addr, zone)) => {
            if !is_valid_ipv6_zone(zone) {
                return None;
            }
            addr
        }
        None => raw,
    };
    let v6 = Ipv6Addr::from_str(address).ok()?;
    canonicalize_routable_ip(IpAddr::V6(v6)).map(|canonical| canonical.to_string())
}

fn is_valid_ipv6_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn canonicalize_routable_ip(ip: IpAddr) -> Option<IpAddr> {
    let canonical = match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                if is_ipv6_reserved_zero_prefix(v6) {
                    return None;
                }
                IpAddr::V6(v6)
            }
        },
    };
    if is_loopback_or_unspecified_ip(canonical) {
        return None;
    }
    Some(canonical)
}

fn is_ipv6_reserved_zero_prefix(v6: Ipv6Addr) -> bool {
    matches!(v6.segments(), [0, 0, 0, 0, 0, 0, _, _])
}

fn is_valid_rfc1123_hostname(host: &str) -> bool {
    const MAX_HOSTNAME_BYTES: usize = 253;
    const MAX_LABEL_BYTES: usize = 63;

    if host.is_empty() || host.len() > MAX_HOSTNAME_BYTES {
        return false;
    }

    let mut last_label = "";
    let mut all_numeric_or_hex = true;
    for label in host.split('.') {
        if label.is_empty() || label.len() > MAX_LABEL_BYTES {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-') {
            return false;
        }
        all_numeric_or_hex &= is_numeric_or_hex_label(label);
        last_label = label;
    }

    // Reject all-numeric final labels (RFC 1123 / RFC 3696) and legacy `inet_aton` numeric/hex
    // IPv4 forms (e.g., `2130706433`, `127.1`, `0177.0.0.1`, `0x7f000001`, `0x7f.0x0.0x0.0x1`,
    // `127.0x1`).
    if all_numeric_or_hex || last_label.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }

    true
}

fn is_numeric_or_hex_label(label: &str) -> bool {
    if label.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    if let Some(hex_part) = label.strip_prefix("0x")
        && !hex_part.is_empty()
        && hex_part.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return true;
    }
    false
}

fn extract_host_component(address: &str) -> Option<ExtractedHost<'_>> {
    if let Some(after_open) = address.strip_prefix('[') {
        let (inside, remainder) = after_open.split_once(']')?;
        if remainder.is_empty() {
            return Some(ExtractedHost::BracketedIpv6(inside));
        }
        let port = remainder.strip_prefix(':')?;
        if is_valid_port(port) {
            return Some(ExtractedHost::BracketedIpv6(inside));
        }
        return None;
    }

    let colon_count = address.bytes().filter(|byte| *byte == b':').count();
    match colon_count {
        0 => Some(ExtractedHost::Unbracketed(address)),
        1 => {
            let (host, port) = address.split_once(':')?;
            if is_valid_port(port) {
                Some(ExtractedHost::Unbracketed(host))
            } else {
                None
            }
        }
        _ => Some(ExtractedHost::Unbracketed(address)),
    }
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) && u16::from_str(port).is_ok()
}

fn is_loopback_or_unspecified_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
    }
}

fn saturating_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
