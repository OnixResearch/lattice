//! Imperative adapter between the guarded operation process runtime and
//! `chaoscontrol-explore`.
//!
//! Before dispatch it validates all arguments, checks that `kernel`, `initrd`,
//! and any optional `disk_image` are regular non-symlink files (verifying pinned
//! BLAKE3 digests streamingly), prepares a non-symlink output directory with
//! `0700` permissions on Unix, and builds the exact CLI argv. After execution
//! it parses and validates `chaoscontrol.run-summary.v1`,
//! `chaoscontrol.campaign-summary.v1`, or
//! `chaoscontrol.explorer-repeatability-gate.v1` fail-closed.

pub use super::types::AssertionCatalogStatus;
pub use super::types::Blake3Hex;
pub use super::types::CampaignSummarySchemaV1;
pub use super::types::ExplorationMode;
pub use super::types::ExplorationOutcome;
pub use super::types::FrontierPolicy;
pub use super::types::NonEmptyNonClaims;
pub use super::types::RepeatabilityGateSchemaV1;
pub use super::types::RunSummarySchemaV1;
pub use super::types::ScenarioFamily;

const HASH_BUFFER_BYTES: usize = 65_536;
const MAXIMUM_IMAGE_BYTES: u64 = 1_073_741_824;
const MAXIMUM_HASH_CHUNKS: usize = 16_385;
const SUCCESS_EXIT_CODE: i32 = 0;
const BUGS_FOUND_EXIT_CODE: i32 = 1;
const OPERATIONAL_EXIT_CODE: i32 = 2;
const ASSERTION_FLOOR_EXIT_CODE: i32 = 3;
const REPEATABILITY_RECEIPT_FILENAME: &str = "repeatability-receipt.json";
#[cfg(unix)]
const OUTPUT_DIR_MODE: u32 = 0o700;

/// Typed projection of `chaoscontrol.run-summary.v1` verified by [`observe`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSummary {
    pub schema: RunSummarySchemaV1,
    pub outcome: ExplorationOutcome,
    pub exit_code: i64,
    pub bugs_found: u64,
    pub distinct_failing_assertions: u64,
    pub liveness_gaps_count: u64,
    pub assertion_floor_failures: u64,
    pub assertions_failed: u64,
    pub assertions_passed: u64,
    pub assertions_total: u64,
    pub assertions_unexercised: u64,
    pub collision_safe_assertion_evidence: bool,
    pub assertion_catalog_status: AssertionCatalogStatus,
    pub exploration_mode: ExplorationMode,
    pub frontier_policy: FrontierPolicy,
    pub kernel_blake3: super::route::PinnedBlake3Identity,
    pub initrd_blake3: Option<super::route::PinnedBlake3Identity>,
    pub min_assertion_exercise: u64,
    pub non_claims: NonEmptyNonClaims,
    pub num_vms: u64,
    pub random_faults: bool,
    pub rounds_completed: u64,
    pub seed: u64,
    pub total_branches: u64,
    pub total_edges: u64,
}

/// Typed projection of `chaoscontrol.campaign-summary.v1` verified by [`observe`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CampaignSummary {
    pub schema: CampaignSummarySchemaV1,
    pub outcome: ExplorationOutcome,
    pub exit_code: i64,
    pub seeds: Vec<u64>,
    pub seeds_completed: u64,
    pub num_vms: u64,
    pub total_rounds: u64,
    pub total_branches: u64,
    pub total_edges: u64,
    pub bugs_found: u64,
    pub distinct_failing_assertions: u64,
    pub liveness_gaps_count: u64,
    pub assertions_total: u64,
    pub assertions_passed: u64,
    pub assertions_failed: u64,
    pub assertions_unexercised: u64,
    pub min_assertion_exercise: u64,
    pub assertion_floor_failures: u64,
    pub collision_safe_assertion_evidence: bool,
    pub frontier_policy: FrontierPolicy,
    pub random_faults: bool,
    pub exploration_mode: ExplorationMode,
    pub scenario: Option<ScenarioFamily>,
    pub kernel_blake3: super::route::PinnedBlake3Identity,
    pub initrd_blake3: Option<super::route::PinnedBlake3Identity>,
    pub disk_image_blake3: Option<super::route::PinnedBlake3Identity>,
    pub non_claims: NonEmptyNonClaims,
}

/// Operational exclusion reason mirrored from `chaoscontrol_explore::repeatability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepeatabilityOperationalReason {
    WatchdogFirings,
    DiscardedBranches,
    FailedBranches,
}

/// Mismatch reason mirrored from `chaoscontrol_explore::repeatability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepeatabilityMismatchReason {
    BranchCount,
    BranchDigest,
}

/// Repeatability verdict mirrored from `chaoscontrol_explore::repeatability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "verdict", rename_all = "kebab-case", deny_unknown_fields)]
pub enum RepeatabilityVerdict {
    Match,
    RoundCountMismatch {
        first: usize,
        second: usize,
    },
    Mismatch {
        round: u64,
        branch: Option<usize>,
        reason: RepeatabilityMismatchReason,
    },
    Operational {
        round: u64,
        reason: RepeatabilityOperationalReason,
    },
    Unavailable {
        round: u64,
    },
}

