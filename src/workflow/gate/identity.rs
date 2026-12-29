//! Checked nominal identities for durable workflow approvals.

pub use crate::orchestration::identity::AdmissionError;
use crate::orchestration::identity::digest_identity;
use crate::orchestration::identity::text_identity;

text_identity!(
    /// Stable author-selected identity for one approval gate.
    GateId,
    "workflow approval gate identity"
);
text_identity!(
    /// Stable local or delegated actor identity admitted by policy.
    ActorId,
    "workflow approval actor identity"
);
text_identity!(
    /// Stable name for a declared resume value or credential binding.
    ResumeBindingName,
    "workflow approval resume binding name"
);
text_identity!(
    /// Shell-owned identity used to claim one resume mutation.
    ResumeOwnerId,
    "workflow approval resume owner identity"
);

digest_identity!(ApprovalRequestId, "workflow approval request identity");
digest_identity!(ApprovalDecisionId, "workflow approval decision identity");
digest_identity!(ApprovalAuthorityInputId, "workflow approval authority-input identity");
digest_identity!(ApprovalResumeId, "workflow approval resume identity");
digest_identity!(ApprovalEventId, "workflow approval event identity");
digest_identity!(ApprovalReceiptId, "workflow approval receipt identity");
digest_identity!(ApprovalArtifactId, "workflow approval artifact identity", external_only);
digest_identity!(ApprovalInputId, "workflow approval selected-input identity");
digest_identity!(ApprovalAuthorityPolicyId, "workflow approval authority-policy identity");
digest_identity!(ApprovalExpiryPolicyId, "workflow approval expiry-policy identity");
digest_identity!(ApprovalResumeSchemaId, "workflow approval resume-schema identity");
digest_identity!(ApprovalStateDigest, "workflow approval state digest");
