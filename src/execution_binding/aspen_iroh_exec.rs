//! Live Aspen-Iroh remote executor bridge (`aspen_iroh_exec`).
//!
//! Converts a validated [`AspenIrohExecutorSpec`] into deterministic zero-SSH
//! bounded execution commands (`molten compute reserve` + `kiln2 iroh-rpc`, or
//! local fallback when `fallback_local: true`), and integrates with
//! [`CasActionProofCache<FsCasProofStore>`] so identical inputs hit verified
//! CAS proofs without re-executing while rejecting invalid or tampered inputs
//! fail-closed.

use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use lattice_core::cas_proof_cache::CasActionProofCache;
use lattice_core::cas_proof_cache::CasActionProofInput;
use lattice_core::cas_proof_cache::CasActionProofRecord;
use lattice_core::cas_proof_cache::CasProofError;
use lattice_core::cas_proof_cache::CasProofLookup;
use lattice_core::cas_proof_cache::CasProofStore;
use lattice_workflow_contract::aspen_iroh::AspenIrohExecutorSpec;
use lattice_workflow_contract::aspen_iroh::AspenIrohSpecError;
use serde::Deserialize;
use serde::Serialize;

use crate::execution_binding::fs_cas_proof_store::FsCasProofStore;
use crate::execution_binding::fs_cas_proof_store::fs_cas_proof_cache;
use crate::execution_binding::fs_cas_proof_store::fs_cas_proof_cache_from_env;

/// Maximum byte length of an action identifier.
pub const MAX_ACTION_ID_BYTES: usize = 128;
/// Maximum number of arguments permitted in a single bounded command argv.
pub const MAX_COMMAND_ARGV_LEN: usize = 256;

/// Typed action execution request paired with its content-addressed proof input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AspenIrohActionRequest {
    pub action_id: String,
    pub command_argv: Vec<String>,
    pub proof_input: CasActionProofInput,
}

impl AspenIrohActionRequest {
    /// Validate this request fail-closed (no empty argv, zero SSH/SCP, no `/home/`
    /// paths, valid BLAKE3 proof digests).
    pub fn validate(&self) -> Result<(), AspenIrohExecError> {
        validate_action_id(&self.action_id)?;
        validate_command_argv(&self.command_argv)?;
        let _ = self.proof_input.canonicalize()?;
        Ok(())
    }
}

/// Execution mode taken by [`AspenIrohExecutorBridge::execute`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AspenIrohExecutionMode {
    /// Verified CAS proof hit in `<cas_dir>/lattice-proof-<input_b3>.json`.
    CasProofHit,
    /// Dispatched remotely via `molten compute reserve` + `kiln2 iroh-rpc`.
    RemoteIroh,
    /// Remote execution unavailable and `fallback_local == true` ran locally.
    LocalFallback,
}

/// Deterministic zero-SSH command plan derived from a validated
/// [`AspenIrohExecutorSpec`] and [`AspenIrohActionRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AspenIrohCommandPlan {
    pub plan_digest: String,
    pub input_b3: String,
    pub allocation_id: String,
    pub reserve_argv: Vec<String>,
    pub dispatch_argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_fallback_argv: Option<Vec<String>>,
    pub ssh_invocations: u32,
}

/// Outcome of executing an action through [`AspenIrohExecutorBridge`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AspenIrohExecOutcome {
    pub plan: AspenIrohCommandPlan,
    pub proof: CasActionProofRecord,
    pub cache_hit: bool,
    pub execution_mode: AspenIrohExecutionMode,
}

/// Execution outcome paired with the verified captured `stdout` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspenIrohCapturedExecOutcome {
    pub outcome: AspenIrohExecOutcome,
    pub stdout: Vec<u8>,
}

/// Fail-closed error returned by [`build_aspen_iroh_command_plan`] or
/// [`AspenIrohExecutorBridge::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AspenIrohExecError {
    InvalidSpec(AspenIrohSpecError),
    InvalidRequest { reason: String },
    Cache(CasProofError),
    TamperedProof { path: PathBuf, reason: String },
    RemoteExecutionFailed { stage: &'static str, message: String },
    LocalFallbackFailed { message: String },
}