/// Per-run facts mirrored from `chaoscontrol_explore::repeatability_gate::GateRunFacts`.
///
/// Raw unvalidated strings cannot be assigned to `output`:
///
/// ```compile_fail
/// use lattice::chaoscontrol::route::PinnedBlake3Identity;
/// use lattice::chaoscontrol::worker::RepeatabilityRunFacts;
///
/// let digest = PinnedBlake3Identity::parse(&format!("b3:{}", "a".repeat(64))).unwrap();
/// let _ = RepeatabilityRunFacts {
///     output: "../escape".to_string(),
///     checkpoint_digest: digest,
///     rounds: 1,
///     branches: 1,
///     operational_rounds: 0,
///     unavailable_rounds: 0,
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepeatabilityRunFacts {
    pub output: super::route::NormalizedAbsPath,
    pub checkpoint_digest: super::route::PinnedBlake3Identity,
    pub rounds: usize,
    pub branches: usize,
    pub operational_rounds: usize,
    pub unavailable_rounds: usize,
}

/// Recorded configuration mirrored from `chaoscontrol_explore::repeatability_gate::GateConfig`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepeatabilityGateConfig {
    pub kernel: super::route::NormalizedAbsPath,
    pub initrd: super::route::NormalizedAbsPath,
    pub workload: super::route::WorkloadName,
    #[serde(default, deserialize_with = "deserialize_optional_extra_cmdline")]
    pub extra_cmdline: Option<super::route::ValidatedExtraCmdline>,
    pub seed: u64,
    pub rounds: u64,
    pub branches: usize,
    pub ticks: u64,
    pub bootstrap_budget: u64,
    pub vms: super::route::BoundedVmCount,
    #[serde(default)]
    pub quantum: Option<u64>,
    #[serde(default)]
    pub mode: Option<ExplorationMode>,
    #[serde(default)]
    pub random_faults: Option<bool>,
    #[serde(default)]
    pub max_frontier: Option<super::route::BoundedMaxFrontier>,
    #[serde(default)]
    pub memory_mb: Option<super::route::BoundedMemoryMb>,
    #[serde(default)]
    pub disk_image: Option<super::route::NormalizedAbsPath>,
    #[serde(default)]
    pub scenario: Option<ScenarioFamily>,
    #[serde(default)]
    pub scenario_phase_ticks: Option<u64>,
    #[serde(default)]
    pub scenario_turns: Option<usize>,
}

/// Typed projection of `chaoscontrol.explorer-repeatability-gate.v1` verified by [`observe`].
///
/// Untyped JSON values cannot be extracted from `non_claims`:
///
/// ```compile_fail
/// use lattice::chaoscontrol::worker::RepeatabilityGateReceipt;
///
/// fn raw_non_claims(receipt: &RepeatabilityGateReceipt) -> &Vec<serde_json::Value> {
///     &receipt.non_claims
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepeatabilityGateReceipt {
    pub schema: RepeatabilityGateSchemaV1,
    pub config: RepeatabilityGateConfig,
    pub first: RepeatabilityRunFacts,
    pub second: RepeatabilityRunFacts,
    pub verdict: RepeatabilityVerdict,
    pub non_claims: NonEmptyNonClaims,
}

fn deserialize_optional_extra_cmdline<'de, D>(
    deserializer: D,
) -> Result<Option<super::route::ValidatedExtraCmdline>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    match raw {
        None => Ok(None),
        Some(text) if text.is_empty() => Ok(None),
        Some(text) => super::route::ValidatedExtraCmdline::parse(&text)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

/// Validate artifacts and build the exact `chaoscontrol-explore` process request.
pub fn process_request(
    plan: &crate::operation::InvocationPlan,
) -> Result<crate::agent_node::ProcessRequest, super::Error> {
    match super::route::decode_plan(plan)? {
        super::route::DecodedRequest::Campaign(request) => build_campaign_process_request(plan, request),
        super::route::DecodedRequest::RepeatabilityGate(request) => build_repeatability_process_request(plan, request),
        super::route::DecodedRequest::Run(request) => build_run_process_request(plan, request),
    }
}

fn verify_optional_pinned_disk_image(
    disk_image: &Option<super::route::NormalizedAbsPath>,
    disk_image_blake3: &Option<super::route::PinnedBlake3Identity>,
) -> Result<(), super::Error> {
    match (disk_image.as_ref(), disk_image_blake3.as_ref()) {
        (Some(path), Some(digest)) => verify_regular_file(path, Some(digest)),
        (None, None) => Ok(()),
        (Some(_), None) | (None, Some(_)) => Err(super::Error::InvalidArguments),
    }
}

fn build_run_process_request(
    plan: &crate::operation::InvocationPlan,
    request: super::route::ExploreRequest,
) -> Result<crate::agent_node::ProcessRequest, super::Error> {
    verify_regular_file(&request.kernel, request.kernel_blake3.as_ref())?;
    verify_regular_file(&request.initrd, request.initrd_blake3.as_ref())?;
    verify_optional_pinned_disk_image(&request.disk_image, &request.disk_image_blake3)?;
    ensure_safe_output_dir(&request.output_dir)?;
    let args = build_argv(&request);
    debug_assert_eq!(args.first().map(String::as_str), Some("run"));
    debug_assert_eq!(args.last().map(String::as_str), Some("--json"));
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args,
        cwd: Some(request.repository_root.into_inner()),
        env: std::collections::BTreeMap::new(),
        stdin: Vec::new(),
        timeout_secs: request
            .timeout_secs
            .map_or(plan.bounds.timeout_seconds, super::route::BoundedTimeoutSecs::get),
        output_limit_bytes: plan.bounds.output_bytes,
    })
}

