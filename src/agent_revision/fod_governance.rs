//! `lattice.agent-revision-lifecycle.v1` FOD commit governance, revocation cascades,
//! and conditional durable `Approval` bypass routing.
//!
//! Enforces:
//! - Deterministic FOD revocation cascade enumeration across enrolled repositories
//!   with DRF-prioritized `--re-infer` remediation items and fail-closed admission of
//!   revoked agent revisions.
//! - Zero-friction `Approval` bypass ONLY for `VerifiedDerived` + `Clean`, while
//!   `IrreducibleDelta`, `FodBoundary`, `SigningBoundary`, OR `AnnotationDriftOverride::DriftVeto`
//!   ALWAYS halt at durable `Approval` with `prohibit_self_approval = true` (rejecting
//!   self-approval fail-closed).

// r[impl derive.lattice.agent_rev_fod]
// r[impl derive.lattice.revocation_cascade]
// r[impl derive.lattice.approval_bypass]

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

pub const AGENT_REVISION_LIFECYCLE_SCHEMA: &str = "lattice.agent-revision-lifecycle.v1";
const CASCADE_PLAN_DOMAIN: &[u8] = b"lattice.agent-revision-lifecycle.v1:revocation-cascade";

/// FOD commit envelope bound to an immutable Lattice Agent Revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRevisionFodBindingV1 {
    pub schema: String,
    pub drv_id: String,
    pub repo: String,
    pub commit_tree_id: String,
    pub agent_revision_id: String,
    pub workflow_agent_revision_id: Option<String>,
    pub qualification_ref: String,
    pub session_pin: String,
    pub author_actor_id: String,
    pub estimated_re_infer_cost: u64,
}

/// One DRF-prioritized `--re-infer` remediation item emitted by a revocation cascade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevocationRemediationItem {
    pub drv_id: String,
    pub repo: String,
    pub revoked_revision_id: String,
    pub command_args: Vec<String>,
    pub drf_rank: usize,
    pub drf_dominant_share_numerator: u64,
    pub drf_dominant_share_denominator: u64,
}

/// Deterministic revocation cascade plan across enrolled repositories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevocationCascadePlan {
    pub schema: String,
    pub revoked_revision_id: String,
    pub affected_drv_ids: Vec<String>,
    pub affected_repos: Vec<String>,
    pub remediation_queue: Vec<RevocationRemediationItem>,
    pub admission_blocked: bool,
    pub plan_digest: String,
}

/// Classification produced by `cairn.verify_recipe` for conditional approval routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewClassRoute {
    VerifiedDerived,
    IrreducibleDelta,
    FodBoundary,
    SigningBoundary,
}

/// Annotation drift detector signal that overrides bypass fail-closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationDriftOverride {
    Clean,
    DriftVeto,
}

/// Routing decision for the `Condition -> Approval (prohibit_self_approval) -> Merge` gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalBypassDecision {
    SkipApprovalVerifiedDerived {
        artifact_digest: String,
        merge_branch: String,
    },
    HaltDurableApproval {
        artifact_digest: String,
        review_class: ReviewClassRoute,
        drift_override: AnnotationDriftOverride,
        prohibit_self_approval: bool,
        author_actor_id: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FodGovernanceError {
    UnsupportedSchema(String),
    EmptyField(&'static str),
    InvalidDigest {
        field: &'static str,
        value: String,
    },
    ZeroRemediationCost {
        drv_id: String,
    },
    DuplicateDrvId(String),
    RevokedRevisionAdmitted {
        drv_id: String,
        revoked_revision_id: String,
    },
    SelfApprovalProhibited {
        actor_id: String,
        artifact_digest: String,
    },
    SelfApprovalPolicyTampered,
    UnexpectedBypassResume,
}

impl std::fmt::Display for FodGovernanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedSchema(schema) => write!(formatter, "unsupported agent-revision FOD schema: {schema}"),
            Self::EmptyField(field) => write!(formatter, "required FOD governance field `{field}` is empty"),
            Self::InvalidDigest { field, value } => {
                write!(formatter, "invalid b3:<64 hex> digest for `{field}`: {value}")
            }
            Self::ZeroRemediationCost { drv_id } => {
                write!(formatter, "FOD binding `{drv_id}` must declare positive estimated_re_infer_cost")
            }
            Self::DuplicateDrvId(drv_id) => write!(formatter, "duplicate FOD drv_id in cascade input: {drv_id}"),
            Self::RevokedRevisionAdmitted {
                drv_id,
                revoked_revision_id,
            } => write!(
                formatter,
                "refused FOD admission for `{drv_id}`: agent revision `{revoked_revision_id}` is permanently revoked"
            ),
            Self::SelfApprovalProhibited {
                actor_id,
                artifact_digest,
            } => write!(
                formatter,
                "self-approval prohibited for actor `{actor_id}` on artifact `{artifact_digest}`"
            ),
            Self::SelfApprovalPolicyTampered => {
                formatter.write_str("durable approval decision must always enforce prohibit_self_approval = true")
            }
            Self::UnexpectedBypassResume => {
                formatter.write_str("cannot submit durable approval resume for a skipped-approval decision")
            }
        }
    }
}