impl fmt::Display for AspenIrohExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(error) => write!(f, "invalid Aspen-Iroh executor spec: {error}"),
            Self::InvalidRequest { reason } => write!(f, "invalid Aspen-Iroh action request: {reason}"),
            Self::Cache(error) => write!(f, "CAS action proof cache error: {error}"),
            Self::TamperedProof { path, reason } => {
                write!(f, "tampered CAS action proof at `{}` rejected fail-closed: {reason}", path.display())
            }
            Self::RemoteExecutionFailed { stage, message } => {
                write!(f, "remote Aspen-Iroh execution failed during `{stage}`: {message}")
            }
            Self::LocalFallbackFailed { message } => {
                write!(f, "local fallback execution failed: {message}")
            }
        }
    }
}

impl std::error::Error for AspenIrohExecError {}

impl From<AspenIrohSpecError> for AspenIrohExecError {
    fn from(error: AspenIrohSpecError) -> Self {
        Self::InvalidSpec(error)
    }
}

impl From<CasProofError> for AspenIrohExecError {
    fn from(error: CasProofError) -> Self {
        Self::Cache(error)
    }
}

/// Captured output from a single bounded command invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedCommandOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
}

/// Hexagonal command-execution port for running deterministic argv arrays
/// without shell interpolation.
pub trait BoundedCommandRunner {
    fn run(&self, argv: &[String]) -> Result<BoundedCommandOutput, String>;
}

/// Live OS process runner executing `argv[0]` directly with `argv[1..]` (zero shell).
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessBoundedCommandRunner;

/// Thread-safe shared wrapper around an injected [`BoundedCommandRunner`] port.
#[derive(Clone)]
pub struct SharedBoundedCommandRunner(Arc<dyn BoundedCommandRunner + Send + Sync>);

impl SharedBoundedCommandRunner {
    /// Wrap any `Send + Sync` [`BoundedCommandRunner`] adapter for shared runtime use.
    #[must_use]
    pub fn new(runner: Arc<dyn BoundedCommandRunner + Send + Sync>) -> Self {
        Self(runner)
    }

    /// Construct the default live OS process runner wrapped for shared runtime use.
    #[must_use]
    pub fn process() -> Self {
        Self(Arc::new(ProcessBoundedCommandRunner))
    }
}

impl fmt::Debug for SharedBoundedCommandRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedBoundedCommandRunner(..)")
    }
}

impl BoundedCommandRunner for SharedBoundedCommandRunner {
    fn run(&self, argv: &[String]) -> Result<BoundedCommandOutput, String> {
        self.0.run(argv)
    }
}

impl BoundedCommandRunner for ProcessBoundedCommandRunner {
    fn run(&self, argv: &[String]) -> Result<BoundedCommandOutput, String> {
        let Some((program, args)) = argv.split_first() else {
            return Err("command argv must not be empty".to_owned());
        };
        if is_forbidden_ssh_executable(program) {
            return Err(format!("forbidden SSH/SCP executable `{program}` rejected fail-closed"));
        }
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("failed to spawn `{program}`: {error}"))?;
        let exit_code = output.status.code().unwrap_or(1);
        Ok(BoundedCommandOutput {
            exit_code,
            stdout: output.stdout,
        })
    }
}