fn build_campaign_process_request(
    plan: &crate::operation::InvocationPlan,
    request: super::route::CampaignRequest,
) -> Result<crate::agent_node::ProcessRequest, super::Error> {
    verify_regular_file(&request.kernel, request.kernel_blake3.as_ref())?;
    verify_regular_file(&request.initrd, request.initrd_blake3.as_ref())?;
    verify_optional_pinned_disk_image(&request.disk_image, &request.disk_image_blake3)?;
    ensure_safe_output_dir(&request.output_dir)?;
    let args = build_campaign_argv(&request);
    debug_assert_eq!(args.first().map(String::as_str), Some("campaign"));
    debug_assert_eq!(args.last().map(String::as_str), Some("--json"));
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args,
        cwd: Some(request.repository_root.into_inner()),
        env: std::collections::BTreeMap::new(),
        stdin: Vec::new(),
        timeout_secs: request
            .timeout_secs
            .map_or(plan.bounds.timeout_seconds, super::route::BoundedTimeoutSecs::get),
        output_limit_bytes: plan.bounds.output_bytes,
    })
}

fn build_repeatability_process_request(
    plan: &crate::operation::InvocationPlan,
    request: super::route::RepeatabilityGateRequest,
) -> Result<crate::agent_node::ProcessRequest, super::Error> {
    verify_regular_file(&request.kernel, request.kernel_blake3.as_ref())?;
    verify_regular_file(&request.initrd, request.initrd_blake3.as_ref())?;
    verify_optional_pinned_disk_image(&request.disk_image, &request.disk_image_blake3)?;
    ensure_safe_output_dir(&request.output_root)?;
    let receipt_path = format!("{}/{REPEATABILITY_RECEIPT_FILENAME}", request.output_root.as_str());
    ensure_absent_receipt_path(std::path::Path::new(&receipt_path))?;
    let args = build_repeatability_argv(&request, receipt_path);
    debug_assert_eq!(args.first().map(String::as_str), Some("repeatability-gate"));
    debug_assert_eq!(args.last().map(String::as_str), Some("--json"));
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args,
        cwd: Some(request.repository_root.into_inner()),
        env: std::collections::BTreeMap::new(),
        stdin: Vec::new(),
        timeout_secs: request
            .timeout_secs
            .map_or(plan.bounds.timeout_seconds, super::route::BoundedTimeoutSecs::get),
        output_limit_bytes: plan.bounds.output_bytes,
    })
}

fn build_repeatability_argv(request: &super::route::RepeatabilityGateRequest, receipt_path: String) -> Vec<String> {
    let random_faults_flag = if request.random_faults { "true" } else { "false" };
    let mut args = vec![
        "repeatability-gate".to_string(),
        "--kernel".to_string(),
        request.kernel.as_str().to_string(),
        "--initrd".to_string(),
        request.initrd.as_str().to_string(),
        "--workload".to_string(),
        request.workload.as_str().to_string(),
        "--output-root".to_string(),
        request.output_root.as_str().to_string(),
        "--receipt".to_string(),
        receipt_path,
        "--seed".to_string(),
        request.seed.to_string(),
        "--vms".to_string(),
        request.vms.to_string(),
        "--rounds".to_string(),
        request.rounds.to_string(),
        "--branches".to_string(),
        request.branches.to_string(),
        "--ticks".to_string(),
        request.ticks.to_string(),
        "--quantum".to_string(),
        request.quantum.to_string(),
        "--mode".to_string(),
        request.mode.as_str().to_string(),
        "--bootstrap-budget".to_string(),
        request.bootstrap_budget.to_string(),
        "--random-faults".to_string(),
        random_faults_flag.to_string(),
    ];
    if let Some(max_frontier) = request.max_frontier {
        args.push("--max-frontier".to_string());
        args.push(max_frontier.to_string());
    }
    if let Some(memory_mb) = request.memory_mb {
        args.push("--memory-mb".to_string());
        args.push(memory_mb.to_string());
    }
    if let Some(ref cmdline) = request.extra_cmdline {
        args.push("--extra-cmdline".to_string());
        args.push(cmdline.as_str().to_string());
    }
    append_optional_disk_and_scenario_args(
        &mut args,
        request.disk_image.as_ref(),
        request.scenario,
        request.scenario_phase_ticks,
        request.scenario_turns,
    );
    args.push("--json".to_string());
    args
}

fn ensure_absent_receipt_path(path: &std::path::Path) -> Result<(), super::Error> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(super::Error::UnsafeOutputDir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(super::Error::UnsafeOutputDir),
    }
}

fn append_optional_disk_and_scenario_args(
    args: &mut Vec<String>,
    disk_image: Option<&super::route::NormalizedAbsPath>,
    scenario: Option<ScenarioFamily>,
    scenario_phase_ticks: Option<u64>,
    scenario_turns: Option<usize>,
) {
    if let Some(disk_path) = disk_image {
        args.push("--disk-image".to_string());
        args.push(disk_path.as_str().to_string());
    }
    if let Some(family) = scenario {
        args.push("--scenario".to_string());
        args.push(family.as_str().to_string());
    }
    if let Some(phase_ticks) = scenario_phase_ticks {
        args.push("--scenario-phase-ticks".to_string());
        args.push(phase_ticks.to_string());
    }
    if let Some(turns) = scenario_turns {
        args.push("--scenario-turns".to_string());
        args.push(turns.to_string());
    }
}

