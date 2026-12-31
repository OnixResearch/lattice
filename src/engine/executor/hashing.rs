use std::collections::BTreeMap;
use std::collections::HashMap;

use super::mapping::resolve_config_string;
use crate::agent_node;
use crate::credentials::NodeCredentialRefs;
use crate::engine::value::ContentHash;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::PortId;
use crate::expressions;
use crate::expressions::ExpressionContext;
use crate::file_node::FileOperationKind;
use crate::http;

const HASH_TAG_NODE_EXECUTION: &[u8] = b"node-execution:v1";
const HASH_TAG_NODE_ID: &[u8] = b"node-id";
const HASH_TAG_SHELL_CONFIG: &[u8] = b"shell-config";
const HASH_TAG_HTTP_CONFIG: &[u8] = b"http-config";
const HASH_TAG_FILE_CONFIG: &[u8] = b"file-config";
const HASH_TAG_IMAGE_INPUT_CONFIG: &[u8] = b"image-input-config";
const HASH_TAG_AGENT_CONFIG: &[u8] = b"agent-config";
const HASH_TAG_OPERATION_CONFIG: &[u8] = b"operation-config";
const HASH_TAG_OPERATION_PACK_CONFIG: &[u8] = b"operation-pack-config";
const HASH_TAG_OPERATION_PACK_PATH: &[u8] = b"operation-pack-path";
const HASH_TAG_OPERATION_PACK_LOCK_PATH: &[u8] = b"operation-pack-lock-path";
const HASH_TAG_OPERATION_PACK_INSTANCES_PATH: &[u8] = b"operation-pack-instances-path";
const HASH_TAG_OPERATION_PACK_INSTANCE_ID: &[u8] = b"operation-pack-instance-id";
const HASH_TAG_OPERATION_PACK_METHOD: &[u8] = b"operation-pack-method";
const HASH_TAG_OPERATION_PACK_ARGUMENTS: &[u8] = b"operation-pack-arguments";
const HASH_TAG_OPERATION_PACK_INPUT_BINDINGS: &[u8] = b"operation-pack-input-bindings";
const HASH_TAG_OPERATION_PACK_BINDING_ARG: &[u8] = b"operation-pack-binding-arg";
const HASH_TAG_OPERATION_PACK_BINDING_NODE: &[u8] = b"operation-pack-binding-node";
const HASH_TAG_OPERATION_PACK_BINDING_PORT: &[u8] = b"operation-pack-binding-port";
const HASH_TAG_OPERATION_PACK_BINDING_POINTER: &[u8] = b"operation-pack-binding-pointer";
const HASH_TAG_OPERATION_PACK_ALLOW_LICENSES: &[u8] = b"operation-pack-allow-licenses";
const HASH_TAG_OPERATION_PACK_TRUST_LOCAL: &[u8] = b"operation-pack-trust-local";
const HASH_TAG_OPERATION_PACK_READ_ONLY: &[u8] = b"operation-pack-read-only";
const HASH_TAG_OPERATION_PACK_SIDE_EFFECT: &[u8] = b"operation-pack-side-effect";
const HASH_TAG_OPERATION_PACK_APPROVAL_DIGEST: &[u8] = b"operation-pack-approval-digest";
const HASH_TAG_OPERATION_PACK_APPROVAL_BINDING: &[u8] = b"operation-pack-approval-binding";
const HASH_TAG_OPERATION_PACK_TIMEOUT: &[u8] = b"operation-pack-timeout";
const HASH_TAG_OPERATION_PACK_SEQUENCE: &[u8] = b"operation-pack-sequence";
const HASH_TAG_OPERATION_PACK_CA_STORE_PATH: &[u8] = b"operation-pack-ca-store-path";
const HASH_TAG_CONDITION_CONFIG: &[u8] = b"condition-config";
const HASH_TAG_MERGE_CONFIG: &[u8] = b"merge-config";
const HASH_TAG_SUBWORKFLOW_CONFIG: &[u8] = b"subworkflow-config";
const HASH_TAG_APPROVAL_CONFIG: &[u8] = b"approval-config";
const HASH_TAG_COMMAND: &[u8] = b"command";
const HASH_TAG_HTTP_METHOD: &[u8] = b"http-method";
const HASH_TAG_HTTP_URL: &[u8] = b"http-url";
const HASH_TAG_HTTP_HEADERS: &[u8] = b"http-headers";
const HASH_TAG_HTTP_BODY: &[u8] = b"http-body";
const HASH_TAG_FILE_OPERATION: &[u8] = b"file-operation";
const HASH_TAG_FILE_PATH: &[u8] = b"file-path";
const HASH_TAG_FILE_CONTENT: &[u8] = b"file-content";
const HASH_TAG_FILE_OVERWRITE: &[u8] = b"file-overwrite";
const HASH_TAG_FILE_ROOTS: &[u8] = b"file-roots";
const HASH_TAG_IMAGE_PATH: &[u8] = b"image-path";
const HASH_TAG_IMAGE_ROOTS: &[u8] = b"image-roots";
const HASH_TAG_IMAGE_MAX_BYTES: &[u8] = b"image-max-bytes";
const HASH_TAG_AGENT_TARGET: &[u8] = b"agent-target";
const HASH_TAG_AGENT_PROMPT: &[u8] = b"agent-prompt";
const HASH_TAG_AGENT_PROMPT_FILE: &[u8] = b"agent-prompt-file";
const HASH_TAG_AGENT_OUTPUT_MODE: &[u8] = b"agent-output-mode";
const HASH_TAG_AGENT_MODEL_HINT: &[u8] = b"agent-model-hint";
const HASH_TAG_AGENT_TOOL_POLICY: &[u8] = b"agent-tool-policy";
const HASH_TAG_AGENT_CONTEXT_REFS: &[u8] = b"agent-context-refs";
const HASH_TAG_AGENT_SESSION: &[u8] = b"agent-session";
const HASH_TAG_CWD: &[u8] = b"cwd";
const HASH_TAG_ENV: &[u8] = b"env";
const HASH_TAG_SECRET_ENV: &[u8] = b"secret-env";
const HASH_TAG_SECRET_PROVIDER: &[u8] = b"secret-provider";
const HASH_TAG_SECRET_KEY: &[u8] = b"secret-key";
const HASH_TAG_SECRET_FIELD: &[u8] = b"secret-field";
const HASH_TAG_TIMEOUT: &[u8] = b"timeout-secs";
const HASH_TAG_PIPE_STDIN: &[u8] = b"pipe-stdin";
const HASH_TAG_INPUTS: &[u8] = b"inputs";
const HASH_TAG_INPUT_PORT: &[u8] = b"input-port";
const HASH_TAG_INPUT_TYPE: &[u8] = b"input-type";
const HASH_TAG_INPUT_VALUE: &[u8] = b"input-value";
const HASH_TAG_EXPRESSION_VALUES: &[u8] = b"expression-values";
const HASH_TAG_EXPRESSION_NODE: &[u8] = b"expression-node";
const HASH_TAG_EXPRESSION_PORT: &[u8] = b"expression-port";
const HASH_TAG_EXPRESSION_VALUE: &[u8] = b"expression-value";
const HASH_TAG_SOME: &[u8] = b"some";
const HASH_TAG_NONE: &[u8] = b"none";
const HASH_TAG_TRUE: &[u8] = b"true";
const HASH_TAG_FALSE: &[u8] = b"false";
const HASH_TAG_BRANCH: &[u8] = b"branch";
const HASH_TAG_PREDICATE: &[u8] = b"predicate";
const HASH_TAG_MERGE_POLICY: &[u8] = b"merge-policy";
const HASH_TAG_SUBWORKFLOW_NAME: &[u8] = b"subworkflow-name";
const HASH_TAG_SUBWORKFLOW_INPUT_MAPPINGS: &[u8] = b"subworkflow-input-mappings";
const HASH_TAG_SUBWORKFLOW_OUTPUT_MAPPINGS: &[u8] = b"subworkflow-output-mappings";
const HASH_TAG_SUBWORKFLOW_CHILD_REVISION: &[u8] = b"subworkflow-child-revision";
const HASH_TAG_RESOLVED_ROOT_PATHS: &[u8] = b"resolved-root-paths";
const HASH_TAG_RESOLVED_ROOT_ID: &[u8] = b"resolved-root-id";
const HASH_TAG_RESOLVED_ROOT_PATH: &[u8] = b"resolved-root-path";

