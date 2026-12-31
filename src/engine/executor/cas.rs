//! Shared BLAKE3 CAS action proof cache and Aspen-Iroh remote execution bridge
//! integration for [`super::Executor`].
//!
//! Consults [`lattice_core::cas_proof_cache::CasActionProofCache`] backed by
//! [`crate::execution_binding::FsCasProofStore`] before spawning local shell
//! subprocesses, and routes eligible shell nodes through
//! [`crate::execution_binding::AspenIrohExecutorBridge`] when an
//! [`crate::execution_binding::AspenIrohExecutorSpec`] is configured.
//!
//! All tamper conditions, spec violations, and strict-mode remote failures fail
//! closed without silent local fallback.

const SHELL_COMMAND_FLAG: &str = "-c";
const ENV_EXECUTABLE: &str = "env";
const CANCELLATION_POLL_MILLIS: u64 = 25;
const MINIMUM_TIMEOUT_SECS: u64 = 1;
const PROOF_INPUT_FIELD_COUNT: usize = 7;

const DOMAIN_SHELL_COMMAND: &[u8] = b"lattice.cas.shell.command.v1";
const DOMAIN_SHELL_CWD: &[u8] = b"lattice.cas.shell.cwd.v1";
const DOMAIN_SHELL_ENV: &[u8] = b"lattice.cas.shell.env.v1";
const DOMAIN_SHELL_ENV_REMOVE: &[u8] = b"lattice.cas.shell.env-remove.v1";
const DOMAIN_SHELL_STDIN: &[u8] = b"lattice.cas.shell.stdin.v1";
const DOMAIN_SHELL_DAG_INPUT: &[u8] = b"lattice.cas.shell.dag-input.v1";
const DOMAIN_SHELL_TIMEOUT: &[u8] = b"lattice.cas.shell.timeout.v1";
const DOMAIN_LOCAL_SHELL_TOOL: &[u8] = b"lattice.cas.local-shell-tool.v1";
const DOMAIN_ASPEN_IROH_TOOL: &[u8] = b"lattice.cas.aspen-iroh-shell-tool.v1";

type SharedFsProofCache =
    std::sync::Arc<lattice_core::cas_proof_cache::CasActionProofCache<crate::execution_binding::FsCasProofStore>>;

struct AspenIrohRuntimeBinding {
    spec: crate::execution_binding::AspenIrohExecutorSpec,
    runner: crate::execution_binding::SharedBoundedCommandRunner,
    default_cache: SharedFsProofCache,
}

/// Optional CAS proof cache and Aspen-Iroh remote execution configuration held by
/// [`super::Executor`].
#[derive(Default)]
pub(super) struct CasExecutionConfig {
    proof_cache: Option<SharedFsProofCache>,
    aspen_iroh: Option<AspenIrohRuntimeBinding>,
}

impl CasExecutionConfig {
    pub(super) const fn disabled() -> Self {
        Self {
            proof_cache: None,
            aspen_iroh: None,
        }
    }

    pub(super) fn set_proof_cache(
        &mut self,
        cache: lattice_core::cas_proof_cache::CasActionProofCache<crate::execution_binding::FsCasProofStore>,
    ) {
        self.proof_cache = Some(std::sync::Arc::new(cache));
    }

    pub(super) fn set_proof_dir(
        &mut self,
        cas_dir: impl Into<std::path::PathBuf>,
    ) -> Result<(), lattice_core::cas_proof_cache::CasProofError> {
        let cache = crate::execution_binding::fs_cas_proof_cache(cas_dir)?;
        self.set_proof_cache(cache);
        Ok(())
    }

    pub(super) fn set_proof_cache_from_env(&mut self) -> Result<(), lattice_core::cas_proof_cache::CasProofError> {
        let cache = crate::execution_binding::fs_cas_proof_cache_from_env()?;
        self.set_proof_cache(cache);
        Ok(())
    }

    pub(super) fn set_aspen_iroh(
        &mut self,
        spec: crate::execution_binding::AspenIrohExecutorSpec,
        runner: crate::execution_binding::SharedBoundedCommandRunner,
    ) -> Result<(), crate::execution_binding::AspenIrohExecError> {
        spec.validate()?;
        let default_cache =
            std::sync::Arc::new(crate::execution_binding::fs_cas_proof_cache(&spec.workspace_cas_root)?);
        self.aspen_iroh = Some(AspenIrohRuntimeBinding {
            spec,
            runner,
            default_cache,
        });
        Ok(())
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.proof_cache.is_some() || self.aspen_iroh.is_some()
    }
}

/// Inputs describing a resolved shell node about to execute.
pub(super) struct ShellCasContext<'a> {
    pub(super) node_id: crate::engine::workflow::NodeId,
    pub(super) node_label: &'a str,
    pub(super) command: &'a str,
    pub(super) cwd: Option<&'a str>,
    pub(super) environment: &'a std::collections::HashMap<String, String>,
    pub(super) env_remove: &'a [String],
    pub(super) timeout_secs: u64,
    pub(super) is_pipe_stdin: bool,
    pub(super) stdin_value: Option<&'a crate::engine::value::Value>,
    pub(super) input_hash: crate::engine::value::ContentHash,
    pub(super) shell_program: &'a str,
    pub(super) is_cache_disabled: bool,
    pub(super) has_secrets: bool,
    pub(super) is_construction_profile: bool,
    pub(super) is_exact_effect: bool,
}

/// Result of consulting CAS proof cache / Aspen-Iroh before spawning a local shell subprocess.
pub(super) enum PreShellCasOutcome {
    /// Satisfied by a verified CAS proof hit or remote Aspen-Iroh execution.
    Resolved {
        output: super::ShellOutputValues,
        is_cached: bool,
    },
    /// Local CAS proof miss: run local shell normally, then persist the verified proof.
    LocalMiss {
        cache: SharedFsProofCache,
        proof_input: lattice_core::cas_proof_cache::CasActionProofInput,
    },
    /// CAS / Aspen-Iroh is disabled or node is ineligible; run local shell without CAS.
    Bypass,
}

