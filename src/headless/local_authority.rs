//! Explicit, auditable local authority provider for `lattice run --allow-local-effects`.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;

use crate::engine::effect::authority;
use crate::engine::effect::dispatch;
use crate::engine::effect::execution;
use crate::engine::effect::runtime::ConfiguredRoots;
use crate::engine::executor::RunId;
use crate::engine::workflow::NodeConfig;
use crate::engine::workflow::Workflow;
use crate::store::Store;

const LOCAL_RUN_DOMAIN: &[u8] = b"lattice.local-cli-run-authority.v1";
const LOCAL_AUTHORITY_DOMAIN: &[u8] = b"lattice.local-cli-workflow-authority.v1";
const FILE_CONTRACT: &str = "lattice-file";
const NETWORK_CONTRACT: &str = "lattice-network";
const PROCESS_CONTRACT: &str = "lattice-process";
const PROTOCOL_CONTRACT: &str = "lattice-role-protocol";

#[derive(Debug, Clone)]
pub struct LocalExactWorkflowAuthorityProvider {
    workflow_revision: String,
    run_id: RunId,
    run_reference: String,
    authority_reference: String,
    allowed_roots: Vec<String>,
}

impl LocalExactWorkflowAuthorityProvider {
    pub fn for_workflow(workflow: &Workflow, run_id: RunId) -> Result<Self, String> {
        let revision = crate::orchestration::workflow_revision(workflow).map_err(|error| error.to_string())?;
        let workflow_revision = format!("blake3:{}", revision.content_hash);
        let run_number = run_id.0.to_string();
        let run_reference = authority::blake3_reference(LOCAL_RUN_DOMAIN, &[
            workflow_revision.as_str(),
            run_number.as_str(),
        ]);
        let authority_reference = authority::blake3_reference(LOCAL_AUTHORITY_DOMAIN, &[workflow_revision.as_str()]);
        let allowed_roots = collect_workflow_roots(workflow);
        Ok(Self {
            workflow_revision,
            run_id,
            run_reference,
            authority_reference,
            allowed_roots,
        })
    }
}

impl execution::RunContextProvider for LocalExactWorkflowAuthorityProvider {
    fn load(&self, run_id: RunId, store: Option<Store>) -> Result<execution::RunContext, execution::Error> {
        if run_id != self.run_id {
            return Err(execution::Error::MachineIdentity);
        }
        let attempts: Box<dyn dispatch::EffectAttemptStore> = match store {
            Some(store) => Box::new(execution::StoreAttempts::new(store)),
            None => Box::new(execution::UnavailableAttempts),
        };
        let mut opened_roots = BTreeMap::new();
        for root in &self.allowed_roots {
            if let Ok(dir) = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()) {
                opened_roots.insert(root.clone(), dir);
            }
        }
        let shell = dispatch::Shell::new(
            Box::new(LocalExactAuthorityFacts {
                workflow_revision: self.workflow_revision.clone(),
                run_reference: self.run_reference.clone(),
                authority_reference: self.authority_reference.clone(),
            }),
            Box::new(NoScopeSnapshot),
            attempts,
            Box::new(ConfiguredRoots::new(opened_roots)),
        );
        Ok(execution::RunContext::new(
            authority::RunIdentity::new(self.run_reference.clone())?,
            authority::AuthorityIdentity::new(self.authority_reference.clone())?,
            authority::CollaborationScopeBinding::Unscoped,
            Arc::new(shell),
        ))
    }
}

struct LocalExactAuthorityFacts {
    workflow_revision: String,
    run_reference: String,
    authority_reference: String,
}

impl dispatch::AuthorityFactsProvider for LocalExactAuthorityFacts {
    fn load(&self, binding: &authority::IntentBinding) -> Result<authority::AuthorizationFacts, dispatch::Error> {
        let is_revision_exact = binding.workflow_revision.as_str() == self.workflow_revision;
        let is_run_exact = binding.run.as_str() == self.run_reference;
        let is_authority_exact = binding.authority.as_str() == self.authority_reference;
        let is_scope_unscoped = matches!(binding.scope, authority::CollaborationScopeBinding::Unscoped);
        if !is_revision_exact || !is_run_exact || !is_authority_exact || !is_scope_unscoped {
            return Err(dispatch::Error::AuthorityDenied);
        }
        let contract_id = contract_for_ability(binding.ability.as_str()).ok_or(dispatch::Error::AuthorityDenied)?;
        Ok(authority::AuthorizationFacts {
            binding: binding.clone(),
            evidence: authority::Evidence::LocalOperator(authority::LocalOperatorGrant {
                authority_ref: self.authority_reference.clone(),
                operation: binding.operation.as_str().to_string(),
                request: basalt::authority_core::AuthorityRequest {
                    contract_id: contract_id.to_string(),
                    resource: binding.resource.as_str().to_string(),
                    ability: binding.ability.as_str().to_string(),
                    request_ref: binding.request.as_str().to_string(),
                },
            }),
            trusted_policy_ref: dispatch::trusted_policy_ref(contract_id),
            scope_requirement: authority::ScopeRequirement::UnscopedPermitted,
            scope_snapshot: None,
            revocation: authority::RevocationDisposition::Current,
        })
    }
}

fn contract_for_ability(ability: &str) -> Option<&'static str> {
    if ability.starts_with("file/") {
        Some(FILE_CONTRACT)
    } else if ability.starts_with("network/") {
        Some(NETWORK_CONTRACT)
    } else if ability.starts_with("process/") {
        Some(PROCESS_CONTRACT)
    } else if ability.starts_with("protocol/") {
        Some(PROTOCOL_CONTRACT)
    } else {
        None
    }
}

fn collect_workflow_roots(workflow: &Workflow) -> Vec<String> {
    let mut roots = BTreeSet::new();
    for node in workflow.graph.nodes() {
        if let Some(NodeConfig::File { allowed_roots, .. } | NodeConfig::ImageInput { allowed_roots, .. }) =
            workflow.node_config(node.id)
        {
            for root in allowed_roots {
                roots.insert(root.clone());
            }
        }
    }
    roots.into_iter().collect()
}

struct NoScopeSnapshot;

impl dispatch::ScopeSnapshotProvider for NoScopeSnapshot {
    fn load_current(
        &self,
        _binding: &authority::IntentBinding,
    ) -> Result<Option<authority::ScopeSnapshotFacts>, dispatch::Error> {
        Ok(None)
    }
}