fn build_argv(request: &super::route::ExploreRequest) -> Vec<String> {
    let random_faults_flag = if request.random_faults { "true" } else { "false" };
    let mut args = vec![
        "run".to_string(),
        "--kernel".to_string(),
        request.kernel.as_str().to_string(),
        "--initrd".to_string(),
        request.initrd.as_str().to_string(),
        "--output".to_string(),
        request.output_dir.as_str().to_string(),
        "--seed".to_string(),
        request.seed.to_string(),
        "--vms".to_string(),
        request.vms.to_string(),
        "--rounds".to_string(),
        request.rounds.to_string(),
        "--branches".to_string(),
        request.branches.to_string(),
        "--ticks".to_string(),
        request.ticks.to_string(),
        "--quantum".to_string(),
        request.quantum.to_string(),
        "--mode".to_string(),
        request.mode.as_str().to_string(),
        "--min-assertion-exercise".to_string(),
        request.min_assertion_exercise.to_string(),
        "--random-faults".to_string(),
        random_faults_flag.to_string(),
    ];
    if let Some(budget) = request.bootstrap_budget {
        args.push("--bootstrap-budget".to_string());
        args.push(budget.to_string());
    }
    if let Some(max_frontier) = request.max_frontier {
        args.push("--max-frontier".to_string());
        args.push(max_frontier.to_string());
    }
    if let Some(memory_mb) = request.memory_mb {
        args.push("--memory-mb".to_string());
        args.push(memory_mb.to_string());
    }
    if let Some(ref cmdline) = request.extra_cmdline {
        args.push("--extra-cmdline".to_string());
        args.push(cmdline.as_str().to_string());
    }
    append_optional_disk_and_scenario_args(
        &mut args,
        request.disk_image.as_ref(),
        request.scenario,
        request.scenario_phase_ticks,
        request.scenario_turns,
    );
    args.push("--json".to_string());
    args
}

fn build_campaign_argv(request: &super::route::CampaignRequest) -> Vec<String> {
    let random_faults_flag = if request.random_faults { "true" } else { "false" };
    let mut args = vec![
        "campaign".to_string(),
        "--kernel".to_string(),
        request.kernel.as_str().to_string(),
        "--initrd".to_string(),
        request.initrd.as_str().to_string(),
        "--output".to_string(),
        request.output_dir.as_str().to_string(),
    ];
    match &request.seed_spec {
        super::route::CampaignSeedSpec::Range { seed, campaign_seeds } => {
            args.push("--seed".to_string());
            args.push(seed.to_string());
            args.push("--campaign-seeds".to_string());
            args.push(campaign_seeds.to_string());
        }
        super::route::CampaignSeedSpec::Explicit(seeds) => {
            args.push("--seeds".to_string());
            args.push(seeds.to_csv());
        }
    }
    args.extend([
        "--vms".to_string(),
        request.vms.to_string(),
        "--rounds".to_string(),
        request.rounds.to_string(),
        "--branches".to_string(),
        request.branches.to_string(),
        "--ticks".to_string(),
        request.ticks.to_string(),
        "--quantum".to_string(),
        request.quantum.to_string(),
        "--mode".to_string(),
        request.mode.as_str().to_string(),
        "--min-assertion-exercise".to_string(),
        request.min_assertion_exercise.to_string(),
        "--random-faults".to_string(),
        random_faults_flag.to_string(),
    ]);
    if let Some(budget) = request.bootstrap_budget {
        args.push("--bootstrap-budget".to_string());
        args.push(budget.to_string());
    }
    if let Some(max_frontier) = request.max_frontier {
        args.push("--max-frontier".to_string());
        args.push(max_frontier.to_string());
    }
    if let Some(memory_mb) = request.memory_mb {
        args.push("--memory-mb".to_string());
        args.push(memory_mb.to_string());
    }
    if let Some(ref cmdline) = request.extra_cmdline {
        args.push("--extra-cmdline".to_string());
        args.push(cmdline.as_str().to_string());
    }
    append_optional_disk_and_scenario_args(
        &mut args,
        request.disk_image.as_ref(),
        request.scenario,
        request.scenario_phase_ticks,
        request.scenario_turns,
    );
    if request.auto_minimize {
        args.push("--auto-minimize".to_string());
    }
    if let Some(workers_per_seed) = request.workers_per_seed {
        args.push("--workers-per-seed".to_string());
        args.push(workers_per_seed.to_string());
    }
    args.push("--json".to_string());
    args
}

fn verify_regular_file(
    path: &super::route::NormalizedAbsPath,
    expected_blake3: Option<&super::route::PinnedBlake3Identity>,
) -> Result<(), super::Error> {
    let metadata = std::fs::symlink_metadata(path.as_path()).map_err(|_| super::Error::ArtifactUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAXIMUM_IMAGE_BYTES {
        return Err(super::Error::ArtifactUnavailable);
    }
    let Some(expected) = expected_blake3 else {
        return Ok(());
    };
    let actual = hash_regular_file(path)?;
    if actual != *expected {
        return Err(super::Error::IdentityMismatch);
    }
    Ok(())
}

fn hash_regular_file(
    path: &super::route::NormalizedAbsPath,
) -> Result<super::route::PinnedBlake3Identity, super::Error> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path.as_path()).map_err(|_| super::Error::ArtifactUnavailable)?;
    let metadata = file.metadata().map_err(|_| super::Error::ArtifactUnavailable)?;
    if !metadata.is_file() || metadata.len() > MAXIMUM_IMAGE_BYTES {
        return Err(super::Error::ArtifactUnavailable);
    }
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; HASH_BUFFER_BYTES];
    let mut observed_bytes: u64 = 0;
    for _ in 0..MAXIMUM_HASH_CHUNKS {
        let count = file.read(&mut buffer).map_err(|_| super::Error::ArtifactUnavailable)?;
        if count == 0 {
            let hex = hasher.finalize().to_hex();
            let digest = Blake3Hex::parse(hex.as_str()).map_err(|_| super::Error::ArtifactUnavailable)?;
            return Ok(super::route::PinnedBlake3Identity::from_digest(digest));
        }
        let chunk_bytes = u64::try_from(count).map_err(|_| super::Error::ArtifactUnavailable)?;
        observed_bytes = observed_bytes.checked_add(chunk_bytes).ok_or(super::Error::ArtifactUnavailable)?;
        if observed_bytes > MAXIMUM_IMAGE_BYTES {
            return Err(super::Error::ArtifactUnavailable);
        }
        hasher.update(&buffer[..count]);
    }
    Err(super::Error::ArtifactUnavailable)
}

