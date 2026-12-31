use std::collections::HashMap;

use super::LocalProcessConfig;
use super::SHELL_ARGUMENT_COUNT;
use super::SHELL_COMMAND_FLAG;
use super::UNKNOWN_EXIT_CODE;
use super::mapping::ShellOutputValues;
use crate::credentials;
use crate::credentials::NodeCredentialRefs;

/// Runtime cwd/env overrides returned by an optional [`PreSpawnShellHook`].
#[derive(Debug, Clone)]
pub struct ShellSpawnContext {
    pub cwd: Option<String>,
    pub env: HashMap<String, String>,
}

pub(super) fn merged_shell_env(
    base: &HashMap<String, String>,
    secret_env: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = base.clone();
    for (key, value) in secret_env {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

pub(super) fn redact_shell_outputs(outputs: ShellOutputValues, secret_values: &[String]) -> ShellOutputValues {
    ShellOutputValues {
        stdout: credentials::redact_text(&outputs.stdout, secret_values),
        stderr: credentials::redact_text(&outputs.stderr, secret_values),
        exit_code: outputs.exit_code,
    }
}

pub(super) struct ShellExecutionInput<'a> {
    pub(super) command: &'a str,
    pub(super) cwd: &'a Option<String>,
    pub(super) environment: &'a HashMap<String, String>,
    pub(super) env_remove: &'a [String],
    pub(super) timeout_secs: u64,
    pub(super) should_pipe_stdin: bool,
    pub(super) stdin_value: Option<&'a crate::engine::value::Value>,
}

pub(super) fn shell_process_recipe(
    input: &ShellExecutionInput<'_>,
    config: &LocalProcessConfig,
    construction: Option<&crate::engine::workflow::ConstructionRuntimeBinding>,
    references: Option<&NodeCredentialRefs>,
    provider: std::sync::Arc<dyn crate::credentials::CredentialProvider>,
) -> Result<crate::engine::effect::runtime::credential::ProcessRecipe, String> {
    let mut request = shell_process_request(input, config, construction);
    if construction.is_some() {
        if !input.environment.is_empty() {
            return Err("construction shell does not admit configurable environment".to_owned());
        }
        let path = option_env!("LATTICE_CONSTRUCTION_PATH_DEFAULT")
            .filter(|path| path.starts_with("/nix/store/") && path.ends_with("/bin"))
            .ok_or("construction tool PATH is not selected as a Nix-store bin directory")?;
        request.env.insert("PATH".to_owned(), path.to_owned());
        crate::engine::effect::runtime::credential::ProcessRecipe::new_clear_environment(request, references, provider)
    } else if !input.env_remove.is_empty() {
        crate::engine::effect::runtime::credential::ProcessRecipe::new_with_env_remove(
            request,
            input.env_remove.to_vec(),
            references,
            provider,
        )
    } else {
        crate::engine::effect::runtime::credential::ProcessRecipe::new(request, references, provider)
    }
}

/// Execute a shell command through the shared blocking bounded-process shell.
// r[impl lattice.workflow_execution.bounded_process_compatibility]
fn shell_process_request(
    input: &ShellExecutionInput<'_>,
    config: &LocalProcessConfig,
    construction: Option<&crate::engine::workflow::ConstructionRuntimeBinding>,
) -> crate::agent_node::ProcessRequest {
    let stdin = if input.should_pipe_stdin {
        input
            .stdin_value
            .map(crate::engine::value::Value::as_display_string)
            .unwrap_or_default()
            .into_bytes()
    } else {
        Vec::new()
    };
    let request = crate::agent_node::ProcessRequest {
        program: construction.map_or_else(|| config.shell_program.clone(), |binding| binding.shell_path.clone()),
        args: vec![SHELL_COMMAND_FLAG.to_owned(), input.command.to_owned()],
        cwd: input.cwd.clone(),
        env: input.environment.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
        stdin,
        timeout_secs: input.timeout_secs,
        output_limit_bytes: config.limits.stdout_max_bytes.max(config.limits.stderr_max_bytes),
    };
    debug_assert_eq!(request.args.len(), SHELL_ARGUMENT_COUNT);
    debug_assert_eq!(
        request.program,
        construction.map_or(config.shell_program.as_str(), |binding| binding.shell_path.as_str())
    );
    request
}

pub(super) fn shell_output_values(output: crate::agent_node::ProcessOutput) -> ShellOutputValues {
    ShellOutputValues {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        exit_code: output.status_code.unwrap_or(UNKNOWN_EXIT_CODE),
    }
}

pub(super) async fn execute_shell(
    input: ShellExecutionInput<'_>,
    config: &LocalProcessConfig,
    cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<crate::agent_node::ProcessOutput, crate::agent_node::ProcessError> {
    let request =
        crate::agent_node::runtime::host::ExecutionProcessRequest(shell_process_request(&input, config, None));
    let env_remove = input.env_remove.to_vec();
    let runtime_config = config.clone();
    let output = tokio::task::spawn_blocking(move || {
        if env_remove.is_empty() {
            let runner = crate::agent_node::ProductionProcessRunner::new(runtime_config);
            runner.run_with_cancellation(&request.0, &cancellation)
        } else {
            crate::process::shell::run_bounded_except_environment(
                &request.0,
                &env_remove,
                &runtime_config,
                Some(&cancellation),
            )
        }
    })
    .await
    .map_err(|_| crate::agent_node::ProcessError::Execution {
        phase: crate::agent_node::ProcessFailurePhase::Execution,
        termination: crate::agent_node::ProcessTermination::Unknown,
    })??;

    Ok(output)
}