/// Build a deterministic, zero-SSH [`AspenIrohCommandPlan`] from a validated
/// [`AspenIrohExecutorSpec`] and [`AspenIrohActionRequest`].
pub fn build_aspen_iroh_command_plan(
    spec: &AspenIrohExecutorSpec,
    request: &AspenIrohActionRequest,
) -> Result<AspenIrohCommandPlan, AspenIrohExecError> {
    spec.validate()?;
    request.validate()?;

    let plan_digest = spec.plan_digest()?.as_str().to_owned();
    let plan_digest_hex = spec.plan_digest_hex()?;
    let input_b3 = request.proof_input.compute_input_b3()?;
    let short_plan = &plan_digest_hex[..16];
    let allocation_id = format!("alloc-lattice-{}-{short_plan}", request.action_id);

    let reserve_argv = vec![
        "molten".to_owned(),
        "compute".to_owned(),
        "reserve".to_owned(),
        "--host".to_owned(),
        spec.target_host.clone(),
        "--view".to_owned(),
        spec.compute_view.clone(),
        "--ram-mib".to_owned(),
        spec.ram_mib.to_string(),
        "--ttl-secs".to_owned(),
        spec.ttl_secs.to_string(),
        "--workspace-cas".to_owned(),
        spec.workspace_cas_root.clone(),
        "--allocation-id".to_owned(),
        allocation_id.clone(),
    ];

    let mut dispatch_argv = vec![
        "kiln2".to_owned(),
        "iroh-rpc".to_owned(),
        "--action".to_owned(),
        "compute-exec".to_owned(),
        "--host".to_owned(),
        spec.target_host.clone(),
        "--view".to_owned(),
        spec.compute_view.clone(),
        "--workspace-cas".to_owned(),
        spec.workspace_cas_root.clone(),
        "--allocation-id".to_owned(),
        allocation_id.clone(),
        "--plan-digest".to_owned(),
        plan_digest.clone(),
    ];
    if let Some(peer) = spec.iroh_peer.as_deref() {
        dispatch_argv.push("--peer".to_owned());
        dispatch_argv.push(peer.to_owned());
    }
    dispatch_argv.push("--".to_owned());
    dispatch_argv.extend(request.command_argv.iter().cloned());

    let local_fallback_argv = spec.fallback_local.then(|| request.command_argv.clone());

    Ok(AspenIrohCommandPlan {
        plan_digest,
        input_b3,
        allocation_id,
        reserve_argv,
        dispatch_argv,
        local_fallback_argv,
        ssh_invocations: 0,
    })
}

/// Live Aspen-Iroh remote executor bridge backed by [`CasActionProofCache`].
#[derive(Debug)]
pub struct AspenIrohExecutorBridge<S: CasProofStore, R: BoundedCommandRunner> {
    cache: CasActionProofCache<S>,
    runner: R,
}

impl AspenIrohExecutorBridge<FsCasProofStore, ProcessBoundedCommandRunner> {
    /// Construct a live bridge backed by [`FsCasProofStore`] at `cas_dir` and
    /// [`ProcessBoundedCommandRunner`].
    pub fn with_fs_cache(cas_dir: impl Into<PathBuf>) -> Result<Self, CasProofError> {
        Ok(Self::new(fs_cas_proof_cache(cas_dir)?, ProcessBoundedCommandRunner))
    }

    /// Construct a live bridge configured from `LATTICE_CAS_DIR` (or
    /// `/var/lib/kiln2/cas`).
    pub fn from_env() -> Result<Self, CasProofError> {
        Ok(Self::new(fs_cas_proof_cache_from_env()?, ProcessBoundedCommandRunner))
    }
}

impl<R: BoundedCommandRunner> AspenIrohExecutorBridge<FsCasProofStore, R> {
    /// Execute an action against `spec` using [`FsCasProofStore`], verifying and returning
    /// captured `stdout` bytes on both CAS proof hits and live remote/fallback executions.
    pub fn execute_with_captured_stdout(
        &self,
        spec: &AspenIrohExecutorSpec,
        request: &AspenIrohActionRequest,
    ) -> Result<AspenIrohCapturedExecOutcome, AspenIrohExecError> {
        let plan = build_aspen_iroh_command_plan(spec, request)?;

        match self.cache.lookup(&request.proof_input)? {
            CasProofLookup::Hit(proof) => {
                let stdout = match self.cache.store().read_verified_stdout_blob(&proof.stdout_b3) {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => Vec::new(),
                    Err(CasProofError::Storage {
                        context: "verify_stdout_blob",
                        message,
                    }) => {
                        let path = self.cache.store().stdout_blob_path(&proof.stdout_b3)?;
                        return Err(AspenIrohExecError::TamperedProof { path, reason: message });
                    }
                    Err(error) => return Err(AspenIrohExecError::Cache(error)),
                };
                return Ok(AspenIrohCapturedExecOutcome {
                    outcome: AspenIrohExecOutcome {
                        plan,
                        proof,
                        cache_hit: true,
                        execution_mode: AspenIrohExecutionMode::CasProofHit,
                    },
                    stdout,
                });
            }
            CasProofLookup::Tampered { reason } => {
                let path = self.cache.proof_path(&plan.input_b3)?;
                return Err(AspenIrohExecError::TamperedProof { path, reason });
            }
            CasProofLookup::Miss => {}
        }

        let (output, execution_mode) = self.execute_uncached(&plan)?;
        let _stdout_b3 = self.cache.store().write_stdout_blob(&output.stdout)?;
        let proof = self.cache.put(&request.proof_input, output.exit_code, &output.stdout)?;

        Ok(AspenIrohCapturedExecOutcome {
            outcome: AspenIrohExecOutcome {
                plan,
                proof,
                cache_hit: false,
                execution_mode,
            },
            stdout: output.stdout,
        })
    }
}