impl super::Executor {
    /// Configure a filesystem BLAKE3 CAS action proof cache on this executor.
    #[must_use]
    pub fn with_cas_proof_cache(
        mut self,
        cache: lattice_core::cas_proof_cache::CasActionProofCache<crate::execution_binding::FsCasProofStore>,
    ) -> Self {
        self.cas_execution.set_proof_cache(cache);
        self
    }

    /// Configure a filesystem BLAKE3 CAS action proof cache rooted at `cas_dir`.
    pub fn with_cas_proof_dir(
        mut self,
        cas_dir: impl Into<std::path::PathBuf>,
    ) -> Result<Self, lattice_core::cas_proof_cache::CasProofError> {
        self.cas_execution.set_proof_dir(cas_dir)?;
        Ok(self)
    }

    /// Configure a filesystem BLAKE3 CAS action proof cache from `LATTICE_CAS_DIR` (or
    /// `/var/lib/kiln2/cas`).
    pub fn with_cas_proof_cache_from_env(mut self) -> Result<Self, lattice_core::cas_proof_cache::CasProofError> {
        self.cas_execution.set_proof_cache_from_env()?;
        Ok(self)
    }

    /// Configure remote Aspen-Iroh execution using the live OS bounded command runner and
    /// filesystem CAS action proof cache.
    pub fn with_aspen_iroh_executor(
        self,
        spec: crate::execution_binding::AspenIrohExecutorSpec,
    ) -> Result<Self, crate::execution_binding::AspenIrohExecError> {
        self.with_aspen_iroh_executor_with_runner(spec, crate::execution_binding::SharedBoundedCommandRunner::process())
    }

    /// Configure remote Aspen-Iroh execution with an injected
    /// [`crate::execution_binding::BoundedCommandRunner`] adapter (used for deterministic
    /// testing and host embeddings).
    pub fn with_aspen_iroh_executor_with_runner(
        mut self,
        spec: crate::execution_binding::AspenIrohExecutorSpec,
        runner: crate::execution_binding::SharedBoundedCommandRunner,
    ) -> Result<Self, crate::execution_binding::AspenIrohExecError> {
        self.cas_execution.set_aspen_iroh(spec, runner)?;
        Ok(self)
    }

    pub(super) async fn try_resolve_shell_cas(&self, ctx: &ShellCasContext<'_>) -> Result<PreShellCasOutcome, String> {
        if !self.cas_execution.is_enabled() {
            return Ok(PreShellCasOutcome::Bypass);
        }
        if let Some(aspen) = self.cas_execution.aspen_iroh.as_ref() {
            return self.execute_shell_via_aspen_iroh(aspen, ctx).await;
        }
        let Some(cache) = self.cas_execution.proof_cache.as_ref() else {
            return Ok(PreShellCasOutcome::Bypass);
        };
        if ctx.is_cache_disabled || ctx.has_secrets || ctx.is_construction_profile || ctx.is_exact_effect {
            return Ok(PreShellCasOutcome::Bypass);
        }
        let proof_input = build_shell_proof_input(ctx, None)?;
        lookup_local_cas_proof(cache, proof_input)
    }

    async fn execute_shell_via_aspen_iroh(
        &self,
        aspen: &AspenIrohRuntimeBinding,
        ctx: &ShellCasContext<'_>,
    ) -> Result<PreShellCasOutcome, String> {
        if let Some(rejection) = check_aspen_iroh_eligibility(&aspen.spec, ctx)? {
            return Ok(rejection);
        }
        if self.cancellation_requested() {
            self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
            return Err("shell command cancelled".to_owned());
        }
        let proof_input = build_shell_proof_input(ctx, Some(&aspen.spec))?;
        let request = build_aspen_iroh_request(ctx, proof_input)?;
        let active_cache = self.cas_execution.proof_cache.as_ref().unwrap_or(&aspen.default_cache);
        let bridge_cache = lattice_core::cas_proof_cache::CasActionProofCache::new(
            active_cache.cas_dir().to_path_buf(),
            active_cache.store().clone(),
        );
        let spec = aspen.spec.clone();
        let runner = aspen.runner.clone();
        let is_cache_disabled = ctx.is_cache_disabled;
        let captured = self
            .run_blocking_shell_task(ctx.timeout_secs, move || {
                let bridge = crate::execution_binding::AspenIrohExecutorBridge::new(bridge_cache, runner);
                if is_cache_disabled {
                    bridge.execute_uncached_capturing_stdout(&spec, &request)
                } else {
                    bridge.execute_with_captured_stdout(&spec, &request)
                }
                .map_err(|error| error.to_string())
            })
            .await?;
        Ok(PreShellCasOutcome::Resolved {
            output: super::ShellOutputValues {
                stdout: String::from_utf8_lossy(&captured.stdout).into_owned(),
                stderr: String::new(),
                exit_code: captured.outcome.proof.exit_code,
            },
            is_cached: captured.outcome.cache_hit,
        })
    }

