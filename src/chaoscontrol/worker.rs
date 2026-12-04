//! Imperative adapter between the guarded operation process runtime and
//! `chaoscontrol-explore`.
//!
//! Before dispatch it validates all arguments, checks that `kernel` and `initrd`
//! are regular non-symlink files (verifying pinned BLAKE3 digests streamingly),
//! prepares a non-symlink `output_dir` with `0700` permissions on Unix, and
//! builds the exact CLI argv. After execution it parses and validates
//! `chaoscontrol.run-summary.v1` fail-closed.

const HASH_BUFFER_BYTES: usize = 65_536;
const MAXIMUM_IMAGE_BYTES: u64 = 1_073_741_824;
const MAXIMUM_HASH_CHUNKS: usize = 16_385;
const CLEAN_OUTCOME: &str = "clean";
const ACCEPTED_CATALOG_STATUS: &str = "accepted";
const SUCCESS_EXIT_CODE: i32 = 0;
const BUGS_FOUND_EXIT_CODE: i32 = 1;
const ASSERTION_FLOOR_EXIT_CODE: i32 = 3;
#[cfg(unix)]
const OUTPUT_DIR_MODE: u32 = 0o700;

/// Typed projection of `chaoscontrol.run-summary.v1` verified by [`observe`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct RunSummary {
    pub schema: String,
    pub outcome: String,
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
    pub assertion_catalog_status: String,
    pub exploration_mode: String,
    pub frontier_policy: String,
    pub kernel_blake3: String,
    pub initrd_blake3: Option<String>,
    pub min_assertion_exercise: u64,
    pub non_claims: Vec<serde_json::Value>,
    pub num_vms: u64,
    pub random_faults: bool,
    pub rounds_completed: u64,
    pub seed: u64,
    pub total_branches: u64,
    pub total_edges: u64,
}

/// Validate artifacts and build the exact `chaoscontrol-explore` process request.
pub fn process_request(
    plan: &crate::operation::InvocationPlan,
) -> Result<crate::agent_node::ProcessRequest, super::Error> {
    let request = super::route::decode_arguments(plan)?;
    verify_regular_file(std::path::Path::new(&request.kernel), request.kernel_blake3.as_deref())?;
    verify_regular_file(std::path::Path::new(&request.initrd), request.initrd_blake3.as_deref())?;
    ensure_safe_output_dir(std::path::Path::new(&request.output_dir))?;
    let args = build_argv(&request);
    debug_assert_eq!(args.first().map(String::as_str), Some("run"));
    debug_assert_eq!(args.last().map(String::as_str), Some("--json"));
    Ok(crate::agent_node::ProcessRequest {
        program: plan.runtime.executable_path.clone(),
        args,
        cwd: Some(request.repository_root),
        env: std::collections::BTreeMap::new(),
        stdin: Vec::new(),
        timeout_secs: plan.bounds.timeout_seconds,
        output_limit_bytes: plan.bounds.output_bytes,
    })
}

fn build_argv(request: &super::route::ExploreRequest) -> Vec<String> {
    let random_faults_flag = if request.random_faults { "true" } else { "false" };
    let mut args = vec![
        "run".to_string(),
        "--kernel".to_string(),
        request.kernel.clone(),
        "--initrd".to_string(),
        request.initrd.clone(),
        "--output".to_string(),
        request.output_dir.clone(),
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
    if let Some(ref cmdline) = request.extra_cmdline {
        args.push("--extra-cmdline".to_string());
        args.push(cmdline.clone());
    }
    args.push("--json".to_string());
    args
}

fn verify_regular_file(path: &std::path::Path, expected_blake3: Option<&str>) -> Result<(), super::Error> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| super::Error::ArtifactUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAXIMUM_IMAGE_BYTES {
        return Err(super::Error::ArtifactUnavailable);
    }
    let Some(expected) = expected_blake3 else {
        return Ok(());
    };
    let actual = hash_regular_file(path)?;
    if actual != expected {
        return Err(super::Error::IdentityMismatch);
    }
    Ok(())
}