impl std::error::Error for FodGovernanceError {}

fn is_valid_b3(value: &str) -> bool {
    let Some(hex_part) = value.strip_prefix("b3:") else {
        return false;
    };
    hex_part.len() == 64 && hex_part.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn hash_str(hasher: &mut blake3::Hasher, value: &str) {
    let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&len.to_be_bytes());
    hasher.update(value.as_bytes());
}

impl AgentRevisionFodBindingV1 {
    /// Validates the FOD binding schema, identities, and cost metadata fail-closed.
    pub fn validate(&self) -> Result<(), FodGovernanceError> {
        if self.schema != AGENT_REVISION_LIFECYCLE_SCHEMA {
            return Err(FodGovernanceError::UnsupportedSchema(self.schema.clone()));
        }
        if !is_valid_b3(&self.drv_id) {
            return Err(FodGovernanceError::InvalidDigest {
                field: "drv_id",
                value: self.drv_id.clone(),
            });
        }
        if self.repo.trim().is_empty() {
            return Err(FodGovernanceError::EmptyField("repo"));
        }
        if !is_valid_b3(&self.commit_tree_id) {
            return Err(FodGovernanceError::InvalidDigest {
                field: "commit_tree_id",
                value: self.commit_tree_id.clone(),
            });
        }
        if self.agent_revision_id.trim().is_empty() {
            return Err(FodGovernanceError::EmptyField("agent_revision_id"));
        }
        if let Some(workflow_rev) = &self.workflow_agent_revision_id
            && workflow_rev.trim().is_empty()
        {
            return Err(FodGovernanceError::EmptyField("workflow_agent_revision_id"));
        }
        if self.qualification_ref.trim().is_empty() {
            return Err(FodGovernanceError::EmptyField("qualification_ref"));
        }
        if self.session_pin.trim().is_empty() {
            return Err(FodGovernanceError::EmptyField("session_pin"));
        }
        if self.author_actor_id.trim().is_empty() {
            return Err(FodGovernanceError::EmptyField("author_actor_id"));
        }
        if self.estimated_re_infer_cost == 0 {
            return Err(FodGovernanceError::ZeroRemediationCost {
                drv_id: self.drv_id.clone(),
            });
        }
        Ok(())
    }

    /// Returns true if this FOD commit depends on `revision_id` via either worker or workflow revision.
    pub fn references_revision(&self, revision_id: &str) -> bool {
        self.agent_revision_id == revision_id
            || self.workflow_agent_revision_id.as_deref() == Some(revision_id)
    }
}

/// Admits a new FOD commit binding, failing closed if either its worker or workflow
/// agent revision appears in the permanently revoked set.
pub fn admit_fod_binding(
    binding: &AgentRevisionFodBindingV1,
    revoked_revisions: &BTreeSet<String>,
) -> Result<(), FodGovernanceError> {
    binding.validate()?;
    if revoked_revisions.contains(&binding.agent_revision_id) {
        return Err(FodGovernanceError::RevokedRevisionAdmitted {
            drv_id: binding.drv_id.clone(),
            revoked_revision_id: binding.agent_revision_id.clone(),
        });
    }
    if let Some(workflow_rev) = &binding.workflow_agent_revision_id
        && revoked_revisions.contains(workflow_rev)
    {
        return Err(FodGovernanceError::RevokedRevisionAdmitted {
            drv_id: binding.drv_id.clone(),
            revoked_revision_id: workflow_rev.clone(),
        });
    }
    Ok(())
}