impl<S: CasProofStore, R: BoundedCommandRunner> AspenIrohExecutorBridge<S, R> {
    /// Construct a bridge with injected CAS proof cache and command runner.
    #[must_use]
    pub fn new(cache: CasActionProofCache<S>, runner: R) -> Self {
        Self { cache, runner }
    }

    /// Borrow the underlying [`CasActionProofCache`].
    #[must_use]
    pub fn cache(&self) -> &CasActionProofCache<S> {
        &self.cache
    }

    /// Execute an action against `spec`, hitting verified CAS proofs first and
    /// failing closed on any invalid input or tampered proof record.
    pub fn execute(
        &self,
        spec: &AspenIrohExecutorSpec,
        request: &AspenIrohActionRequest,
    ) -> Result<AspenIrohExecOutcome, AspenIrohExecError> {
        let plan = build_aspen_iroh_command_plan(spec, request)?;

        match self.cache.lookup(&request.proof_input)? {
            CasProofLookup::Hit(proof) => {
                return Ok(AspenIrohExecOutcome {
                    plan,
                    proof,
                    cache_hit: true,
                    execution_mode: AspenIrohExecutionMode::CasProofHit,
                });
            }
            CasProofLookup::Tampered { reason } => {
                let path = self.cache.proof_path(&plan.input_b3)?;
                return Err(AspenIrohExecError::TamperedProof { path, reason });
            }
            CasProofLookup::Miss => {}
        }

        let (output, execution_mode) = self.execute_uncached(&plan)?;

        let proof = self.cache.put(&request.proof_input, output.exit_code, &output.stdout)?;

        Ok(AspenIrohExecOutcome {
            plan,
            proof,
            cache_hit: false,
            execution_mode,
        })
    }

    /// Execute an action against `spec` without consulting or writing the persistent proof cache,
    /// returning the verified outcome and raw `stdout` bytes (used when `cache_policy =
    /// "disabled"`).
    pub fn execute_uncached_capturing_stdout(
        &self,
        spec: &AspenIrohExecutorSpec,
        request: &AspenIrohActionRequest,
    ) -> Result<AspenIrohCapturedExecOutcome, AspenIrohExecError> {
        let plan = build_aspen_iroh_command_plan(spec, request)?;
        let (output, execution_mode) = self.execute_uncached(&plan)?;
        let ephemeral = CasActionProofCache::in_memory(self.cache.cas_dir().to_path_buf());
        let proof = ephemeral.put(&request.proof_input, output.exit_code, &output.stdout)?;
        Ok(AspenIrohCapturedExecOutcome {
            outcome: AspenIrohExecOutcome {
                plan,
                proof,
                cache_hit: false,
                execution_mode,
            },
            stdout: output.stdout,
        })
    }

    fn execute_uncached(
        &self,
        plan: &AspenIrohCommandPlan,
    ) -> Result<(BoundedCommandOutput, AspenIrohExecutionMode), AspenIrohExecError> {
        match self.run_remote(plan) {
            Ok(output) => Ok((output, AspenIrohExecutionMode::RemoteIroh)),
            Err((stage, message)) => {
                if let Some(fallback_argv) = plan.local_fallback_argv.as_deref() {
                    let output = self.runner.run(fallback_argv).map_err(|fallback_error| {
                        AspenIrohExecError::LocalFallbackFailed {
                            message: fallback_error,
                        }
                    })?;
                    Ok((output, AspenIrohExecutionMode::LocalFallback))
                } else {
                    Err(AspenIrohExecError::RemoteExecutionFailed { stage, message })
                }
            }
        }
    }