fn ensure_safe_output_dir(path: &super::route::NormalizedAbsPath) -> Result<(), super::Error> {
    match std::fs::symlink_metadata(path.as_path()) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(super::Error::UnsafeOutputDir);
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_private_output_dir(path.as_path()),
        Err(_) => Err(super::Error::UnsafeOutputDir),
    }
}

fn create_private_output_dir(path: &std::path::Path) -> Result<(), super::Error> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(OUTPUT_DIR_MODE);
    }
    if let Err(error) = builder.create(path)
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(super::Error::UnsafeOutputDir);
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| super::Error::UnsafeOutputDir)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(super::Error::UnsafeOutputDir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(OUTPUT_DIR_MODE))
            .map_err(|_| super::Error::UnsafeOutputDir)?;
    }
    Ok(())
}

/// Fail-closed classification of one completed `chaoscontrol-explore` process output.
pub fn observe(
    plan: &crate::operation::InvocationPlan,
    output: &crate::agent_node::ProcessOutput,
) -> crate::operation::runtime::Observation {
    match super::route::decode_plan(plan) {
        Ok(super::route::DecodedRequest::Campaign(request)) => observe_campaign(plan, &request, output),
        Ok(super::route::DecodedRequest::RepeatabilityGate(request)) => {
            observe_repeatability_gate(plan, &request, output)
        }
        Ok(super::route::DecodedRequest::Run(request)) => observe_run(plan, &request, output),
        Err(_) => failed("chaoscontrol observation could not be bound to its invocation", output),
    }
}

fn observe_run(
    plan: &crate::operation::InvocationPlan,
    request: &super::route::ExploreRequest,
    output: &crate::agent_node::ProcessOutput,
) -> crate::operation::runtime::Observation {
    if let Some(failure) = check_exit_status(output) {
        return failure;
    }
    let document = match parse_and_validate_json_document(plan, output) {
        Ok(document) => document,
        Err(failure) => return failure,
    };
    let Ok(summary) = serde_json::from_value::<RunSummary>(document.clone()) else {
        return failed("chaoscontrol output does not match chaoscontrol.run-summary.v1", output);
    };
    if let Err(reason) = validate_summary(request, &summary) {
        return failed(reason, output);
    }
    complete_observation(document, output, "chaoscontrol exploration observed as clean")
}

fn observe_campaign(
    plan: &crate::operation::InvocationPlan,
    request: &super::route::CampaignRequest,
    output: &crate::agent_node::ProcessOutput,
) -> crate::operation::runtime::Observation {
    if let Some(failure) = check_exit_status(output) {
        return failure;
    }
    let document = match parse_and_validate_json_document(plan, output) {
        Ok(document) => document,
        Err(failure) => return failure,
    };
    let Ok(summary) = serde_json::from_value::<CampaignSummary>(document.clone()) else {
        return failed("chaoscontrol output does not match chaoscontrol.campaign-summary.v1", output);
    };
    if let Err(reason) = validate_campaign_summary(request, &summary) {
        return failed(reason, output);
    }
    complete_observation(document, output, "chaoscontrol campaign observed as clean")
}

fn observe_repeatability_gate(
    plan: &crate::operation::InvocationPlan,
    request: &super::route::RepeatabilityGateRequest,
    output: &crate::agent_node::ProcessOutput,
) -> crate::operation::runtime::Observation {
    if let Some(failure) = check_repeatability_exit_status(output) {
        return failure;
    }
    let document = match parse_and_validate_json_document(plan, output) {
        Ok(document) => document,
        Err(failure) => return failure,
    };
    let Ok(receipt) = serde_json::from_value::<RepeatabilityGateReceipt>(document.clone()) else {
        return failed("chaoscontrol output does not match chaoscontrol.explorer-repeatability-gate.v1", output);
    };
    if let Err(reason) = validate_repeatability_receipt(request, &receipt) {
        return failed(reason, output);
    }
    complete_observation(document, output, "chaoscontrol repeatability gate observed as matching")
}

fn is_optional_contract_field(contract: &crate::operation::model::RecordContract, key: &str) -> bool {
    contract.fields.iter().any(|field| !field.required && field.name == key)
}

fn contract_validation_view(
    contract: &crate::operation::model::RecordContract,
    document: &serde_json::Value,
) -> serde_json::Value {
    let Some(object) = document.as_object() else {
        return document.clone();
    };
    let filtered: serde_json::Map<String, serde_json::Value> = object
        .iter()
        .filter(|(key, value)| !(value.is_null() && is_optional_contract_field(contract, key)))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    serde_json::Value::Object(filtered)
}

