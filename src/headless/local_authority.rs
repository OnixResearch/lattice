//! Explicit, auditable local authority provider for `lattice run --allow-local-effects`.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::engine::effect::authority;
use crate::engine::effect::dispatch;
use crate::engine::effect::execution;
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
    root_paths: BTreeMap<String, PathBuf>,
}

impl LocalExactWorkflowAuthorityProvider {
    pub fn for_workflow(workflow: &Workflow, run_id: RunId) -> Result<Self, String> {
        Self::for_workflow_with_roots(workflow, run_id, BTreeMap::new())
    }

    /// Construct a local exact-revision authority provider with explicit
    /// operator-supplied `root_id -> directory path` capability root bindings
    /// (for example from `--root audit=/tmp/kiln-ui-full-audit`), merged with
    /// any absolute path roots declared directly on workflow file/image nodes.
    pub fn for_workflow_with_roots(
        workflow: &Workflow,
        run_id: RunId,
        explicit_roots: BTreeMap<String, PathBuf>,
    ) -> Result<Self, String> {
        let revision = crate::orchestration::workflow_revision(workflow).map_err(|error| error.to_string())?;
        let workflow_revision = format!("blake3:{}", revision.content_hash);
        let run_number = run_id.0.to_string();
        let run_reference = authority::blake3_reference(LOCAL_RUN_DOMAIN, &[
            workflow_revision.as_str(),
            run_number.as_str(),
        ]);
        let authority_reference = authority::blake3_reference(LOCAL_AUTHORITY_DOMAIN, &[workflow_revision.as_str()]);
        let mut root_paths = explicit_roots;
        for root in collect_workflow_roots(workflow) {
            let candidate = PathBuf::from(&root);
            if candidate.is_absolute() {
                root_paths.entry(root).or_insert(candidate);
            }
        }
        Ok(Self {
            workflow_revision,
            run_id,
            run_reference,
            authority_reference,
            root_paths,
        })
    }
}

/// Capability-confined root registry that opens admitted directories lazily on
/// `with_root`, allowing upstream nodes in the same DAG to create an admitted
/// output directory before a downstream `file` node reads from it.
struct LazyLocalRoots {
    roots: BTreeMap<String, PathBuf>,
}

impl dispatch::ConfiguredRootRegistry for LazyLocalRoots {
    fn contains_root(&self, root_id: &str) -> bool {
        self.roots.contains_key(root_id)
    }

    fn with_root(
        &self,
        root_id: &str,
        operation: &mut dyn FnMut(&cap_std::fs::Dir) -> Result<(), dispatch::Error>,
    ) -> Result<(), dispatch::Error> {
        let path = self.roots.get(root_id).ok_or(dispatch::Error::UnknownRoot)?;
        let dir = cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority())
            .map_err(|_| dispatch::Error::UnknownRoot)?;
        operation(&dir)
    }

    fn root_path(&self, root_id: &str) -> Option<&std::path::Path> {
        self.roots.get(root_id).map(PathBuf::as_path)
    }

    fn root_bindings(&self) -> BTreeMap<String, PathBuf> {
        self.roots.clone()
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
        let shell = dispatch::Shell::new(
            Box::new(LocalExactAuthorityFacts {
                workflow_revision: self.workflow_revision.clone(),
                run_reference: self.run_reference.clone(),
                authority_reference: self.authority_reference.clone(),
            }),
            Box::new(NoScopeSnapshot),
            attempts,
            Box::new(LazyLocalRoots {
                roots: self.root_paths.clone(),
            }),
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Read as _;

    use super::*;
    use crate::engine::effect::dispatch::ConfiguredRootRegistry as _;

    #[test]
    fn lazy_local_roots_opens_directory_created_after_registration_and_rejects_unknown() {
        let base = tempfile::tempdir().expect("tempdir");
        let delayed_dir = base.path().join("created-by-upstream-node");
        let roots = LazyLocalRoots {
            roots: BTreeMap::from([("audit".to_string(), delayed_dir.clone())]),
        };

        assert!(roots.contains_root("audit"));
        assert!(!roots.contains_root("other"));
        assert_eq!(roots.with_root("other", &mut |_| Ok(())), Err(dispatch::Error::UnknownRoot));
        // Before directory exists, fails closed.
        assert_eq!(roots.with_root("audit", &mut |_| Ok(())), Err(dispatch::Error::UnknownRoot));

        // Upstream shell node creates the directory and writes PASS.ok.
        std::fs::create_dir_all(&delayed_dir).expect("create delayed dir");
        std::fs::write(delayed_dir.join("PASS.ok"), "AUDIT_VERDICT=PASS\n").expect("write pass file");

        let mut content = String::new();
        roots
            .with_root("audit", &mut |dir| {
                let mut f = dir.open("PASS.ok").map_err(|_| dispatch::Error::InvalidPath)?;
                f.read_to_string(&mut content).map_err(|_| dispatch::Error::InvalidPath)?;
                Ok(())
            })
            .expect("lazy root opens newly created directory");
        assert_eq!(content, "AUDIT_VERDICT=PASS\n");
    }
}