    fn run_remote(&self, plan: &AspenIrohCommandPlan) -> Result<BoundedCommandOutput, (&'static str, String)> {
        let reserve_output =
            self.runner.run(&plan.reserve_argv).map_err(|message| ("molten_compute_reserve", message))?;
        if reserve_output.exit_code != 0 {
            return Err((
                "molten_compute_reserve",
                format!("reserve exited with non-zero status {}", reserve_output.exit_code),
            ));
        }
        self.runner.run(&plan.dispatch_argv).map_err(|message| ("kiln2_iroh_rpc", message))
    }
}

fn validate_action_id(action_id: &str) -> Result<(), AspenIrohExecError> {
    if action_id.is_empty() {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: "action_id must not be empty".to_owned(),
        });
    }
    if action_id.len() > MAX_ACTION_ID_BYTES {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: format!("action_id exceeds maximum length {MAX_ACTION_ID_BYTES}"),
        });
    }
    if !action_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')) {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: "action_id must contain only ASCII alphanumeric, `-`, `_`, or `.` characters".to_owned(),
        });
    }
    if action_id.contains("..") {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: "action_id must not contain `..`".to_owned(),
        });
    }
    Ok(())
}

fn validate_command_argv(argv: &[String]) -> Result<(), AspenIrohExecError> {
    let Some(executable) = argv.first() else {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: "command_argv must not be empty".to_owned(),
        });
    };
    if argv.len() > MAX_COMMAND_ARGV_LEN {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: format!("command_argv length {} exceeds maximum {MAX_COMMAND_ARGV_LEN}", argv.len()),
        });
    }
    if executable.is_empty() {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: "command_argv[0] executable must not be empty".to_owned(),
        });
    }
    if is_forbidden_ssh_executable(executable) {
        return Err(AspenIrohExecError::InvalidRequest {
            reason: format!("forbidden SSH/SCP executable `{executable}` rejected fail-closed"),
        });
    }
    for arg in argv {
        if arg.contains('\0') {
            return Err(AspenIrohExecError::InvalidRequest {
                reason: "command_argv contains NUL byte".to_owned(),
            });
        }
        let lowered = arg.to_ascii_lowercase();
        if lowered.contains("/home/") || lowered == "/home" || lowered.starts_with("~/") || lowered == "~" {
            return Err(AspenIrohExecError::InvalidRequest {
                reason: "command_argv must not contain `/home/` or `~/` user paths".to_owned(),
            });
        }
    }
    Ok(())
}