fn parse_and_validate_json_document(
    plan: &crate::operation::InvocationPlan,
    output: &crate::agent_node::ProcessOutput,
) -> Result<serde_json::Value, crate::operation::runtime::Observation> {
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Err(failed("chaoscontrol output is malformed JSON", output));
    };
    if crate::operation::runtime::output_contains_prohibited_field(&document) {
        return Err(failed("chaoscontrol output contains prohibited secret or overclaim fields", output));
    }
    let contract_view = contract_validation_view(&plan.output_contract, &document);
    let contract_diagnostics = crate::operation::schema::validate_value(
        &plan.output_contract,
        &contract_view,
        "output",
        crate::operation::model::DiagnosticCode::OutputRejected,
    );
    if !contract_diagnostics.is_empty() {
        return Err(failed("chaoscontrol output violates its declared contract", output));
    }
    Ok(document)
}

fn complete_observation(
    document: serde_json::Value,
    output: &crate::agent_node::ProcessOutput,
    diagnostic: &str,
) -> crate::operation::runtime::Observation {
    let Ok(identity) =
        crate::operation::identity::hash_value(crate::operation::runtime::OUTPUT_IDENTITY_DOMAIN, &document)
    else {
        return failed("chaoscontrol output identity failed", output);
    };
    debug_assert!(document.is_object());
    crate::operation::runtime::Observation {
        class: crate::operation::runtime::ObservationClass::Completed,
        output: Some(document),
        output_identity: Some(identity),
        output_bytes: output.stdout.len(),
        stderr_bytes: output.stderr.len(),
        diagnostic: diagnostic.to_string(),
        redacted: true,
    }
}

fn check_exit_status(output: &crate::agent_node::ProcessOutput) -> Option<crate::operation::runtime::Observation> {
    match output.status_code {
        Some(SUCCESS_EXIT_CODE) => None,
        Some(BUGS_FOUND_EXIT_CODE) => {
            Some(failed("chaoscontrol exploration failed with exit code 1 (bugs found)", output))
        }
        Some(ASSERTION_FLOOR_EXIT_CODE) => {
            Some(failed("chaoscontrol exploration failed with exit code 3 (assertion floor failed)", output))
        }
        Some(code) => Some(failed(&format!("chaoscontrol exploration failed with exit code {code}"), output)),
        None => Some(failed("chaoscontrol exploration terminated without an exit status", output)),
    }
}

fn check_repeatability_exit_status(
    output: &crate::agent_node::ProcessOutput,
) -> Option<crate::operation::runtime::Observation> {
    match output.status_code {
        Some(SUCCESS_EXIT_CODE) => None,
        Some(BUGS_FOUND_EXIT_CODE) => {
            Some(failed("chaoscontrol repeatability gate failed with exit code 1 (mismatch)", output))
        }
        Some(OPERATIONAL_EXIT_CODE) => {
            Some(failed("chaoscontrol repeatability gate failed with exit code 2 (operational exclusion)", output))
        }
        Some(ASSERTION_FLOOR_EXIT_CODE) => {
            Some(failed("chaoscontrol repeatability gate failed with exit code 3 (unavailable digests)", output))
        }
        Some(code) => Some(failed(&format!("chaoscontrol repeatability gate failed with exit code {code}"), output)),
        None => Some(failed("chaoscontrol repeatability gate terminated without an exit status", output)),
    }
}

fn validate_repeatability_receipt(
    request: &super::route::RepeatabilityGateRequest,
    receipt: &RepeatabilityGateReceipt,
) -> Result<(), &'static str> {
    debug_assert_eq!(receipt.schema.as_str(), super::route::REPEATABILITY_GATE_SCHEMA);
    if receipt.verdict != RepeatabilityVerdict::Match {
        return Err("chaoscontrol repeatability receipt verdict is not match");
    }
    validate_repeatability_run_outputs(request, &receipt.first, &receipt.second)?;
    let Ok(expected_rounds) = usize::try_from(request.rounds) else {
        return Err("chaoscontrol repeatability admitted rounds exceed platform range");
    };
    let is_rounds_exact = expected_rounds > 0
        && receipt.first.rounds == expected_rounds
        && receipt.second.rounds == expected_rounds;
    if !is_rounds_exact {
        return Err("chaoscontrol repeatability receipt rounds do not match admitted invocation");
    }
    if receipt.first.branches == 0 || receipt.first.branches != receipt.second.branches {
        return Err("chaoscontrol repeatability receipt branches are zero or mismatched");
    }
    if receipt.first.operational_rounds > 0 || receipt.second.operational_rounds > 0 {
        return Err("chaoscontrol repeatability receipt reports operational rounds");
    }
    if receipt.first.unavailable_rounds > 0 || receipt.second.unavailable_rounds > 0 {
        return Err("chaoscontrol repeatability receipt reports unavailable rounds");
    }
    validate_repeatability_config(request, &receipt.config)
}

fn validate_repeatability_run_outputs(
    request: &super::route::RepeatabilityGateRequest,
    first: &RepeatabilityRunFacts,
    second: &RepeatabilityRunFacts,
) -> Result<(), &'static str> {
    if first.output == second.output {
        return Err("chaoscontrol repeatability receipt first and second outputs are identical");
    }
    let are_outputs_contained =
        first.output.is_strictly_within(&request.output_root) && second.output.is_strictly_within(&request.output_root);
    if !are_outputs_contained {
        return Err("chaoscontrol repeatability receipt run outputs escape admitted output_root");
    }
    Ok(())
}