// r[impl n8nclone.workflow_execution.cache_key.shell_config]
pub fn node_execution_cache_key(
    node_id: crate::engine::workflow::NodeId,
    config: &NodeConfig,
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> ContentHash {
    node_execution_cache_key_with_credentials(node_id, config, None, inputs)
}

// r[impl n8nclone.credentials.cache_identity]
pub fn node_execution_cache_key_with_credentials(
    node_id: crate::engine::workflow::NodeId,
    config: &NodeConfig,
    credentials: Option<&NodeCredentialRefs>,
    inputs: &HashMap<PortId, crate::engine::value::Value>,
) -> ContentHash {
    node_execution_cache_key_with_expression_values(node_id, config, credentials, inputs, &BTreeMap::new())
}

pub(in crate::engine) fn node_execution_cache_key_with_expression_values(
    node_id: crate::engine::workflow::NodeId,
    config: &NodeConfig,
    credentials: Option<&NodeCredentialRefs>,
    inputs: &HashMap<PortId, crate::engine::value::Value>,
    expression_values: &BTreeMap<(u64, expressions::ExpressionPortId), crate::engine::value::Value>,
) -> ContentHash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(HASH_TAG_NODE_EXECUTION);
    update_u64(&mut hasher, HASH_TAG_NODE_ID, node_id.0);
    update_node_config_hash(&mut hasher, config);
    update_secret_refs_hash(&mut hasher, credentials);
    let ignore_unpiped_trigger_inputs = matches!(
        config,
        NodeConfig::Shell {
            pipe_stdin: false,
            env,
            ..
        } if env.contains_key("LATTICE_CACHE_SCOPE")
            && env
                .get("LATTICE_STAGED_KEY")
                .is_some_and(|value| value.starts_with("subtree:"))
    );
    if !ignore_unpiped_trigger_inputs {
        update_inputs_hash(&mut hasher, inputs);
    }
    update_expression_values_hash(&mut hasher, expression_values);
    ContentHash(*hasher.finalize().as_bytes())
}