/// Computes a deterministic revocation cascade plan for `revoked_revision_id` across all
/// enrolled FOD bindings and schedules `--re-infer` remediation items under Dominant Resource
/// Fairness (DRF) across repositories.
pub fn plan_revocation_cascade(
    revoked_revision_id: &str,
    bindings: &[AgentRevisionFodBindingV1],
) -> Result<RevocationCascadePlan, FodGovernanceError> {
    if revoked_revision_id.trim().is_empty() {
        return Err(FodGovernanceError::EmptyField("revoked_revision_id"));
    }

    let mut seen_drv_ids = BTreeSet::new();
    let mut affected_by_repo: BTreeMap<String, Vec<&AgentRevisionFodBindingV1>> = BTreeMap::new();
    let mut affected_drv_ids = BTreeSet::new();
    let mut total_re_infer_cost: u64 = 0;

    for binding in bindings {
        binding.validate()?;
        if !seen_drv_ids.insert(binding.drv_id.as_str()) {
            return Err(FodGovernanceError::DuplicateDrvId(binding.drv_id.clone()));
        }
        if binding.references_revision(revoked_revision_id) {
            affected_drv_ids.insert(binding.drv_id.clone());
            total_re_infer_cost = total_re_infer_cost.saturating_add(binding.estimated_re_infer_cost);
            affected_by_repo.entry(binding.repo.clone()).or_default().push(binding);
        }
    }

    // Canonicalize order within each repo: cheapest first, tie-break by drv_id.
    for repo_items in affected_by_repo.values_mut() {
        repo_items.sort_by(|left, right| {
            (left.estimated_re_infer_cost, left.drv_id.as_str())
                .cmp(&(right.estimated_re_infer_cost, right.drv_id.as_str()))
        });
    }

    let affected_repos: Vec<String> = affected_by_repo.keys().cloned().collect();
    let mut repo_cursors: BTreeMap<String, usize> = affected_repos.iter().map(|repo| (repo.clone(), 0)).collect();
    let mut repo_allocated_cost: BTreeMap<String, u64> = affected_repos.iter().map(|repo| (repo.clone(), 0)).collect();

    let denominator = total_re_infer_cost.max(1);
    let mut remediation_queue = Vec::with_capacity(affected_drv_ids.len());

    // DRF scheduling loop: always select the remaining repo with the smallest cumulative
    // dominant share (allocated_cost / total_cost), breaking ties deterministically by repo name.
    while remediation_queue.len() < affected_drv_ids.len() {
        let next_repo = affected_repos
            .iter()
            .filter(|repo| {
                let cursor = repo_cursors.get(*repo).copied().unwrap_or(0);
                let len = affected_by_repo.get(*repo).map_or(0, Vec::len);
                cursor < len
            })
            .min_by(|left, right| {
                let left_share = repo_allocated_cost.get(*left).copied().unwrap_or(0);
                let right_share = repo_allocated_cost.get(*right).copied().unwrap_or(0);
                (left_share, left.as_str()).cmp(&(right_share, right.as_str()))
            })
            .cloned();

        let Some(repo) = next_repo else {
            break;
        };
        let cursor = repo_cursors.get(&repo).copied().unwrap_or(0);
        let binding = affected_by_repo[&repo][cursor];
        repo_cursors.insert(repo.clone(), cursor + 1);

        let updated_allocated = repo_allocated_cost
            .get(&repo)
            .copied()
            .unwrap_or(0)
            .saturating_add(binding.estimated_re_infer_cost);
        repo_allocated_cost.insert(repo.clone(), updated_allocated);

        let drf_rank = remediation_queue.len();
        remediation_queue.push(RevocationRemediationItem {
            drv_id: binding.drv_id.clone(),
            repo: binding.repo.clone(),
            revoked_revision_id: revoked_revision_id.to_string(),
            command_args: vec![
                "kiln-fleet".to_string(),
                "fod".to_string(),
                "--re-infer".to_string(),
                "--drv".to_string(),
                binding.drv_id.clone(),
                "--repo".to_string(),
                binding.repo.clone(),
                "--replace-revoked-revision".to_string(),
                revoked_revision_id.to_string(),
            ],
            drf_rank,
            drf_dominant_share_numerator: updated_allocated,
            drf_dominant_share_denominator: denominator,
        });
    }

    let affected_drv_list: Vec<String> = affected_drv_ids.into_iter().collect();
    let plan_digest = compute_cascade_digest(revoked_revision_id, &affected_drv_list, &remediation_queue);

    Ok(RevocationCascadePlan {
        schema: AGENT_REVISION_LIFECYCLE_SCHEMA.to_string(),
        revoked_revision_id: revoked_revision_id.to_string(),
        affected_drv_ids: affected_drv_list,
        affected_repos,
        remediation_queue,
        admission_blocked: true,
        plan_digest,
    })
}