fn validate_repeatability_config(
    request: &super::route::RepeatabilityGateRequest,
    config: &RepeatabilityGateConfig,
) -> Result<(), &'static str> {
    if config.kernel != request.kernel || config.initrd != request.initrd {
        return Err("chaoscontrol repeatability receipt config kernel or initrd does not match admitted invocation");
    }
    if config.workload != request.workload || config.seed != request.seed || config.rounds != request.rounds {
        return Err("chaoscontrol repeatability receipt config does not match admitted invocation");
    }
    let is_capacity_match = u64::try_from(config.branches).ok() == Some(request.branches) && config.vms == request.vms;
    if !is_capacity_match {
        return Err("chaoscontrol repeatability receipt config branches or vms do not match admitted invocation");
    }
    if config.ticks != request.ticks || config.bootstrap_budget != request.bootstrap_budget {
        return Err("chaoscontrol repeatability receipt config ticks or bootstrap_budget do not match invocation");
    }
    if config.quantum != Some(request.quantum) {
        return Err("chaoscontrol repeatability receipt config quantum is missing or does not match admitted invocation");
    }
    if config.mode != Some(request.mode) {
        return Err("chaoscontrol repeatability receipt config mode is missing or does not match admitted invocation");
    }
    if config.random_faults != Some(request.random_faults) {
        return Err(
            "chaoscontrol repeatability receipt config random_faults is missing or does not match admitted invocation",
        );
    }
    if config.max_frontier != request.max_frontier {
        return Err("chaoscontrol repeatability receipt config max_frontier does not match admitted invocation");
    }
    if config.memory_mb != request.memory_mb {
        return Err("chaoscontrol repeatability receipt config memory_mb does not match admitted invocation");
    }
    if config.extra_cmdline != request.extra_cmdline {
        return Err("chaoscontrol repeatability receipt config extra_cmdline does not match admitted invocation");
    }
    validate_repeatability_disk_and_scenario(request, config)
}

fn validate_repeatability_disk_and_scenario(
    request: &super::route::RepeatabilityGateRequest,
    config: &RepeatabilityGateConfig,
) -> Result<(), &'static str> {
    if config.disk_image != request.disk_image {
        return Err("chaoscontrol repeatability receipt config disk_image does not match admitted invocation");
    }
    if config.scenario != request.scenario {
        return Err("chaoscontrol repeatability receipt config scenario does not match admitted invocation");
    }
    if config.scenario_phase_ticks != request.scenario_phase_ticks {
        return Err(
            "chaoscontrol repeatability receipt config scenario_phase_ticks does not match admitted invocation",
        );
    }
    if config.scenario_turns != request.scenario_turns {
        return Err("chaoscontrol repeatability receipt config scenario_turns does not match admitted invocation");
    }
    Ok(())
}

fn validate_summary(request: &super::route::ExploreRequest, summary: &RunSummary) -> Result<(), &'static str> {
    debug_assert_eq!(summary.schema.as_str(), super::route::SUMMARY_SCHEMA);
    let is_clean_header =
        summary.outcome == ExplorationOutcome::Clean && summary.exit_code == i64::from(SUCCESS_EXIT_CODE);
    if !is_clean_header {
        return Err("chaoscontrol summary outcome or exit_code is not clean");
    }
    if summary.bugs_found != 0 || summary.distinct_failing_assertions != 0 {
        return Err("chaoscontrol summary reports bugs or failing assertions");
    }
    if summary.liveness_gaps_count != 0 {
        return Err("chaoscontrol summary reports liveness gaps");
    }
    validate_summary_assertions(summary)?;
    let is_evidence_accepted = summary.collision_safe_assertion_evidence
        && summary.assertion_catalog_status == AssertionCatalogStatus::Accepted;
    if !is_evidence_accepted {
        return Err("chaoscontrol summary lacks collision-safe accepted assertion evidence");
    }
    if !summary.frontier_policy.is_release_eligible() {
        return Err("chaoscontrol summary frontier_policy is not release-eligible");
    }
    validate_summary_parameters(request, summary)?;
    validate_summary_digests(request, summary)
}

fn validate_summary_assertions(summary: &RunSummary) -> Result<(), &'static str> {
    let is_assertion_clean = summary.assertion_floor_failures == 0
        && summary.assertions_failed == 0
        && summary.assertions_total > 0
        && summary.assertions_passed > 0;
    if !is_assertion_clean {
        return Err("chaoscontrol summary reports assertion failures, zero total, or zero passed assertions");
    }
    let accounted_total = summary
        .assertions_passed
        .checked_add(summary.assertions_failed)
        .and_then(|sum| sum.checked_add(summary.assertions_unexercised));
    if accounted_total != Some(summary.assertions_total) {
        return Err("chaoscontrol summary assertion counts do not sum to assertions_total");
    }
    Ok(())
}

fn validate_summary_parameters(
    request: &super::route::ExploreRequest,
    summary: &RunSummary,
) -> Result<(), &'static str> {
    if summary.seed != request.seed
        || summary.rounds_completed != request.rounds
        || summary.num_vms != request.vms.get()
    {
        return Err("chaoscontrol summary seed, rounds_completed, or num_vms does not match admitted invocation");
    }
    if summary.exploration_mode != request.mode || summary.random_faults != request.random_faults {
        return Err("chaoscontrol summary exploration_mode or random_faults does not match admitted invocation");
    }
    if summary.min_assertion_exercise < request.min_assertion_exercise {
        return Err("chaoscontrol summary min_assertion_exercise is below admitted invocation");
    }
    if request.min_assertion_exercise > 0 && summary.assertions_unexercised != 0 {
        return Err("chaoscontrol summary reports unexercised assertions under a non-zero exercise floor");
    }
    Ok(())
}