pub(in crate::engine) fn input_values_hash(inputs: &HashMap<PortId, crate::engine::value::Value>) -> ContentHash {
    let mut hasher = blake3::Hasher::new();
    update_inputs_hash(&mut hasher, inputs);
    ContentHash(*hasher.finalize().as_bytes())
}

pub(crate) fn fold_runtime_node_input_hash<FSub, FRoot>(
    config: &NodeConfig,
    base_key: ContentHash,
    expression_context: Option<&ExpressionContext>,
    subworkflow_hash: FSub,
    root_path: FRoot,
) -> ContentHash
where
    FSub: Fn(&str) -> Option<ContentHash>,
    FRoot: Fn(&str) -> Option<std::path::PathBuf>,
{
    match config {
        NodeConfig::Subworkflow(sub_config) => {
            let Some(child_hash) = subworkflow_hash(&sub_config.workflow_name) else {
                return base_key;
            };
            let mut hasher = blake3::Hasher::new();
            hasher.update(HASH_TAG_SUBWORKFLOW_CHILD_REVISION);
            hasher.update(&base_key.0);
            hasher.update(&child_hash.0);
            ContentHash(*hasher.finalize().as_bytes())
        }
        NodeConfig::File { allowed_roots, .. } | NodeConfig::ImageInput { allowed_roots, .. } => {
            let resolved_root_ids: Vec<String> = match expression_context {
                Some(ctx) => allowed_roots
                    .iter()
                    .map(|root| resolve_config_string(root, ctx).map_or_else(|_| root.clone(), |r| r.value))
                    .collect(),
                None => allowed_roots.clone(),
            };
            let mut resolved_bindings: BTreeMap<String, std::path::PathBuf> = BTreeMap::new();
            for root_id in resolved_root_ids {
                if let Some(path) = root_path(&root_id)
                    && path.as_path() != std::path::Path::new(&root_id)
                {
                    resolved_bindings.insert(root_id, path);
                }
            }
            if resolved_bindings.is_empty() {
                return base_key;
            }
            let mut hasher = blake3::Hasher::new();
            hasher.update(HASH_TAG_RESOLVED_ROOT_PATHS);
            hasher.update(&base_key.0);
            update_len(&mut hasher, resolved_bindings.len());
            for (root_id, path) in resolved_bindings {
                update_str(&mut hasher, HASH_TAG_RESOLVED_ROOT_ID, &root_id);
                hasher.update(HASH_TAG_RESOLVED_ROOT_PATH);
                let bytes = path.as_os_str().as_encoded_bytes();
                update_len(&mut hasher, bytes.len());
                hasher.update(bytes);
            }
            ContentHash(*hasher.finalize().as_bytes())
        }
        _ => base_key,
    }
}