    async fn run_blocking_shell_task<T, F>(&self, timeout_secs: u64, task: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        let mut join = tokio::task::spawn_blocking(task);
        let has_timeout = timeout_secs > 0;
        let timeout_sleep = tokio::time::sleep(std::time::Duration::from_secs(timeout_secs.max(MINIMUM_TIMEOUT_SECS)));
        tokio::pin!(timeout_sleep);
        let mut cancel_poll = tokio::time::interval(std::time::Duration::from_millis(CANCELLATION_POLL_MILLIS));
        cancel_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                res = &mut join => {
                    break res.map_err(|_| super::PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())?;
                }
                () = &mut timeout_sleep, if has_timeout => {
                    join.abort();
                    return Err(format!("shell command timed out after {timeout_secs}s"));
                }
                _ = cancel_poll.tick() => {
                    if self.cancellation_requested() {
                        join.abort();
                        self.cancellation_observed.store(true, std::sync::atomic::Ordering::Release);
                        return Err("shell command cancelled".to_owned());
                    }
                }
            }
        }
    }
}

/// Persist verified stdout blob and BLAKE3 proof record to `FsCasProofStore` after a local miss.
pub(super) async fn persist_local_cas_proof(
    cache: SharedFsProofCache,
    proof_input: lattice_core::cas_proof_cache::CasActionProofInput,
    exit_code: i32,
    stdout_bytes: Vec<u8>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let _stdout_b3 = cache
            .store()
            .write_stdout_blob(&stdout_bytes)
            .map_err(|error| format!("CAS stdout blob persistence failed: {error}"))?;
        let _record = cache
            .put(&proof_input, exit_code, &stdout_bytes)
            .map_err(|error| format!("CAS action proof persistence failed: {error}"))?;
        Ok(())
    })
    .await
    .map_err(|_| super::PROCESS_TASK_FAILURE_DIAGNOSTIC.to_owned())?
}

fn check_aspen_iroh_eligibility(
    spec: &crate::execution_binding::AspenIrohExecutorSpec,
    ctx: &ShellCasContext<'_>,
) -> Result<Option<PreShellCasOutcome>, String> {
    let restriction = if ctx.is_construction_profile || ctx.is_exact_effect {
        Some("strict Aspen-Iroh mode cannot execute under local construction or exact effect binding")
    } else if ctx.has_secrets {
        Some("strict Aspen-Iroh mode refuses to dispatch secret-bearing shell nodes")
    } else if ctx.is_pipe_stdin && ctx.stdin_value.is_some() {
        Some("strict Aspen-Iroh mode does not admit piped stdin shell nodes")
    } else {
        None
    };
    let Some(reason) = restriction else {
        return Ok(None);
    };
    if spec.fallback_local {
        Ok(Some(PreShellCasOutcome::Bypass))
    } else {
        Err(reason.to_owned())
    }
}

fn lookup_local_cas_proof(
    cache: &SharedFsProofCache,
    proof_input: lattice_core::cas_proof_cache::CasActionProofInput,
) -> Result<PreShellCasOutcome, String> {
    match cache.lookup(&proof_input).map_err(|error| error.to_string())? {
        lattice_core::cas_proof_cache::CasProofLookup::Hit(proof) => {
            let stdout = match cache.store().read_verified_stdout_blob(&proof.stdout_b3) {
                Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                Ok(None) => String::new(),
                Err(error) => return Err(format!("tampered CAS stdout blob rejected fail-closed: {error}")),
            };
            Ok(PreShellCasOutcome::Resolved {
                output: super::ShellOutputValues {
                    stdout,
                    stderr: String::new(),
                    exit_code: proof.exit_code,
                },
                is_cached: true,
            })
        }
        lattice_core::cas_proof_cache::CasProofLookup::Tampered { reason } => {
            let input_b3 = proof_input.compute_input_b3().map_err(|error| error.to_string())?;
            let path = cache.proof_path(&input_b3).map_err(|error| error.to_string())?;
            Err(format!("tampered CAS action proof at `{}` rejected fail-closed: {reason}", path.display()))
        }
        lattice_core::cas_proof_cache::CasProofLookup::Miss => Ok(PreShellCasOutcome::LocalMiss {
            cache: std::sync::Arc::clone(cache),
            proof_input,
        }),
    }
}

fn build_shell_proof_input(
    ctx: &ShellCasContext<'_>,
    aspen_spec: Option<&crate::execution_binding::AspenIrohExecutorSpec>,
) -> Result<lattice_core::cas_proof_cache::CasActionProofInput, String> {
    let mut inputs_b3 = Vec::with_capacity(PROOF_INPUT_FIELD_COUNT);
    inputs_b3.push(hash_domain_parts(DOMAIN_SHELL_COMMAND, &[ctx.command.as_bytes()]));
    inputs_b3.push(hash_optional_bytes(DOMAIN_SHELL_CWD, ctx.cwd.map(str::as_bytes)));
    inputs_b3.push(hash_sorted_env(ctx.environment));
    inputs_b3.push(hash_sorted_env_remove(ctx.env_remove));
    inputs_b3.push(hash_stdin(ctx.is_pipe_stdin, ctx.stdin_value));
    inputs_b3.push(hash_domain_parts(DOMAIN_SHELL_DAG_INPUT, &[&ctx.input_hash.0]));
    inputs_b3.push(hash_domain_parts(DOMAIN_SHELL_TIMEOUT, &[&ctx.timeout_secs.to_le_bytes()]));

    let tool_binary_b3 = match aspen_spec {
        Some(spec) => {
            let plan_digest_hex = spec.plan_digest_hex().map_err(|error| error.to_string())?;
            hash_domain_parts(DOMAIN_ASPEN_IROH_TOOL, &[plan_digest_hex.as_bytes(), ctx.shell_program.as_bytes()])
        }
        None => hash_domain_parts(DOMAIN_LOCAL_SHELL_TOOL, &[ctx.shell_program.as_bytes()]),
    };

    Ok(lattice_core::cas_proof_cache::CasActionProofInput {
        inputs_b3,
        tool_binary_b3,
    })
}

