pub(super) struct AnalyzerRunResult {
    pub outcomes: Vec<super::super::analyzer::Outcome>,
    pub cancelled: bool,
}

pub(super) fn run_analyzers(
    request: &Request<'_>,
    process: &crate::process::core::RuntimeConfig,
    run_id: u64,
    operation_state: crate::operation::RunState,
    references: &[super::super::analyzer::DataReference],
    store: &crate::store::Store,
    data_root: &std::path::Path,
) -> Result<AnalyzerRunResult, super::super::Error> {
    let selected = super::super::analyzer::select_for_direct(&request.admitted.candidate.manifest.analyzers);
    let mut outcomes = Vec::with_capacity(selected.len());
    let mut any_cancelled = false;
    for analyzer in selected {
        if any_cancelled {
            outcomes.push(super::super::analyzer::failed_outcome(
                analyzer,
                super::super::analyzer::Status::Failed,
                "analyzer was cancelled",
            )?);
            continue;
        }
        let (outcome, was_cancelled) = run_analyzer(
            request,
            process,
            run_id,
            operation_state,
            references,
            store,
            data_root,
            analyzer,
        )?;
        outcomes.push(outcome);
        any_cancelled = was_cancelled;
    }
    Ok(AnalyzerRunResult {
        outcomes,
        cancelled: any_cancelled,
    })
}