fn is_pre_commit_worktree_path_env(key: &str) -> bool {
    matches!(
        key,
        "LATTICE_PRE_COMMIT_REPO"
            | "LATTICE_REAL_REPO_ROOT"
            | "LATTICE_SHADOW_WORKTREE_DIR"
            | "GIT_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_WORK_TREE"
            | "CARGO_TARGET_DIR"
            | "PATH"
            | "RUSTC_WRAPPER"
            | "KILN_MANTLE_RUST_CACHE_SOCKET"
            | "KILN_MANTLE_STORE"
            | "KILN_MANTLE_STATE"
            | "KILN_MANTLE_STORE_PREFIX"
            | "MANTLE_RUST_CACHE_POLICY"
            | "MANTLE_RUSTC_MANIFEST"
            | "MANTLE_RUSTC_MANIFEST_DIR"
            | "MANTLE_RUST_CACHE_SOCKET"
            | "LATTICE_RUST_CACHE"
            | "LATTICE_NO_RUST_CACHE"
            | "XDG_STATE_HOME"
            | "HOME"
            | "LATTICE_TRUSTED_PUBKEYS"
            | "LATTICE_MANTLE_FAILURE_INGEST"
            | "LATTICE_ASPEN_SIGN"
            | "LATTICE_ASPEN_KEY"
            | "LATTICE_ASPEN_KEY_LEDGER"
            | "LATTICE_ASPEN_TRUST_ROOT"
            | "LATTICE_ASPEN_SIGNER"
            | "LATTICE_ALLOW_LOCAL_DEV_ASPEN_KEY"
    )
}

fn normalized_pre_commit_cwd<'a>(
    cwd: Option<&'a str>,
    env: &HashMap<String, String>,
) -> Option<std::borrow::Cow<'a, str>> {
    let raw = cwd?;
    for root_key in [
        "LATTICE_SHADOW_WORKTREE_DIR",
        "LATTICE_PRE_COMMIT_REPO",
        "LATTICE_REAL_REPO_ROOT",
    ] {
        if let Some(root) = env.get(root_key).map(|s| s.trim_end_matches('/')).filter(|s| !s.is_empty()) {
            let trimmed_raw = raw.trim_end_matches('/');
            if trimmed_raw == root {
                return Some(std::borrow::Cow::Borrowed("<repo>"));
            }
            if let Some(rest) = trimmed_raw.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
                return Some(std::borrow::Cow::Owned(format!("<repo>/{rest}")));
            }
        }
    }
    Some(std::borrow::Cow::Borrowed(raw))
}