fn build_aspen_iroh_request(
    ctx: &ShellCasContext<'_>,
    proof_input: lattice_core::cas_proof_cache::CasActionProofInput,
) -> Result<crate::execution_binding::AspenIrohActionRequest, String> {
    let action_id = sanitize_action_id(ctx.node_id, ctx.node_label);
    let command_argv = build_shell_command_argv(ctx.shell_program, ctx.command, ctx.environment);
    let request = crate::execution_binding::AspenIrohActionRequest {
        action_id,
        command_argv,
        proof_input,
    };
    request.validate().map_err(|error| error.to_string())?;
    Ok(request)
}

fn build_shell_command_argv(
    shell_program: &str,
    command: &str,
    environment: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    if environment.is_empty() {
        return vec![
            shell_program.to_owned(),
            SHELL_COMMAND_FLAG.to_owned(),
            command.to_owned(),
        ];
    }
    let sorted_env: std::collections::BTreeMap<&str, &str> =
        environment.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
    let capacity = sorted_env.len().saturating_add(4);
    let mut argv = Vec::with_capacity(capacity);
    argv.push(ENV_EXECUTABLE.to_owned());
    for (key, value) in sorted_env {
        argv.push(format!("{key}={value}"));
    }
    argv.push(shell_program.to_owned());
    argv.push(SHELL_COMMAND_FLAG.to_owned());
    argv.push(command.to_owned());
    argv
}

fn sanitize_action_id(node_id: crate::engine::workflow::NodeId, label: &str) -> String {
    let prefix = format!("node-{}", node_id.0);
    let max_len = crate::execution_binding::aspen_iroh_exec::MAX_ACTION_ID_BYTES;
    let mut id = String::with_capacity(prefix.len().saturating_add(label.len()).min(max_len));
    id.push_str(&prefix);
    let mut has_label_chars = false;
    let mut last_was_dot = false;
    for byte in label.bytes() {
        if id.len() >= max_len {
            break;
        }
        let mapped = if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            last_was_dot = false;
            Some(byte as char)
        } else if byte == b'.' && !last_was_dot {
            last_was_dot = true;
            Some('.')
        } else {
            last_was_dot = false;
            Some('-')
        };
        if let Some(ch) = mapped {
            if !has_label_chars {
                if id.len().saturating_add(2) > max_len {
                    break;
                }
                id.push('-');
                has_label_chars = true;
            }
            id.push(ch);
        }
    }
    id
}

fn hash_domain_parts(domain: &[u8], parts: &[&[u8]]) -> String {
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", domain);
    for part in parts {
        update_framed(&mut hasher, b"part", part);
    }
    hasher.finalize().to_hex().to_string()
}

fn hash_optional_bytes(domain: &[u8], value: Option<&[u8]>) -> String {
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", domain);
    match value {
        Some(bytes) => {
            update_framed(&mut hasher, b"present", &[1]);
            update_framed(&mut hasher, b"value", bytes);
        }
        None => update_framed(&mut hasher, b"present", &[0]),
    }
    hasher.finalize().to_hex().to_string()
}