fn run_analyzer(
    request: &Request<'_>,
    process: &crate::process::core::RuntimeConfig,
    run_id: u64,
    operation_state: crate::operation::RunState,
    references: &[super::super::analyzer::DataReference],
    store: &crate::store::Store,
    data_root: &std::path::Path,
    analyzer: &super::super::model::AnalyzerManifest,
) -> Result<(super::super::analyzer::Outcome, bool), super::super::Error> {
    let runtime = request
        .admitted
        .candidate
        .manifest
        .runtimes
        .iter()
        .find(|runtime| runtime.id == analyzer.runtime_id)
        .ok_or(super::super::Error::Invalid("analyzer runtime"))?;
    let executable = super::content_path(request.pack_root, &request.admitted.candidate, &runtime.content_id)?;
    let input = super::super::analyzer::plan_input(
        &request.admitted.candidate.pack_identity,
        analyzer,
        run_id,
        &format!("{operation_state:?}").to_ascii_lowercase(),
        references,
    )?;
    let stdin = serde_json::to_vec(&input).map_err(|_| super::super::Error::Encoding)?;
    if stdin.len() > analyzer.input_bytes {
        return Ok((
            super::super::analyzer::failed_outcome(
                analyzer,
                super::super::analyzer::Status::Invalid,
                "analyzer input exceeded its bound",
            )?,
            false,
        ));
    }
    let timeout_secs = request
        .timeout_secs_override
        .map_or(analyzer.timeout_seconds, |override_secs| analyzer.timeout_seconds.min(override_secs));
    let process_request = crate::agent_node::ProcessRequest {
        program: executable.to_string_lossy().into_owned(),
        args: vec![analyzer.launch_label.clone(), analyzer.id.clone()],
        cwd: Some(request.pack_root.to_string_lossy().into_owned()),
        env: std::collections::BTreeMap::new(),
        stdin,
        timeout_secs,
        output_limit_bytes: analyzer.output_bytes,
    };
    let output = match crate::process::shell::run_bounded_clear_environment_with_cancellation(
        &process_request,
        process,
        request.cancellation,
    ) {
        Ok(output) if output.status_code == Some(0) => output,
        Ok(_) => {
            return Ok((
                super::super::analyzer::failed_outcome(
                    analyzer,
                    super::super::analyzer::Status::Failed,
                    "analyzer returned failure",
                )?,
                false,
            ));
        }
        Err(crate::agent_node::ProcessError::Cancelled) => {
            return Ok((
                super::super::analyzer::failed_outcome(
                    analyzer,
                    super::super::analyzer::Status::Failed,
                    "analyzer was cancelled",
                )?,
                true,
            ));
        }
        Err(crate::agent_node::ProcessError::Timeout) => {
            return Ok((
                super::super::analyzer::failed_outcome(
                    analyzer,
                    super::super::analyzer::Status::TimedOut,
                    "analyzer timed out",
                )?,
                false,
            ));
        }
        Err(crate::agent_node::ProcessError::OutputLimitExceeded { .. }) => {
            return Ok((
                super::super::analyzer::failed_outcome(
                    analyzer,
                    super::super::analyzer::Status::Truncated,
                    "analyzer output was truncated",
                )?,
                false,
            ));
        }
        Err(_) => {
            return Ok((
                super::super::analyzer::failed_outcome(
                    analyzer,
                    super::super::analyzer::Status::Failed,
                    "analyzer outcome unavailable",
                )?,
                false,
            ));
        }
    };
    let classified =
        match super::super::analyzer::classify_output(analyzer, &output.stdout, request.prohibited_fragments) {
            Ok(output) => output,
            Err(_) => {
                return Ok((
                    super::super::analyzer::failed_outcome(
                        analyzer,
                        super::super::analyzer::Status::Invalid,
                        "analyzer output was invalid",
                    )?,
                    false,
                ));
            }
        };
    let plane = crate::operation_data::Plane::open_with_store(store.clone(), data_root)?;
    let output_value = serde_json::to_value(&classified).map_err(|_| super::super::Error::Encoding)?;
    let mut tags = std::collections::BTreeMap::new();
    tags.insert("pack_identity".to_string(), request.admitted.candidate.pack_identity.clone());
    tags.insert("analyzer".to_string(), analyzer.id.clone());
    let draft = crate::operation_data::RecordDraft {
        logical_key: format!("pack.{}.analyzer.{}", request.admitted.candidate.manifest.pack_id, analyzer.id),
        sequence: request.sequence,
        producer: crate::operation_data::Producer {
            operation_type: request.admitted.candidate.manifest.pack_id.clone(),
            type_revision: request.admitted.candidate.pack_identity.clone(),
            instance: request.instance_id.to_string(),
            method: format!("analyzer-{}", analyzer.id),
            invocation: input.analyzer_identity.clone(),
            run_id,
            node: "operation-pack-analyzer".to_string(),
            workflow_revision: request.admitted.candidate.pack_identity.clone(),
        },
        output_name: "analysis".to_string(),
        output_contract_identity: analyzer.output_schema_identity.clone(),
        tags,
        sensitivity: analyzer.sensitivity,
        lifetime: crate::operation_data::Lifetime::Retained,
        retention: crate::operation_data::RetentionPolicy {
            identity: analyzer.retention_identity.clone(),
            maximum_versions: None,
        },
        outcome: "completed".to_string(),
        payload: crate::operation_data::PayloadDraft::Resource {
            schema_identity: analyzer.output_schema_identity.clone(),
            selectable_paths: vec![vec!["structured".to_string()], vec!["markdown".to_string()]],
            value: output_value,
        },
        required_non_claims: crate::operation_data::REQUIRED_NON_CLAIMS.map(str::to_string).to_vec(),
    };
    let (metadata, _) = plane.publish(&draft, &crate::operation_data::AdmissionPolicy {
        allow_sensitive: analyzer.sensitivity == crate::operation_data::SensitivityClass::Sensitive,
        prohibited_fragments: request.prohibited_fragments,
    })?;
    Ok((
        super::super::analyzer::Outcome {
            analyzer_id: analyzer.id.clone(),
            analyzer_identity: input.analyzer_identity,
            required: analyzer.required,
            status: super::super::analyzer::Status::Completed,
            published_version_identity: Some(metadata.version_identity),
            diagnostic: "analyzer output passed its declared contract".to_string(),
            content_omitted: true,
        },
        false,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn cancellation_records_remaining_analyzers_and_blocks_required_parent_success() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/operation-packs/valid");
        let mut candidate = crate::operation_pack::shell::load(&root).expect("candidate");
        let base = candidate.manifest.analyzers[0].clone();
        let mut optional = base.clone();
        optional.id = "a-optional".to_owned();
        optional.required = false;
        let mut required = base;
        required.id = "z-required".to_owned();
        required.required = true;
        candidate.manifest.analyzers = vec![optional, required];
        candidate.manifest = crate::operation_pack::validate_manifest(candidate.manifest).expect("manifest");
        candidate.manifest_identity = crate::operation_pack::manifest_identity(&candidate.manifest).expect("identity");
        candidate.pack_identity = crate::operation_pack::pack_identity(&candidate.manifest).expect("pack identity");
        let facts = crate::operation_pack::AdmissionFacts {
            trusted_pack_identity: candidate.pack_identity.clone(),
            platform: crate::operation_pack::shell::platform_label(),
            dependency_identities: BTreeMap::new(),
            allowed_licenses: vec!["AGPL-3.0-or-later".to_owned()],
            allowed_capabilities: candidate.manifest.admission.allowed_capabilities.clone(),
            evidence: BTreeMap::new(),
        };
        let lock = crate::operation_pack::create_lock(&candidate, &facts).expect("lock");
        let admitted = crate::operation_pack::admit(&candidate, &lock, &facts).expect("admitted");
        let temp = tempfile::tempdir().expect("tempdir");
        let store = crate::store::Store::new(temp.path().join("store.redb")).expect("store");
        let data_root = temp.path().join("data");
        let app_config = crate::config::AppConfig::default();
        let cancellation = AtomicBool::new(true);
        let request = Request {
            app_config: &app_config,
            pack_root: &root,
            admitted: &admitted,
            instances_path: std::path::Path::new("unused"),
            instance_id: "local-repository",
            method: "change_list",
            arguments_json: "{}",
            sequence: 1,
            prohibited_fragments: &[],
            cancellation: Some(&cancellation),
            mutation_approval_digest: None,
            timeout_secs_override: None,
            execution_attempt_key: None,
        };
        let references: Vec<crate::operation_pack::analyzer::DataReference> = Vec::new();
        let result = run_analyzers(
            &request,
            &crate::process::core::RuntimeConfig::default(),
            1,
            crate::operation::RunState::Completed,
            &references,
            &store,
            &data_root,
        )
        .expect("analyzer run");
        assert!(result.cancelled);
        let ids: Vec<&str> = result.outcomes.iter().map(|outcome| outcome.analyzer_id.as_str()).collect();
        assert_eq!(ids, vec!["a-optional", "z-required"]);
        assert!(
            result
                .outcomes
                .iter()
                .all(|outcome| outcome.status == crate::operation_pack::analyzer::Status::Failed)
        );
        assert!(!crate::operation_pack::analyzer::parent_succeeded(true, &result.outcomes));
    }
}