fn validate_summary_digests(request: &super::route::ExploreRequest, summary: &RunSummary) -> Result<(), &'static str> {
    if let Some(ref pinned_kernel) = request.kernel_blake3
        && &summary.kernel_blake3 != pinned_kernel
    {
        return Err("chaoscontrol summary kernel_blake3 does not match pinned argument");
    }
    if let Some(ref pinned_initrd) = request.initrd_blake3
        && summary.initrd_blake3.as_ref() != Some(pinned_initrd)
    {
        return Err("chaoscontrol summary initrd_blake3 does not match pinned argument");
    }
    Ok(())
}

fn validate_campaign_summary(
    request: &super::route::CampaignRequest,
    summary: &CampaignSummary,
) -> Result<(), &'static str> {
    debug_assert_eq!(summary.schema.as_str(), super::route::CAMPAIGN_SUMMARY_SCHEMA);
    let is_clean_header =
        summary.outcome == ExplorationOutcome::Clean && summary.exit_code == i64::from(SUCCESS_EXIT_CODE);
    if !is_clean_header {
        return Err("chaoscontrol campaign summary outcome or exit_code is not clean");
    }
    if summary.bugs_found != 0 || summary.distinct_failing_assertions != 0 {
        return Err("chaoscontrol campaign summary reports bugs or failing assertions");
    }
    if summary.liveness_gaps_count != 0 {
        return Err("chaoscontrol campaign summary reports liveness gaps");
    }
    if !summary.collision_safe_assertion_evidence {
        return Err("chaoscontrol campaign summary lacks collision-safe assertion evidence");
    }
    if !summary.frontier_policy.is_release_eligible() {
        return Err("chaoscontrol campaign summary frontier_policy is not release-eligible");
    }
    validate_campaign_assertions(request, summary)?;
    validate_campaign_seeds(request, summary)?;
    validate_campaign_parameters(request, summary)?;
    validate_campaign_digests(request, summary)
}

fn validate_campaign_assertions(
    request: &super::route::CampaignRequest,
    summary: &CampaignSummary,
) -> Result<(), &'static str> {
    let is_assertion_clean = summary.assertion_floor_failures == 0
        && summary.assertions_failed == 0
        && summary.assertions_total > 0
        && summary.assertions_passed > 0;
    if !is_assertion_clean {
        return Err("chaoscontrol campaign summary reports assertion failures, zero total, or zero passed assertions");
    }
    let accounted_total = summary
        .assertions_passed
        .checked_add(summary.assertions_failed)
        .and_then(|sum| sum.checked_add(summary.assertions_unexercised));
    if accounted_total != Some(summary.assertions_total) {
        return Err("chaoscontrol campaign summary assertion counts do not sum to assertions_total");
    }
    if summary.min_assertion_exercise != request.min_assertion_exercise {
        return Err("chaoscontrol campaign summary min_assertion_exercise does not match admitted invocation");
    }
    if request.min_assertion_exercise > 0 && summary.assertions_unexercised != 0 {
        return Err("chaoscontrol campaign summary reports unexercised assertions under a non-zero exercise floor");
    }
    Ok(())
}

fn validate_campaign_seeds(
    request: &super::route::CampaignRequest,
    summary: &CampaignSummary,
) -> Result<(), &'static str> {
    let Ok(expected_seeds) = request.seed_spec.expected_seeds() else {
        return Err("chaoscontrol campaign expected seed set is invalid");
    };
    let expected_count = request.seed_spec.expected_seed_count();
    debug_assert_eq!(
        expected_seeds.len(),
        usize::try_from(expected_count).unwrap_or(usize::MAX)
    );
    if summary.seeds_completed != expected_count || summary.seeds != expected_seeds {
        return Err("chaoscontrol campaign summary seeds_completed or seeds does not match admitted invocation");
    }
    Ok(())
}

fn validate_campaign_parameters(
    request: &super::route::CampaignRequest,
    summary: &CampaignSummary,
) -> Result<(), &'static str> {
    if summary.total_rounds == 0 || summary.num_vms != request.vms.get() {
        return Err("chaoscontrol campaign summary total_rounds is zero or num_vms does not match invocation");
    }
    if summary.exploration_mode != request.mode || summary.random_faults != request.random_faults {
        return Err("chaoscontrol campaign summary exploration_mode or random_faults does not match invocation");
    }
    if summary.scenario != request.scenario {
        return Err("chaoscontrol campaign summary scenario does not match admitted invocation");
    }
    Ok(())
}

fn validate_campaign_digests(
    request: &super::route::CampaignRequest,
    summary: &CampaignSummary,
) -> Result<(), &'static str> {
    if let Some(ref pinned_kernel) = request.kernel_blake3
        && &summary.kernel_blake3 != pinned_kernel
    {
        return Err("chaoscontrol campaign summary kernel_blake3 does not match pinned argument");
    }
    if let Some(ref pinned_initrd) = request.initrd_blake3
        && summary.initrd_blake3.as_ref() != Some(pinned_initrd)
    {
        return Err("chaoscontrol campaign summary initrd_blake3 does not match pinned argument");
    }
    if summary.disk_image_blake3 != request.disk_image_blake3 {
        return Err("chaoscontrol campaign summary disk_image_blake3 does not match admitted invocation");
    }
    Ok(())
}

fn failed(message: &str, output: &crate::agent_node::ProcessOutput) -> crate::operation::runtime::Observation {
    crate::operation::runtime::Observation {
        class: crate::operation::runtime::ObservationClass::DeterministicFailure,
        output: None,
        output_identity: None,
        output_bytes: output.stdout.len(),
        stderr_bytes: output.stderr.len(),
        diagnostic: message.to_string(),
        redacted: true,
    }
}