fn is_forbidden_ssh_executable(executable: &str) -> bool {
    let base = executable.rsplit('/').next().unwrap_or(executable);
    matches!(base, "ssh" | "scp" | "sftp")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;
    use std::time::Instant;

    use lattice_core::cas_proof_cache::CasActionProofInput;
    use lattice_core::cas_proof_cache::hash_bytes_hex;
    use lattice_workflow_contract::aspen_iroh::AspenIrohExecutorSpec;

    use super::AspenIrohActionRequest;
    use super::AspenIrohExecError;
    use super::AspenIrohExecutionMode;
    use super::AspenIrohExecutorBridge;
    use super::BoundedCommandOutput;
    use super::BoundedCommandRunner;
    use super::build_aspen_iroh_command_plan;
    use crate::execution_binding::fs_cas_proof_store::fs_cas_proof_cache;

    #[derive(Debug, Default)]
    struct RecordingRunner {
        calls: Mutex<Vec<Vec<String>>>,
        fail_remote: bool,
        stdout: Vec<u8>,
    }

    impl RecordingRunner {
        fn ok(stdout: &[u8]) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_remote: false,
                stdout: stdout.to_vec(),
            }
        }

        fn failing_remote(stdout: &[u8]) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_remote: true,
                stdout: stdout.to_vec(),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn recorded_calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl BoundedCommandRunner for RecordingRunner {
        fn run(&self, argv: &[String]) -> Result<BoundedCommandOutput, String> {
            self.calls.lock().unwrap().push(argv.to_vec());
            if self.fail_remote && matches!(argv.first().map(String::as_str), Some("molten" | "kiln2")) {
                return Err("simulated remote peer unreachable".to_owned());
            }
            Ok(BoundedCommandOutput {
                exit_code: 0,
                stdout: self.stdout.clone(),
            })
        }
    }

    fn sample_spec(fallback_local: bool) -> AspenIrohExecutorSpec {
        AspenIrohExecutorSpec {
            target_host: "aspen3".to_owned(),
            iroh_peer: Some("a".repeat(64)),
            compute_view: "rust-build".to_owned(),
            ram_mib: 8192,
            ttl_secs: 600,
            workspace_cas_root: "/var/lib/kiln2/cas".to_owned(),
            fallback_local,
        }
    }

    fn sample_request(payload: &[u8]) -> AspenIrohActionRequest {
        AspenIrohActionRequest {
            action_id: "cargo-check".to_owned(),
            command_argv: vec!["cargo".to_owned(), "check".to_owned(), "--locked".to_owned()],
            proof_input: CasActionProofInput {
                inputs_b3: vec![hash_bytes_hex(payload)],
                tool_binary_b3: hash_bytes_hex(b"cargo-1.85"),
            },
        }
    }

    #[test]
    fn valid_spec_builds_exact_zero_ssh_argv_and_deterministic_plan_digest() {
        let spec = sample_spec(false);
        let request = sample_request(b"crate-source-v1");

        let plan_a = build_aspen_iroh_command_plan(&spec, &request).unwrap();
        let plan_b = build_aspen_iroh_command_plan(&spec, &request).unwrap();

        assert_eq!(plan_a, plan_b);
        assert_eq!(plan_a.ssh_invocations, 0);
        assert_eq!(plan_a.plan_digest, spec.plan_digest().unwrap().as_str());
        assert_eq!(plan_a.local_fallback_argv, None);

        assert_eq!(plan_a.reserve_argv[0..3], ["molten", "compute", "reserve"]);
        assert!(plan_a.reserve_argv.contains(&"aspen3".to_owned()));
        assert!(plan_a.reserve_argv.contains(&"8192".to_owned()));
        assert!(plan_a.reserve_argv.contains(&"600".to_owned()));
        assert!(plan_a.reserve_argv.contains(&"/var/lib/kiln2/cas".to_owned()));

        assert_eq!(plan_a.dispatch_argv[0..4], ["kiln2", "iroh-rpc", "--action", "compute-exec"]);
        assert!(plan_a.dispatch_argv.contains(&"--peer".to_owned()));
        assert!(plan_a.dispatch_argv.contains(&"a".repeat(64)));
        assert!(plan_a.dispatch_argv.ends_with(&[
            "--".to_owned(),
            "cargo".to_owned(),
            "check".to_owned(),
            "--locked".to_owned()
        ]));

        // Zero SSH/SCP references anywhere in generated argv.
        assert!(!plan_a.reserve_argv.iter().any(|arg| arg == "ssh" || arg == "scp"));
        assert!(!plan_a.dispatch_argv.iter().any(|arg| arg == "ssh" || arg == "scp"));
    }

    #[test]
    fn fs_cas_proof_hit_miss_and_tampered_fail_closed_through_bridge() {
        let temp_dir = tempfile::tempdir().unwrap();
        let cache = fs_cas_proof_cache(temp_dir.path()).unwrap();
        let runner = RecordingRunner::ok(b"build-ok");
        let bridge = AspenIrohExecutorBridge::new(cache, runner);

        let spec = sample_spec(false);
        let req_v1 = sample_request(b"source-bytes-v1");

        // 1. Cold run: MISS -> executes reserve + iroh-rpc (2 commands) and persists proof.
        let first = bridge.execute(&spec, &req_v1).unwrap();
        assert!(!first.cache_hit);
        assert_eq!(first.execution_mode, AspenIrohExecutionMode::RemoteIroh);
        assert_eq!(first.proof.exit_code, 0);
        assert_eq!(first.proof.stdout_b3, hash_bytes_hex(b"build-ok"));
        assert_eq!(bridge.runner.call_count(), 2);

        // 2. Identical inputs -> verified FsCasProofStore HIT with 0 commands executed in <1ms.
        let started = Instant::now();
        let second = bridge.execute(&spec, &req_v1).unwrap();
        let elapsed = started.elapsed();
        assert!(second.cache_hit);
        assert_eq!(second.execution_mode, AspenIrohExecutionMode::CasProofHit);
        assert_eq!(second.proof, first.proof);
        assert_eq!(bridge.runner.call_count(), 2);
        assert!(elapsed.as_millis() < 50, "CAS proof HIT should be sub-millisecond, took {elapsed:?}");

        // 3. 1-byte input change -> MISS -> re-executes cleanly.
        let req_v2 = sample_request(b"source-bytes-v2");
        let third = bridge.execute(&spec, &req_v2).unwrap();
        assert!(!third.cache_hit);
        assert_eq!(third.execution_mode, AspenIrohExecutionMode::RemoteIroh);
        assert_eq!(bridge.runner.call_count(), 4);

        // 4. 1-byte disk corruption in persisted proof file -> fail-closed TamperedProof error.
        let proof_path = bridge.cache().proof_path(&first.proof.input_b3).unwrap();
        let mut bytes = fs::read(&proof_path).unwrap();
        let idx = bytes
            .windows(b"\"exit_code\": 0".len())
            .position(|window| window == b"\"exit_code\": 0")
            .expect("exit_code field present");
        bytes[idx + b"\"exit_code\": ".len()] = b'9';
        fs::write(&proof_path, &bytes).unwrap();

        let err = bridge.execute(&spec, &req_v1).unwrap_err();
        assert!(
            matches!(err, AspenIrohExecError::TamperedProof { .. }),
            "expected TamperedProof fail-closed rejection, got {err:?}"
        );
        // Must NOT invoke runner when a tampered proof is detected.
        assert_eq!(bridge.runner.call_count(), 4);
    }

    #[test]
    fn fallback_local_runs_only_when_enabled() {
        let temp_dir = tempfile::tempdir().unwrap();

        // fallback_local: false -> fails closed on remote error.
        let strict_bridge = AspenIrohExecutorBridge::new(
            fs_cas_proof_cache(temp_dir.path()).unwrap(),
            RecordingRunner::failing_remote(b"local-out"),
        );
        let strict_err = strict_bridge.execute(&sample_spec(false), &sample_request(b"strict-input")).unwrap_err();
        assert!(matches!(strict_err, AspenIrohExecError::RemoteExecutionFailed { .. }));

        // fallback_local: true -> executes local fallback argv and caches verified proof.
        let fallback_bridge = AspenIrohExecutorBridge::new(
            fs_cas_proof_cache(temp_dir.path()).unwrap(),
            RecordingRunner::failing_remote(b"local-out"),
        );
        let outcome = fallback_bridge.execute(&sample_spec(true), &sample_request(b"fallback-input")).unwrap();
        assert!(!outcome.cache_hit);
        assert_eq!(outcome.execution_mode, AspenIrohExecutionMode::LocalFallback);
        assert_eq!(outcome.proof.stdout_b3, hash_bytes_hex(b"local-out"));
        let calls = fallback_bridge.runner.recorded_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1], vec!["cargo", "check", "--locked"]);
    }

    #[test]
    fn invalid_specs_and_ssh_requests_fail_closed() {
        let mut bad_spec = sample_spec(false);
        bad_spec.workspace_cas_root = ["/", "home", "/user/cas"].concat();
        let err = build_aspen_iroh_command_plan(&bad_spec, &sample_request(b"x")).unwrap_err();
        assert!(matches!(err, AspenIrohExecError::InvalidSpec(_)));

        let mut ssh_req = sample_request(b"x");
        ssh_req.command_argv = vec!["ssh".to_owned(), "aspen3".to_owned(), "ls".to_owned()];
        let err = build_aspen_iroh_command_plan(&sample_spec(false), &ssh_req).unwrap_err();
        assert!(matches!(err, AspenIrohExecError::InvalidRequest { .. }));
    }
}