fn hash_regular_file(path: &std::path::Path) -> Result<String, super::Error> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).map_err(|_| super::Error::ArtifactUnavailable)?;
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
            return Ok(format!("{}{}", crate::operation::model::BLAKE3_PREFIX, hasher.finalize().to_hex()));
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

fn ensure_safe_output_dir(path: &std::path::Path) -> Result<(), super::Error> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(super::Error::UnsafeOutputDir);
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_private_output_dir(path),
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
    let Ok(request) = super::route::decode_arguments(plan) else {
        return failed("chaoscontrol observation could not be bound to its invocation", output);
    };
    if let Some(failure) = check_exit_status(output) {
        return failure;
    }
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return failed("chaoscontrol output is malformed JSON", output);
    };
    if crate::operation::runtime::output_contains_prohibited_field(&document) {
        return failed("chaoscontrol output contains prohibited secret or overclaim fields", output);
    }
    let contract_diagnostics = crate::operation::schema::validate_value(
        &plan.output_contract,
        &document,
        "output",
        crate::operation::model::DiagnosticCode::OutputRejected,
    );
    if !contract_diagnostics.is_empty() {
        return failed("chaoscontrol output violates its declared contract", output);
    }
    let Ok(summary) = serde_json::from_value::<RunSummary>(document.clone()) else {
        return failed("chaoscontrol output does not match chaoscontrol.run-summary.v1", output);
    };
    if let Err(reason) = validate_summary(&request, &summary) {
        return failed(reason, output);
    }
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
        diagnostic: "chaoscontrol exploration observed as clean".to_string(),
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

fn validate_summary(request: &super::route::ExploreRequest, summary: &RunSummary) -> Result<(), &'static str> {
    let is_clean_header = summary.schema == super::route::SUMMARY_SCHEMA
        && summary.outcome == CLEAN_OUTCOME
        && summary.exit_code == i64::from(SUCCESS_EXIT_CODE);
    if !is_clean_header {
        return Err("chaoscontrol summary schema, outcome, or exit_code is not clean");
    }
    if summary.bugs_found != 0 || summary.distinct_failing_assertions != 0 {
        return Err("chaoscontrol summary reports bugs or failing assertions");
    }
    if summary.liveness_gaps_count != 0 {
        return Err("chaoscontrol summary reports liveness gaps");
    }
    let is_assertion_clean =
        summary.assertion_floor_failures == 0 && summary.assertions_failed == 0 && summary.assertions_total > 0;
    if !is_assertion_clean {
        return Err("chaoscontrol summary reports assertion failures or zero assertions");
    }
    let is_evidence_accepted =
        summary.collision_safe_assertion_evidence && summary.assertion_catalog_status == ACCEPTED_CATALOG_STATUS;
    if !is_evidence_accepted {
        return Err("chaoscontrol summary lacks collision-safe accepted assertion evidence");
    }
    validate_summary_digests(request, summary)
}

fn validate_summary_digests(request: &super::route::ExploreRequest, summary: &RunSummary) -> Result<(), &'static str> {
    if !crate::operation::identity::validate(&summary.kernel_blake3) {
        return Err("chaoscontrol summary kernel_blake3 is not a canonical BLAKE3 identity");
    }
    if summary.initrd_blake3.as_deref().is_some_and(|digest| !crate::operation::identity::validate(digest)) {
        return Err("chaoscontrol summary initrd_blake3 is not a canonical BLAKE3 identity");
    }
    if let Some(pinned_kernel) = request.kernel_blake3.as_deref()
        && summary.kernel_blake3 != pinned_kernel
    {
        return Err("chaoscontrol summary kernel_blake3 does not match pinned argument");
    }
    if let Some(pinned_initrd) = request.initrd_blake3.as_deref()
        && summary.initrd_blake3.as_deref() != Some(pinned_initrd)
    {
        return Err("chaoscontrol summary initrd_blake3 does not match pinned argument");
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