fn compute_cascade_digest(
    revoked_revision_id: &str,
    affected_drv_ids: &[String],
    remediation_queue: &[RevocationRemediationItem],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(CASCADE_PLAN_DOMAIN);
    hash_str(&mut hasher, revoked_revision_id);
    hasher.update(&(affected_drv_ids.len() as u64).to_be_bytes());
    for drv_id in affected_drv_ids {
        hash_str(&mut hasher, drv_id);
    }
    hasher.update(&(remediation_queue.len() as u64).to_be_bytes());
    for item in remediation_queue {
        hash_str(&mut hasher, &item.drv_id);
        hash_str(&mut hasher, &item.repo);
        hasher.update(&(item.drf_rank as u64).to_be_bytes());
        hasher.update(&item.drf_dominant_share_numerator.to_be_bytes());
        hasher.update(&item.drf_dominant_share_denominator.to_be_bytes());
    }
    format!("b3:{}", hasher.finalize().to_hex())
}

/// Routes a commit through Lattice's conditional `Approval` gate.
///
/// - `ReviewClassRoute::VerifiedDerived` + `AnnotationDriftOverride::Clean` skips durable
///   `Approval` into the skipped-branch `Merge` auto-land path.
/// - `IrreducibleDelta`, `FodBoundary`, `SigningBoundary`, OR `AnnotationDriftOverride::DriftVeto`
///   ALWAYS halt at durable `Approval` with `prohibit_self_approval = true`.
pub fn route_conditional_approval(
    review_class: ReviewClassRoute,
    drift_override: AnnotationDriftOverride,
    artifact_digest: &str,
    author_actor_id: &str,
) -> Result<ApprovalBypassDecision, FodGovernanceError> {
    if !is_valid_b3(artifact_digest) {
        return Err(FodGovernanceError::InvalidDigest {
            field: "artifact_digest",
            value: artifact_digest.to_string(),
        });
    }
    if author_actor_id.trim().is_empty() {
        return Err(FodGovernanceError::EmptyField("author_actor_id"));
    }

    if review_class == ReviewClassRoute::VerifiedDerived && drift_override == AnnotationDriftOverride::Clean {
        return Ok(ApprovalBypassDecision::SkipApprovalVerifiedDerived {
            artifact_digest: artifact_digest.to_string(),
            merge_branch: "verified_derived_skip_approval".to_string(),
        });
    }

    let reason = if drift_override == AnnotationDriftOverride::DriftVeto {
        "annotation drift veto forces durable non-self approval".to_string()
    } else {
        match review_class {
            ReviewClassRoute::IrreducibleDelta => {
                "irreducible delta requires durable non-self Basalt/UCAN approval".to_string()
            }
            ReviewClassRoute::FodBoundary => {
                "FOD boundary commit requires durable non-self Basalt/UCAN approval".to_string()
            }
            ReviewClassRoute::SigningBoundary => {
                "signing boundary commit requires durable non-self Basalt/UCAN approval".to_string()
            }
            ReviewClassRoute::VerifiedDerived => {
                "durable approval required by drift override".to_string()
            }
        }
    };

    Ok(ApprovalBypassDecision::HaltDurableApproval {
        artifact_digest: artifact_digest.to_string(),
        review_class,
        drift_override,
        prohibit_self_approval: true,
        author_actor_id: author_actor_id.to_string(),
        reason,
    })
}