fn hash_sorted_env(environment: &std::collections::HashMap<String, String>) -> String {
    let sorted: std::collections::BTreeMap<&str, &str> =
        environment.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", DOMAIN_SHELL_ENV);
    let count = u64::try_from(sorted.len()).unwrap_or(u64::MAX);
    update_framed(&mut hasher, b"count", &count.to_le_bytes());
    for (key, value) in sorted {
        update_framed(&mut hasher, b"key", key.as_bytes());
        update_framed(&mut hasher, b"value", value.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn hash_sorted_env_remove(env_remove: &[String]) -> String {
    let mut sorted: Vec<&str> = env_remove.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", DOMAIN_SHELL_ENV_REMOVE);
    let count = u64::try_from(sorted.len()).unwrap_or(u64::MAX);
    update_framed(&mut hasher, b"count", &count.to_le_bytes());
    for key in sorted {
        update_framed(&mut hasher, b"key", key.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn hash_stdin(is_pipe_stdin: bool, stdin_value: Option<&crate::engine::value::Value>) -> String {
    let mut hasher = blake3::Hasher::new();
    update_framed(&mut hasher, b"domain", DOMAIN_SHELL_STDIN);
    update_framed(&mut hasher, b"pipe", &[u8::from(is_pipe_stdin)]);
    if is_pipe_stdin {
        match stdin_value {
            Some(value) => {
                update_framed(&mut hasher, b"present", &[1]);
                let rendered = value.as_display_string();
                update_framed(&mut hasher, b"bytes", rendered.as_bytes());
            }
            None => update_framed(&mut hasher, b"present", &[0]),
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn update_framed(hasher: &mut blake3::Hasher, label: &[u8], value: &[u8]) {
    let label_len = u64::try_from(label.len()).unwrap_or(u64::MAX);
    hasher.update(&label_len.to_le_bytes());
    hasher.update(label);
    let value_len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&value_len.to_le_bytes());
    hasher.update(value);
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    use crate::engine::executor::Executor;
    use crate::engine::executor::NodeStatus;
    use crate::engine::executor::StepResult;
    use crate::engine::value::ValueData;
    use crate::engine::workflow::NodeConfig;
    use crate::engine::workflow::NodeId;
    use crate::engine::workflow::Workflow;
    use crate::execution_binding::AspenIrohExecutorSpec;
    use crate::execution_binding::BoundedCommandOutput;
    use crate::execution_binding::BoundedCommandRunner;
    use crate::execution_binding::SharedBoundedCommandRunner;

    #[derive(Debug)]
    struct ScriptedRunner {
        calls: Mutex<Vec<Vec<String>>>,
        fail_remote: bool,
        stdout: Vec<u8>,
    }

    impl ScriptedRunner {
        fn ok(stdout: &[u8]) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail_remote: false,
                stdout: stdout.to_vec(),
            })
        }

        fn failing_remote(stdout: &[u8]) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail_remote: true,
                stdout: stdout.to_vec(),
            })
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl BoundedCommandRunner for ScriptedRunner {
        fn run(&self, argv: &[String]) -> Result<BoundedCommandOutput, String> {
            self.calls.lock().unwrap().push(argv.to_vec());
            if self.fail_remote && matches!(argv.first().map(String::as_str), Some("molten" | "kiln2")) {
                return Err("simulated aspen-iroh peer unreachable".to_owned());
            }
            Ok(BoundedCommandOutput {
                exit_code: 0,
                stdout: self.stdout.clone(),
            })
        }
    }

    fn single_shell_workflow(label: &str, command: &str, env: HashMap<String, String>) -> (Workflow, NodeId) {
        let mut wf = Workflow::new("cas-test", crate::engine::workflow::WorkflowTimestamp::epoch());
        let node = wf.add_shell_node(label, command);
        if !env.is_empty() {
            wf.configs.insert(node.0, NodeConfig::Shell {
                command: command.to_owned(),
                cwd: None,
                env,
                timeout_secs: 30,
                pipe_stdin: false,
            });
        }
        (wf, node)
    }

    fn two_node_piped_workflow(
        producer_cmd: &str,
        consumer_cmd: &str,
        consumer_env: HashMap<String, String>,
    ) -> (Workflow, NodeId, NodeId) {
        let mut wf = Workflow::new("cas-pipeline", crate::engine::workflow::WorkflowTimestamp::epoch());
        let producer = wf.add_shell_node("producer", producer_cmd);
        let consumer = wf.add_shell_node("consumer", consumer_cmd);
        wf.configs.insert(consumer.0, NodeConfig::Shell {
            command: consumer_cmd.to_owned(),
            cwd: None,
            env: consumer_env,
            timeout_secs: 30,
            pipe_stdin: true,
        });
        let producer_stdout = wf.graph.node(producer).unwrap().output_ports[0].id;
        let consumer_stdin = wf.graph.node(consumer).unwrap().input_ports[0].id;
        wf.graph.add_edge(producer_stdout, consumer_stdin).unwrap();
        (wf, producer, consumer)
    }

    fn step_stdout(workflow: &Workflow, step: &StepResult) -> (String, bool) {
        let node = workflow.graph.node(step.node_id).unwrap();
        let stdout_port = node.output_ports[0].id;
        match &step.status {
            NodeStatus::Completed { outputs, cached } => match &outputs.get(&stdout_port).unwrap().data {
                ValueData::String(text) => (text.clone(), *cached),
                other => panic!("expected string stdout, got {other:?}"),
            },
            other => panic!("expected completed step, got {other:?}"),
        }
    }

    fn list_files_with_prefix(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(prefix)))
            .collect();
        found.sort();
        found
    }

    fn list_sharded_proof_files(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            let shard_path = entry.path();
            if !shard_path.is_dir() {
                continue;
            }
            let Some(shard_name) = shard_path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if shard_name.len() != 2 || !shard_name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                continue;
            }
            for proof_entry in fs::read_dir(&shard_path).unwrap().filter_map(Result::ok) {
                let proof_path = proof_entry.path();
                if proof_path.is_file()
                    && proof_path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with(".json"))
                {
                    found.push(proof_path);
                }
            }
        }
        found.sort();
        found
    }

    fn sample_aspen_spec(cas_dir: &Path, fallback_local: bool) -> AspenIrohExecutorSpec {
        AspenIrohExecutorSpec {
            target_host: "aspen3".to_owned(),
            iroh_peer: Some("a".repeat(64)),
            compute_view: "rust-build".to_owned(),
            ram_mib: 8192,
            ttl_secs: 600,
            workspace_cas_root: cas_dir.display().to_string(),
            fallback_local,
        }
    }

    #[tokio::test]
    async fn cas_proof_cache_first_run_persists_and_second_run_hits_with_zero_subprocesses() {
        let cas_dir = tempfile::tempdir().unwrap();
        let marker_dir = tempfile::tempdir().unwrap();
        let producer_ticks = marker_dir.path().join("producer.ticks");
        let consumer_ticks = marker_dir.path().join("consumer.ticks");

        let producer_cmd = format!("echo tick >> '{}' && printf 'wave23-payload'", producer_ticks.display());
        let consumer_cmd =
            format!("echo tick >> '{}' && inp=$(cat) && printf 'got:%s' \"$inp\"", consumer_ticks.display());
        let (wf, producer_id, consumer_id) = two_node_piped_workflow(&producer_cmd, &consumer_cmd, HashMap::new());

        // Run 1: cold CAS -> executes both nodes and persists BLAKE3 proofs + stdout blobs.
        let run1_spawns = Arc::new(AtomicUsize::new(0));
        let run1_spawns_hook = Arc::clone(&run1_spawns);
        let mut exec1 = Executor::new().with_cas_proof_dir(cas_dir.path()).unwrap().with_pre_spawn_shell_hook(
            Arc::new(move |_, _| {
                run1_spawns_hook.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }),
        );
        let (_, steps1) = exec1.run(&wf, &HashMap::new()).await;
        assert_eq!(steps1.len(), 2);
        let (prod_out1, prod_cached1) = step_stdout(&wf, steps1.iter().find(|s| s.node_id == producer_id).unwrap());
        let (cons_out1, cons_cached1) = step_stdout(&wf, steps1.iter().find(|s| s.node_id == consumer_id).unwrap());
        assert_eq!(prod_out1, "wave23-payload");
        assert!(!prod_cached1);
        assert_eq!(cons_out1, "got:wave23-payload");
        assert!(!cons_cached1);
        assert_eq!(run1_spawns.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read_to_string(&producer_ticks).unwrap().lines().count(), 1);
        assert_eq!(fs::read_to_string(&consumer_ticks).unwrap().lines().count(), 1);
        assert_eq!(list_sharded_proof_files(cas_dir.path()).len(), 2);
        assert!(list_files_with_prefix(cas_dir.path(), "lattice-proof-").is_empty());
        assert_eq!(list_files_with_prefix(cas_dir.path(), "lattice-stdout-").len(), 2);

        // Run 2: brand-new Executor, empty in-memory cache -> hits FsCasProofStore with 0 subprocesses.
        let run2_spawns = Arc::new(AtomicUsize::new(0));
        let run2_spawns_hook = Arc::clone(&run2_spawns);
        let mut exec2 = Executor::new().with_cas_proof_dir(cas_dir.path()).unwrap().with_pre_spawn_shell_hook(
            Arc::new(move |_, _| {
                run2_spawns_hook.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }),
        );
        let started = Instant::now();
        let (_, steps2) = exec2.run(&wf, &HashMap::new()).await;
        let elapsed = started.elapsed();
        let (prod_out2, prod_cached2) = step_stdout(&wf, steps2.iter().find(|s| s.node_id == producer_id).unwrap());
        let (cons_out2, cons_cached2) = step_stdout(&wf, steps2.iter().find(|s| s.node_id == consumer_id).unwrap());
        assert_eq!(prod_out2, "wave23-payload");
        assert!(prod_cached2);
        assert_eq!(cons_out2, "got:wave23-payload");
        assert!(cons_cached2);
        assert_eq!(run2_spawns.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read_to_string(&producer_ticks).unwrap().lines().count(), 1);
        assert_eq!(fs::read_to_string(&consumer_ticks).unwrap().lines().count(), 1);
        assert!(elapsed.as_millis() < 100, "2-node CAS proof hit should be sub-millisecond/fast, took {elapsed:?}");
    }

    #[tokio::test]
    async fn cas_proof_cache_mutated_command_env_and_input_invalidate_and_reexecute() {
        let cas_dir = tempfile::tempdir().unwrap();

        let make_exec = |counter: &Arc<AtomicUsize>| {
            let hook_counter = Arc::clone(counter);
            Executor::new().with_cas_proof_dir(cas_dir.path()).unwrap().with_pre_spawn_shell_hook(Arc::new(
                move |_, _| {
                    hook_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                },
            ))
        };

        let base_cmd = "inp=$(cat) && printf '%s:%s' \"$GREETING\" \"$inp\"";

        // 1. Baseline run.
        let spawns = Arc::new(AtomicUsize::new(0));
        let (wf1, _, cons1) = two_node_piped_workflow(
            "printf 'in-1'",
            base_cmd,
            HashMap::from([("GREETING".to_owned(), "alpha".to_owned())]),
        );
        let (_, steps) = make_exec(&spawns).run(&wf1, &HashMap::new()).await;
        assert_eq!(
            step_stdout(&wf1, steps.iter().find(|s| s.node_id == cons1).unwrap()),
            ("alpha:in-1".to_owned(), false)
        );
        assert_eq!(spawns.load(Ordering::SeqCst), 2);

        // 2. Mutated env -> consumer misses CAS and re-executes (producer still hits!).
        let spawns2 = Arc::new(AtomicUsize::new(0));
        let (wf2, _, cons2) = two_node_piped_workflow(
            "printf 'in-1'",
            base_cmd,
            HashMap::from([("GREETING".to_owned(), "beta".to_owned())]),
        );
        let (_, steps) = make_exec(&spawns2).run(&wf2, &HashMap::new()).await;
        assert_eq!(
            step_stdout(&wf2, steps.iter().find(|s| s.node_id == cons2).unwrap()),
            ("beta:in-1".to_owned(), false)
        );
        assert_eq!(spawns2.load(Ordering::SeqCst), 1);

        // 3. Mutated command -> consumer misses CAS and re-executes.
        let spawns3 = Arc::new(AtomicUsize::new(0));
        let (wf3, _, cons3) = two_node_piped_workflow(
            "printf 'in-1'",
            "inp=$(cat) && printf 'v2:%s:%s' \"$GREETING\" \"$inp\"",
            HashMap::from([("GREETING".to_owned(), "beta".to_owned())]),
        );
        let (_, steps) = make_exec(&spawns3).run(&wf3, &HashMap::new()).await;
        assert_eq!(
            step_stdout(&wf3, steps.iter().find(|s| s.node_id == cons3).unwrap()),
            ("v2:beta:in-1".to_owned(), false)
        );
        assert_eq!(spawns3.load(Ordering::SeqCst), 1);

        // 4. Mutated upstream input -> both producer and consumer miss CAS and re-execute.
        let spawns4 = Arc::new(AtomicUsize::new(0));
        let (wf4, _, cons4) = two_node_piped_workflow(
            "printf 'in-2'",
            "inp=$(cat) && printf 'v2:%s:%s' \"$GREETING\" \"$inp\"",
            HashMap::from([("GREETING".to_owned(), "beta".to_owned())]),
        );
        let (_, steps) = make_exec(&spawns4).run(&wf4, &HashMap::new()).await;
        assert_eq!(
            step_stdout(&wf4, steps.iter().find(|s| s.node_id == cons4).unwrap()),
            ("v2:beta:in-2".to_owned(), false)
        );
        assert_eq!(spawns4.load(Ordering::SeqCst), 2);

        // 5. Repeat of wf4 -> 100% CAS hit, 0 subprocesses.
        let spawns5 = Arc::new(AtomicUsize::new(0));
        let (_, steps) = make_exec(&spawns5).run(&wf4, &HashMap::new()).await;
        assert_eq!(
            step_stdout(&wf4, steps.iter().find(|s| s.node_id == cons4).unwrap()),
            ("v2:beta:in-2".to_owned(), true)
        );
        assert_eq!(spawns5.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cas_proof_cache_tampered_proof_and_tampered_stdout_blob_fail_closed() {
        let cas_dir = tempfile::tempdir().unwrap();
        let (wf, node_id) = single_shell_workflow("build", "printf 'trusted-output'", HashMap::new());

        // Populate verified proof + stdout blob.
        let (_, steps1) = Executor::new().with_cas_proof_dir(cas_dir.path()).unwrap().run(&wf, &HashMap::new()).await;
        assert_eq!(step_stdout(&wf, &steps1[0]), ("trusted-output".to_owned(), false));

        let proof_paths = list_sharded_proof_files(cas_dir.path());
        assert_eq!(proof_paths.len(), 1);
        let original_proof = fs::read(&proof_paths[0]).unwrap();

        // Tamper A: flip 1 byte in persisted sharded proof JSON -> must fail closed with 0 subprocesses.
        let mut tampered_proof = original_proof.clone();
        let needle = br#"\"exit_code\": 0"#;
        let idx = tampered_proof.windows(needle.len()).position(|window| window == needle).expect("exit_code present");
        tampered_proof[idx + needle.len() - 1] = b'9';
        fs::write(&proof_paths[0], &tampered_proof).unwrap();

        let spawns_tampered_proof = Arc::new(AtomicUsize::new(0));
        let hook_a = Arc::clone(&spawns_tampered_proof);
        let (_, steps_tampered) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_pre_spawn_shell_hook(Arc::new(move |_, _| {
                hook_a.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }))
            .run(&wf, &HashMap::new())
            .await;
        assert_eq!(steps_tampered[0].node_id, node_id);
        match &steps_tampered[0].status {
            NodeStatus::Failed { error } => {
                assert!(error.contains("tampered CAS action proof"), "unexpected error: {error}");
            }
            other => panic!("expected fail-closed failure on tampered proof, got {other:?}"),
        }
        assert_eq!(spawns_tampered_proof.load(Ordering::SeqCst), 0);

        // Restore valid proof, then Tamper B: corrupt 1 byte in persisted stdout blob.
        fs::write(&proof_paths[0], &original_proof).unwrap();
        let blob_paths = list_files_with_prefix(cas_dir.path(), "lattice-stdout-");
        assert_eq!(blob_paths.len(), 1);
        fs::write(&blob_paths[0], b"corrupted-out!").unwrap();

        let spawns_tampered_blob = Arc::new(AtomicUsize::new(0));
        let hook_b = Arc::clone(&spawns_tampered_blob);
        let (_, steps_blob_err) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_pre_spawn_shell_hook(Arc::new(move |_, _| {
                hook_b.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }))
            .run(&wf, &HashMap::new())
            .await;
        match &steps_blob_err[0].status {
            NodeStatus::Failed { error } => {
                assert!(error.contains("tampered CAS stdout blob"), "unexpected error: {error}");
            }
            other => panic!("expected fail-closed failure on tampered stdout blob, got {other:?}"),
        }
        assert_eq!(spawns_tampered_blob.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn aspen_iroh_executor_remote_dispatch_cas_hit_and_tamper_fail_closed() {
        let cas_dir = tempfile::tempdir().unwrap();
        let spec = sample_aspen_spec(cas_dir.path(), false);
        let (wf, _) = single_shell_workflow("remote-check", "cargo check --locked", HashMap::new());

        // Run 1: cold CAS -> dispatches molten compute reserve + kiln2 iroh-rpc (2 calls, zero SSH).
        let runner1 = ScriptedRunner::ok(b"remote-ok");
        let (_, steps1) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(spec.clone(), SharedBoundedCommandRunner::new(runner1.clone()))
            .unwrap()
            .run(&wf, &HashMap::new())
            .await;
        assert_eq!(step_stdout(&wf, &steps1[0]), ("remote-ok".to_owned(), false));
        let calls1 = runner1.calls();
        assert_eq!(calls1.len(), 2);
        assert_eq!(calls1[0][0..3], ["molten", "compute", "reserve"]);
        assert_eq!(calls1[1][0..4], ["kiln2", "iroh-rpc", "--action", "compute-exec"]);

        // Run 2: brand-new Executor -> hits verified FsCasProofStore with 0 runner calls.
        let runner2 = ScriptedRunner::ok(b"should-not-run");
        let (_, steps2) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(spec.clone(), SharedBoundedCommandRunner::new(runner2.clone()))
            .unwrap()
            .run(&wf, &HashMap::new())
            .await;
        assert_eq!(step_stdout(&wf, &steps2[0]), ("remote-ok".to_owned(), true));
        assert_eq!(runner2.calls().len(), 0);

        // Tamper proof on disk -> fails closed with 0 runner calls.
        let proof_path = list_sharded_proof_files(cas_dir.path()).pop().unwrap();
        let mut raw = fs::read(&proof_path).unwrap();
        let needle = br#"\"exit_code\": 0"#;
        let idx = raw.windows(needle.len()).position(|window| window == needle).unwrap();
        raw[idx + needle.len() - 1] = b'7';
        fs::write(&proof_path, &raw).unwrap();

        let runner3 = ScriptedRunner::ok(b"should-not-run");
        let (_, steps3) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(spec, SharedBoundedCommandRunner::new(runner3.clone()))
            .unwrap()
            .run(&wf, &HashMap::new())
            .await;
        match &steps3[0].status {
            NodeStatus::Failed { error } => {
                assert!(error.contains("tampered CAS action proof"), "unexpected error: {error}");
            }
            other => panic!("expected fail-closed tampered error, got {other:?}"),
        }
        assert_eq!(runner3.calls().len(), 0);
    }

    #[tokio::test]
    async fn aspen_iroh_strict_mode_failure_never_silently_falls_back() {
        let cas_dir = tempfile::tempdir().unwrap();
        let marker_dir = tempfile::tempdir().unwrap();
        let marker = marker_dir.path().join("must-not-exist");
        let cmd = format!("touch '{}' && printf 'ran-locally'", marker.display());
        let (wf, _) = single_shell_workflow("strict-remote", &cmd, HashMap::new());

        // Strict mode (`fallback_local: false`): remote error MUST fail closed without local fallback.
        let strict_spec = sample_aspen_spec(cas_dir.path(), false);
        let runner = ScriptedRunner::failing_remote(b"local-fallback-out");
        let local_spawns = Arc::new(AtomicUsize::new(0));
        let hook = Arc::clone(&local_spawns);
        let (_, steps) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(strict_spec.clone(), SharedBoundedCommandRunner::new(runner.clone()))
            .unwrap()
            .with_pre_spawn_shell_hook(Arc::new(move |_, _| {
                hook.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }))
            .run(&wf, &HashMap::new())
            .await;
        match &steps[0].status {
            NodeStatus::Failed { error } => {
                assert!(error.contains("remote Aspen-Iroh execution failed"), "unexpected error: {error}");
            }
            other => panic!("expected fail-closed remote failure, got {other:?}"),
        }
        assert_eq!(runner.calls().len(), 1, "only molten compute reserve should have been attempted");
        assert_eq!(local_spawns.load(Ordering::SeqCst), 0, "local shell runner must never execute in strict mode");
        assert!(!marker.exists(), "local side-effect command must never run on strict remote failure");
        assert!(list_sharded_proof_files(cas_dir.path()).is_empty());
        assert!(list_files_with_prefix(cas_dir.path(), "lattice-proof-").is_empty());

        // Strict mode also refuses piped-stdin nodes without silent local fallback.
        let (piped_wf, _, consumer_id) = two_node_piped_workflow("printf 'in'", "cat", HashMap::new());
        let ok_runner = ScriptedRunner::ok(b"remote-in");
        let (_, piped_steps) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(strict_spec, SharedBoundedCommandRunner::new(ok_runner))
            .unwrap()
            .run(&piped_wf, &HashMap::new())
            .await;
        let consumer_step = piped_steps.iter().find(|s| s.node_id == consumer_id).unwrap();
        assert!(
            matches!(&consumer_step.status, NodeStatus::Failed { error } if error.contains("piped stdin")),
            "expected strict piped-stdin rejection, got {:?}",
            consumer_step.status
        );

        // Explicit `fallback_local: true`: remote failure runs local fallback argv and caches proof.
        let fallback_cas = tempfile::tempdir().unwrap();
        let fallback_spec = sample_aspen_spec(fallback_cas.path(), true);
        let fallback_runner = ScriptedRunner::failing_remote(b"fallback-ok");
        let (_, fb_steps) = Executor::new()
            .with_cas_proof_dir(fallback_cas.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(
                fallback_spec.clone(),
                SharedBoundedCommandRunner::new(fallback_runner.clone()),
            )
            .unwrap()
            .run(&wf, &HashMap::new())
            .await;
        assert_eq!(step_stdout(&wf, &fb_steps[0]), ("fallback-ok".to_owned(), false));
        assert_eq!(fallback_runner.calls().len(), 2, "reserve + local fallback argv");

        let hit_runner = ScriptedRunner::failing_remote(b"should-not-run");
        let (_, hit_steps) = Executor::new()
            .with_cas_proof_dir(fallback_cas.path())
            .unwrap()
            .with_aspen_iroh_executor_with_runner(fallback_spec, SharedBoundedCommandRunner::new(hit_runner.clone()))
            .unwrap()
            .run(&wf, &HashMap::new())
            .await;
        assert_eq!(step_stdout(&wf, &hit_steps[0]), ("fallback-ok".to_owned(), true));
        assert_eq!(hit_runner.calls().len(), 0);
    }

    #[tokio::test]
    async fn cas_proof_cache_integrates_with_authorized_product_run() {
        let cas_dir = tempfile::tempdir().unwrap();
        let store_dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::new(store_dir.path().join("lattice.redb")).unwrap();
        let (wf, _) = single_shell_workflow("auth-step", "printf 'authorized-cas'", HashMap::new());
        let provider = crate::headless::local_authority::LocalExactWorkflowAuthorityProvider::for_workflow(
            &wf,
            crate::engine::executor::RunId(1),
        )
        .unwrap();
        let context1 = crate::engine::effect::execution::RunContextProvider::load(
            &provider,
            crate::engine::executor::RunId(1),
            Some(store.clone()),
        )
        .unwrap();

        let (_, steps1) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .run_authorized(&wf, &HashMap::new(), &context1)
            .await;
        assert_eq!(step_stdout(&wf, &steps1[0]), ("authorized-cas".to_owned(), false));

        let context2 = crate::engine::effect::execution::RunContextProvider::load(
            &provider,
            crate::engine::executor::RunId(1),
            Some(store),
        )
        .unwrap();
        let spawns = Arc::new(AtomicUsize::new(0));
        let hook = Arc::clone(&spawns);
        let (_, steps2) = Executor::new()
            .with_cas_proof_dir(cas_dir.path())
            .unwrap()
            .with_pre_spawn_shell_hook(Arc::new(move |_, _| {
                hook.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }))
            .run_authorized(&wf, &HashMap::new(), &context2)
            .await;
        assert_eq!(step_stdout(&wf, &steps2[0]), ("authorized-cas".to_owned(), true));
        assert_eq!(spawns.load(Ordering::SeqCst), 0);
    }
}