fn update_node_config_hash(hasher: &mut blake3::Hasher, config: &NodeConfig) {
    match config {
        NodeConfig::Shell {
            command,
            cwd,
            env,
            timeout_secs,
            pipe_stdin,
        } => {
            hasher.update(HASH_TAG_SHELL_CONFIG);
            update_str(hasher, HASH_TAG_COMMAND, command);
            let is_pre_commit_shell = env.get("LATTICE_PRE_COMMIT_ACTIVE").map(String::as_str) == Some("1");
            if is_pre_commit_shell {
                let norm_cwd = normalized_pre_commit_cwd(cwd.as_deref(), env);
                update_optional_str(hasher, HASH_TAG_CWD, norm_cwd.as_deref());
                let filtered_env: HashMap<String, String> = env
                    .iter()
                    .filter(|(k, _)| !is_pre_commit_worktree_path_env(k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                update_env(hasher, &filtered_env);
            } else {
                update_optional_str(hasher, HASH_TAG_CWD, cwd.as_deref());
                update_env(hasher, env);
            }
            update_u64(hasher, HASH_TAG_TIMEOUT, *timeout_secs);
            update_bool(hasher, HASH_TAG_PIPE_STDIN, *pipe_stdin);
        }
        NodeConfig::Http {
            method,
            url,
            headers,
            body,
            timeout_secs,
        } => {
            hasher.update(HASH_TAG_HTTP_CONFIG);
            update_str(hasher, HASH_TAG_HTTP_METHOD, &http::normalized_method(method));
            update_str(hasher, HASH_TAG_HTTP_URL, url);
            update_env_with_tag(hasher, HASH_TAG_HTTP_HEADERS, headers);
            update_optional_str(hasher, HASH_TAG_HTTP_BODY, body.as_deref());
            update_u64(hasher, HASH_TAG_TIMEOUT, *timeout_secs);
        }
        NodeConfig::File {
            operation,
            path,
            content,
            overwrite,
            allowed_roots,
        } => {
            hasher.update(HASH_TAG_FILE_CONFIG);
            update_str(hasher, HASH_TAG_FILE_OPERATION, file_operation_label(*operation));
            update_str(hasher, HASH_TAG_FILE_PATH, path);
            update_optional_str(hasher, HASH_TAG_FILE_CONTENT, content.as_deref());
            update_bool(hasher, HASH_TAG_FILE_OVERWRITE, *overwrite);
            update_string_list_hash(hasher, HASH_TAG_FILE_ROOTS, allowed_roots);
        }
        NodeConfig::ImageInput {
            path,
            allowed_roots,
            max_bytes,
        } => {
            hasher.update(HASH_TAG_IMAGE_INPUT_CONFIG);
            update_str(hasher, HASH_TAG_IMAGE_PATH, path);
            update_string_list_hash(hasher, HASH_TAG_IMAGE_ROOTS, allowed_roots);
            update_usize(hasher, HASH_TAG_IMAGE_MAX_BYTES, *max_bytes);
        }
        NodeConfig::Agent(settings) => {
            hasher.update(HASH_TAG_AGENT_CONFIG);
            update_agent_settings_hash(hasher, settings);
        }
        NodeConfig::Operation(plan) => {
            hasher.update(HASH_TAG_OPERATION_CONFIG);
            update_str(hasher, HASH_TAG_OPERATION_CONFIG, &plan.identity);
        }
        NodeConfig::OperationPack(pack_config) => {
            hasher.update(HASH_TAG_OPERATION_PACK_CONFIG);
            update_str(hasher, HASH_TAG_OPERATION_PACK_PATH, &pack_config.pack_path);
            update_str(hasher, HASH_TAG_OPERATION_PACK_LOCK_PATH, &pack_config.lock_path);
            update_str(hasher, HASH_TAG_OPERATION_PACK_INSTANCES_PATH, &pack_config.instances_path);
            update_str(hasher, HASH_TAG_OPERATION_PACK_INSTANCE_ID, &pack_config.instance_id);
            update_str(hasher, HASH_TAG_OPERATION_PACK_METHOD, &pack_config.method);
            let args_text = serde_json::to_string(&pack_config.arguments).unwrap_or_default();
            update_str(hasher, HASH_TAG_OPERATION_PACK_ARGUMENTS, &args_text);
            hasher.update(HASH_TAG_OPERATION_PACK_INPUT_BINDINGS);
            update_len(hasher, pack_config.input_bindings.len());
            for (arg_name, binding) in &pack_config.input_bindings {
                update_str(hasher, HASH_TAG_OPERATION_PACK_BINDING_ARG, arg_name);
                update_u64(hasher, HASH_TAG_OPERATION_PACK_BINDING_NODE, binding.source_node_id);
                update_str(hasher, HASH_TAG_OPERATION_PACK_BINDING_PORT, &binding.source_port);
                update_optional_str(hasher, HASH_TAG_OPERATION_PACK_BINDING_POINTER, binding.json_pointer.as_deref());
            }
            update_string_list_hash(hasher, HASH_TAG_OPERATION_PACK_ALLOW_LICENSES, &pack_config.allow_licenses);
            update_bool(hasher, HASH_TAG_OPERATION_PACK_TRUST_LOCAL, pack_config.confirm_trust_local);
            update_bool(hasher, HASH_TAG_OPERATION_PACK_READ_ONLY, pack_config.confirm_read_only);
            update_bool(
                hasher,
                HASH_TAG_OPERATION_PACK_SIDE_EFFECT,
                pack_config.side_effect == crate::operation::model::SideEffectClass::Mutation,
            );
            update_optional_str(
                hasher,
                HASH_TAG_OPERATION_PACK_APPROVAL_DIGEST,
                pack_config.mutation_approval_digest.as_deref(),
            );
            hasher.update(HASH_TAG_OPERATION_PACK_APPROVAL_BINDING);
            match &pack_config.mutation_approval_binding {
                Some(binding) => {
                    hasher.update(HASH_TAG_SOME);
                    update_u64(hasher, HASH_TAG_OPERATION_PACK_BINDING_NODE, binding.source_node_id);
                    update_str(hasher, HASH_TAG_OPERATION_PACK_BINDING_PORT, &binding.source_port);
                    update_optional_str(
                        hasher,
                        HASH_TAG_OPERATION_PACK_BINDING_POINTER,
                        binding.json_pointer.as_deref(),
                    );
                }
                None => {
                    hasher.update(HASH_TAG_NONE);
                }
            }
            hasher.update(HASH_TAG_OPERATION_PACK_TIMEOUT);
            match pack_config.timeout_secs {
                Some(timeout_secs) => {
                    hasher.update(HASH_TAG_SOME);
                    update_u64(hasher, HASH_TAG_TIMEOUT, timeout_secs);
                }
                None => {
                    hasher.update(HASH_TAG_NONE);
                }
            }
            update_u64(hasher, HASH_TAG_OPERATION_PACK_SEQUENCE, pack_config.sequence);
            update_optional_str(hasher, HASH_TAG_OPERATION_PACK_CA_STORE_PATH, pack_config.ca_store_path.as_deref());
        }
        NodeConfig::Condition(config) => {
            hasher.update(HASH_TAG_CONDITION_CONFIG);
            for branch in &config.branches {
                update_str(hasher, HASH_TAG_BRANCH, &branch.label);
                update_str(hasher, HASH_TAG_PREDICATE, &format!("{:?}", branch.predicate));
            }
        }
        NodeConfig::Merge(config) => {
            hasher.update(HASH_TAG_MERGE_CONFIG);
            update_str(hasher, HASH_TAG_MERGE_POLICY, &format!("{:?}", config.policy));
            update_ordered_string_list_hash(hasher, HASH_TAG_INPUTS, &config.required_inputs);
        }
        NodeConfig::Subworkflow(config) => {
            hasher.update(HASH_TAG_SUBWORKFLOW_CONFIG);
            update_str(hasher, HASH_TAG_SUBWORKFLOW_NAME, &config.workflow_name);
            hasher.update(HASH_TAG_SUBWORKFLOW_INPUT_MAPPINGS);
            update_len(hasher, config.input_mappings.len());
            for mapping in &config.input_mappings {
                update_str(hasher, HASH_TAG_SUBWORKFLOW_INPUT_MAPPINGS, &mapping.parent_input);
                update_str(hasher, HASH_TAG_SUBWORKFLOW_INPUT_MAPPINGS, &mapping.child_input);
            }
            hasher.update(HASH_TAG_SUBWORKFLOW_OUTPUT_MAPPINGS);
            update_len(hasher, config.output_mappings.len());
            for mapping in &config.output_mappings {
                update_str(hasher, HASH_TAG_SUBWORKFLOW_OUTPUT_MAPPINGS, &mapping.child_output);
                update_str(hasher, HASH_TAG_SUBWORKFLOW_OUTPUT_MAPPINGS, &mapping.parent_output);
            }
        }
        NodeConfig::Approval(config) => {
            hasher.update(HASH_TAG_APPROVAL_CONFIG);
            update_str(hasher, HASH_TAG_APPROVAL_CONFIG, config.gate_id.as_str());
            update_str(hasher, HASH_TAG_APPROVAL_CONFIG, &config.safe_summary);
            update_ordered_string_list_hash(hasher, HASH_TAG_INPUTS, &config.selected_input_ports);
            for artifact in &config.required_artifacts {
                update_str(hasher, HASH_TAG_APPROVAL_CONFIG, artifact.as_str());
            }
            update_str(hasher, HASH_TAG_APPROVAL_CONFIG, &format!("{:?}", config.authority));
            update_str(hasher, HASH_TAG_APPROVAL_CONFIG, &format!("{:?}", config.expiry));
            update_str(hasher, HASH_TAG_APPROVAL_CONFIG, &format!("{:?}", config.resume));
            update_str(hasher, HASH_TAG_APPROVAL_CONFIG, &format!("{:?}", config.terminal));
        }
    }
}

fn update_agent_settings_hash(hasher: &mut blake3::Hasher, settings: &crate::agent_node::Settings) {
    update_str(hasher, HASH_TAG_AGENT_TARGET, agent_node::target_label(settings.target));
    update_str(hasher, HASH_TAG_AGENT_PROMPT, &settings.prompt);
    update_optional_str(hasher, HASH_TAG_AGENT_PROMPT_FILE, settings.prompt_file.as_deref());
    update_str(hasher, HASH_TAG_AGENT_OUTPUT_MODE, settings.output_mode.as_str());
    update_optional_str(hasher, HASH_TAG_AGENT_MODEL_HINT, settings.model_hint.as_deref());
    update_str(hasher, HASH_TAG_AGENT_TOOL_POLICY, &settings.tool_policy);
    update_ordered_string_list_hash(hasher, HASH_TAG_AGENT_CONTEXT_REFS, &settings.context_refs);
    update_optional_str(hasher, HASH_TAG_CWD, settings.cwd.as_deref());
    update_optional_str(hasher, HASH_TAG_AGENT_SESSION, settings.session.as_deref());
}

fn update_inputs_hash(hasher: &mut blake3::Hasher, inputs: &HashMap<PortId, crate::engine::value::Value>) {
    let mut input_pairs = inputs.iter().collect::<Vec<_>>();
    input_pairs.sort_by_key(|(port_id, _)| port_id.0);

    hasher.update(HASH_TAG_INPUTS);
    update_len(hasher, input_pairs.len());
    for (port_id, value) in input_pairs {
        update_u64(hasher, HASH_TAG_INPUT_PORT, port_id.0);
        update_str(hasher, HASH_TAG_INPUT_TYPE, value.type_tag().as_str());
        hasher.update(HASH_TAG_INPUT_VALUE);
        hasher.update(&value.hash.0);
    }
}

fn update_expression_values_hash(
    hasher: &mut blake3::Hasher,
    values: &BTreeMap<(u64, expressions::ExpressionPortId), crate::engine::value::Value>,
) {
    if values.is_empty() {
        return;
    }
    hasher.update(HASH_TAG_EXPRESSION_VALUES);
    update_len(hasher, values.len());
    for ((node_id, port_id), value) in values {
        update_u64(hasher, HASH_TAG_EXPRESSION_NODE, *node_id);
        update_u64(hasher, HASH_TAG_EXPRESSION_PORT, port_id.0);
        hasher.update(HASH_TAG_EXPRESSION_VALUE);
        hasher.update(&value.hash.0);
    }
}

fn update_env(hasher: &mut blake3::Hasher, env: &HashMap<String, String>) {
    update_env_with_tag(hasher, HASH_TAG_ENV, env);
}

fn update_env_with_tag(hasher: &mut blake3::Hasher, tag: &[u8], env: &HashMap<String, String>) {
    let mut env_pairs = env.iter().collect::<Vec<_>>();
    env_pairs.sort_by_key(|(key, _)| *key);

    hasher.update(tag);
    update_len(hasher, env_pairs.len());
    for (key, value) in env_pairs {
        update_str(hasher, tag, key);
        update_str(hasher, tag, value);
    }
}

fn update_string_list_hash(hasher: &mut blake3::Hasher, tag: &[u8], values: &[String]) {
    let mut sorted_values = values.iter().collect::<Vec<_>>();
    sorted_values.sort();
    hasher.update(tag);
    update_len(hasher, sorted_values.len());
    for value in sorted_values {
        update_str(hasher, tag, value);
    }
}

fn update_ordered_string_list_hash(hasher: &mut blake3::Hasher, tag: &[u8], values: &[String]) {
    hasher.update(tag);
    update_len(hasher, values.len());
    for value in values {
        update_str(hasher, tag, value);
    }
}

fn usize_to_u64_exact(value: usize) -> u64 {
    const { assert!(size_of::<usize>() <= size_of::<u64>()) };
    let mut le_bytes = [0_u8; size_of::<u64>()];
    for (dst, src) in le_bytes.iter_mut().zip(value.to_le_bytes()) {
        *dst = src;
    }
    u64::from_le_bytes(le_bytes)
}

fn update_usize(hasher: &mut blake3::Hasher, tag: &[u8], value: usize) {
    update_u64(hasher, tag, usize_to_u64_exact(value));
}

fn file_operation_label(operation: FileOperationKind) -> &'static str {
    match operation {
        FileOperationKind::Read => "read",
        FileOperationKind::Write => "write",
        FileOperationKind::Append => "append",
    }
}

fn update_secret_refs_hash(hasher: &mut blake3::Hasher, credentials: Option<&NodeCredentialRefs>) {
    let mut secret_pairs =
        credentials.map(|credentials| credentials.env.iter().collect::<Vec<_>>()).unwrap_or_default();
    secret_pairs.sort_by_key(|(env_name, _)| *env_name);

    hasher.update(HASH_TAG_SECRET_ENV);
    update_len(hasher, secret_pairs.len());
    for (env_name, secret_ref) in secret_pairs {
        update_str(hasher, HASH_TAG_SECRET_ENV, env_name);
        update_str(hasher, HASH_TAG_SECRET_PROVIDER, &secret_ref.provider);
        update_str(hasher, HASH_TAG_SECRET_KEY, &secret_ref.key);
        update_optional_str(hasher, HASH_TAG_SECRET_FIELD, secret_ref.field.as_deref());
    }
}

fn update_optional_str(hasher: &mut blake3::Hasher, tag: &[u8], value: Option<&str>) {
    hasher.update(tag);
    match value {
        Some(value) => update_str(hasher, HASH_TAG_SOME, value),
        None => {
            hasher.update(HASH_TAG_NONE);
        }
    }
}

fn update_str(hasher: &mut blake3::Hasher, tag: &[u8], value: &str) {
    hasher.update(tag);
    update_len(hasher, value.len());
    hasher.update(value.as_bytes());
}

fn update_bool(hasher: &mut blake3::Hasher, tag: &[u8], value: bool) {
    hasher.update(tag);
    hasher.update(if value { HASH_TAG_TRUE } else { HASH_TAG_FALSE });
}

fn update_u64(hasher: &mut blake3::Hasher, tag: &[u8], value: u64) {
    hasher.update(tag);
    hasher.update(&value.to_le_bytes());
}

fn update_len(hasher: &mut blake3::Hasher, value: usize) {
    hasher.update(&usize_to_u64_exact(value).to_le_bytes());
}