/// Validates a Basalt/UCAN durable approval resume token against a halted approval decision,
/// rejecting any self-approval attempt fail-closed.
pub fn verify_durable_approval_resume(
    decision: &ApprovalBypassDecision,
    approver_actor_id: &str,
    basalt_ucan_token_digest: &str,
) -> Result<(), FodGovernanceError> {
    if approver_actor_id.trim().is_empty() {
        return Err(FodGovernanceError::EmptyField("approver_actor_id"));
    }
    if !is_valid_b3(basalt_ucan_token_digest) {
        return Err(FodGovernanceError::InvalidDigest {
            field: "basalt_ucan_token_digest",
            value: basalt_ucan_token_digest.to_string(),
        });
    }

    match decision {
        ApprovalBypassDecision::SkipApprovalVerifiedDerived { .. } => Err(FodGovernanceError::UnexpectedBypassResume),
        ApprovalBypassDecision::HaltDurableApproval {
            artifact_digest,
            prohibit_self_approval,
            author_actor_id,
            ..
        } => {
            if !*prohibit_self_approval {
                return Err(FodGovernanceError::SelfApprovalPolicyTampered);
            }
            if approver_actor_id.trim() == author_actor_id.trim() {
                return Err(FodGovernanceError::SelfApprovalProhibited {
                    actor_id: approver_actor_id.to_string(),
                    artifact_digest: artifact_digest.clone(),
                });
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b3(label: &str) -> String {
        format!("b3:{}", blake3::hash(label.as_bytes()).to_hex())
    }

    fn sample_binding(
        drv_label: &str,
        repo: &str,
        rev_id: &str,
        workflow_rev_id: Option<&str>,
        cost: u64,
    ) -> AgentRevisionFodBindingV1 {
        AgentRevisionFodBindingV1 {
            schema: AGENT_REVISION_LIFECYCLE_SCHEMA.to_string(),
            drv_id: b3(drv_label),
            repo: repo.to_string(),
            commit_tree_id: b3(&format!("tree-{drv_label}")),
            agent_revision_id: rev_id.to_string(),
            workflow_agent_revision_id: workflow_rev_id.map(str::to_string),
            qualification_ref: "animus:qual-v1:pass".to_string(),
            session_pin: "session-pin-aspen3-01".to_string(),
            author_actor_id: "agent-author-01".to_string(),
            estimated_re_infer_cost: cost,
        }
    }

    #[test]
    fn revocation_cascade_deterministically_lists_affected_fods_and_drf_orders_remediation() {
        let rev_bad = "lattice-worker-profile-revision-v2:revoked-42";
        let rev_good = "lattice-worker-profile-revision-v2:active-99";

        // Intentionally shuffled input order across 3 repos with uneven costs.
        let bindings = vec![
            sample_binding("kiln-heavy-2", "OnixResearch/kiln", rev_bad, None, 50),
            sample_binding("lattice-clean", "OnixResearch/lattice", rev_good, None, 10),
            sample_binding("kiln-heavy-1", "OnixResearch/kiln", rev_bad, None, 40),
            sample_binding("cairn-light-1", "OnixResearch/cairn", rev_good, Some(rev_bad), 5),
            sample_binding("lattice-med-1", "OnixResearch/lattice", rev_bad, None, 15),
        ];

        let plan_a = plan_revocation_cascade(rev_bad, &bindings).expect("cascade plan a");
        let mut reversed = bindings.clone();
        reversed.reverse();
        let plan_b = plan_revocation_cascade(rev_bad, &reversed).expect("cascade plan b");

        // 100% deterministic regardless of input slice ordering.
        assert_eq!(plan_a, plan_b);
        assert!(plan_a.admission_blocked);
        assert_eq!(plan_a.affected_drv_ids.len(), 4);
        assert_eq!(
            plan_a.affected_repos,
            vec!["OnixResearch/cairn", "OnixResearch/kiln", "OnixResearch/lattice"]
        );

        // Verify DRF fairness: every repo gets its first slot at cumulative cost 0 before
        // `OnixResearch/kiln` gets its second heavy item!
        let ordered_repos: Vec<&str> = plan_a.remediation_queue.iter().map(|item| item.repo.as_str()).collect();
        assert_eq!(
            ordered_repos,
            vec![
                "OnixResearch/cairn",
                "OnixResearch/kiln",
                "OnixResearch/lattice",
                "OnixResearch/kiln",
            ]
        );
        for item in &plan_a.remediation_queue {
            assert!(item.command_args.iter().any(|arg| arg == "--re-infer"));
        }
    }

    #[test]
    fn revoked_agent_revision_admission_fails_closed() {
        let rev_bad = "lattice-worker-profile-revision-v2:revoked-42";
        let revoked = BTreeSet::from([rev_bad.to_string()]);

        let direct = sample_binding("drv-direct", "OnixResearch/lattice", rev_bad, None, 10);
        let err = admit_fod_binding(&direct, &revoked).expect_err("must reject direct revoked revision");
        assert!(matches!(err, FodGovernanceError::RevokedRevisionAdmitted { .. }));

        let via_workflow = sample_binding(
            "drv-wf",
            "OnixResearch/lattice",
            "lattice-worker-profile-revision-v2:active-99",
            Some(rev_bad),
            10,
        );
        let err = admit_fod_binding(&via_workflow, &revoked).expect_err("must reject revoked workflow revision");
        assert!(matches!(err, FodGovernanceError::RevokedRevisionAdmitted { .. }));
    }

    #[test]
    fn verified_derived_clean_skips_approval_while_all_other_routes_and_drift_veto_halt() {
        let artifact = b3("commit-artifact-v1");

        // VerifiedDerived + Clean => skip Approval
        let bypass = route_conditional_approval(
            ReviewClassRoute::VerifiedDerived,
            AnnotationDriftOverride::Clean,
            &artifact,
            "author-agent",
        )
        .expect("bypass decision");
        assert!(matches!(bypass, ApprovalBypassDecision::SkipApprovalVerifiedDerived { .. }));

        // VerifiedDerived + DriftVeto => ALWAYS halts with prohibit_self_approval = true
        let vetoed = route_conditional_approval(
            ReviewClassRoute::VerifiedDerived,
            AnnotationDriftOverride::DriftVeto,
            &artifact,
            "author-agent",
        )
        .expect("drift veto decision");
        assert!(matches!(
            vetoed,
            ApprovalBypassDecision::HaltDurableApproval {
                prohibit_self_approval: true,
                drift_override: AnnotationDriftOverride::DriftVeto,
                ..
            }
        ));

        // IrreducibleDelta, FodBoundary, SigningBoundary => ALWAYS halt with prohibit_self_approval = true
        for class in [
            ReviewClassRoute::IrreducibleDelta,
            ReviewClassRoute::FodBoundary,
            ReviewClassRoute::SigningBoundary,
        ] {
            let halted = route_conditional_approval(class, AnnotationDriftOverride::Clean, &artifact, "author-agent")
                .expect("halted decision");
            assert!(matches!(
                halted,
                ApprovalBypassDecision::HaltDurableApproval {
                    prohibit_self_approval: true,
                    ..
                }
            ));

            // Self-approval MUST fail closed
            let self_err = verify_durable_approval_resume(&halted, "author-agent", &b3("ucan-token"))
                .expect_err("must reject self-approval");
            assert!(matches!(self_err, FodGovernanceError::SelfApprovalProhibited { .. }));

            // Distinct non-self Basalt/UCAN approver succeeds
            verify_durable_approval_resume(&halted, "reviewer-human-britton", &b3("ucan-token"))
                .expect("non-self approver accepted");
        }
    }
}
