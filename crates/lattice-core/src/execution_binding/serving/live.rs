//! Pure wire contracts and fail-closed policy enforcement for live
//! `lattice.serving-binding.v1` serving-owner routes across the six supported
//! serving backends (`mesh-llm`, `vllm`, `llamacpp-rpc`, `lemonade`,
//! `omarchy-mlx`, `tt-model-owner`).

/// Maximum wire frame size in bytes for live serving-owner exchanges.
pub const MAX_SERVING_FRAME_BYTES: u32 = 65_536;
/// Maximum services permitted in one live serving snapshot.
pub const MAX_SERVICES_PER_SNAPSHOT: usize = 32;
/// Maximum capacity observations permitted per service assertion.
pub const MAX_CAPACITY_ENTRIES: usize = 16;
/// Maximum detail string length in bytes.
pub const MAX_DETAIL_BYTES: usize = 256;

/// Supported live serving-owner backends for `lattice.serving-binding.v1`.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize
)]
#[serde(rename_all = "kebab-case")]
pub enum ServingBackend {
    MeshLlm,
    Vllm,
    LlamacppRpc,
    Lemonade,
    OmarchyMlx,
    TtModelOwner,
}

impl ServingBackend {
    /// Canonical kebab-case wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MeshLlm => "mesh-llm",
            Self::Vllm => "vllm",
            Self::LlamacppRpc => "llamacpp-rpc",
            Self::Lemonade => "lemonade",
            Self::OmarchyMlx => "omarchy-mlx",
            Self::TtModelOwner => "tt-model-owner",
        }
    }

    /// All six supported live serving backends.
    #[must_use]
    pub const fn all() -> [Self; 6] {
        [
            Self::MeshLlm,
            Self::Vllm,
            Self::LlamacppRpc,
            Self::Lemonade,
            Self::OmarchyMlx,
            Self::TtModelOwner,
        ]
    }
}

/// Token-usage envelope enforced on every live serving admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenEnvelopeLimit {
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
    pub max_context_tokens: u32,
}

impl TokenEnvelopeLimit {
    /// Validate and construct an explicit token envelope ceiling.
    pub const fn new(max_input_tokens: u32, max_output_tokens: u32, max_context_tokens: u32) -> Option<Self> {
        if max_output_tokens == 0 || max_context_tokens < max_output_tokens {
            return None;
        }
        Some(Self {
            max_input_tokens,
            max_output_tokens,
            max_context_tokens,
        })
    }

    /// Whether a request's `(input_tokens, output_tokens)` fits within this envelope.
    #[must_use]
    pub const fn admits(self, input_tokens: u32, output_tokens: u32) -> bool {
        if output_tokens == 0 || input_tokens > self.max_input_tokens || output_tokens > self.max_output_tokens {
            return false;
        }
        match input_tokens.checked_add(output_tokens) {
            Some(total_tokens) => total_tokens <= self.max_context_tokens,
            None => false,
        }
    }
}

/// Fail-closed policy evaluated by `LiveServingOwnerPort` on every assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveServingPolicy {
    pub privacy: super::Privacy,
    pub max_snapshot_age_ticks: u64,
    pub allowed_backends: Vec<ServingBackend>,
    pub token_envelope: TokenEnvelopeLimit,
}

impl LiveServingPolicy {
    /// Construct a validated live serving policy.
    pub fn new(
        privacy: super::Privacy,
        max_snapshot_age_ticks: u64,
        allowed_backends: Vec<ServingBackend>,
        token_envelope: TokenEnvelopeLimit,
    ) -> Result<Self, PolicyRejection> {
        let policy = Self {
            privacy,
            max_snapshot_age_ticks,
            allowed_backends,
            token_envelope,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Re-validate all policy bounds so manually constructed values cannot bypass limits.
    pub fn validate(&self) -> Result<(), PolicyRejection> {
        if !(1..=super::MAX_SNAPSHOT_AGE_TICKS).contains(&self.max_snapshot_age_ticks) {
            return Err(PolicyRejection::InvalidSnapshotAge);
        }
        if self.allowed_backends.is_empty() {
            return Err(PolicyRejection::EmptyAllowedBackends);
        }
        if self.token_envelope.max_output_tokens == 0
            || self.token_envelope.max_context_tokens < self.token_envelope.max_output_tokens
        {
            return Err(PolicyRejection::InvalidTokenEnvelope);
        }
        Ok(())
    }

    /// Whether `backend` is allowed by this policy.
    #[must_use]
    pub fn allows_backend(&self, backend: ServingBackend) -> bool {
        self.allowed_backends.contains(&backend)
    }
}

/// Policy validation or assertion refusal reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyRejection {
    InvalidSnapshotAge,
    EmptyAllowedBackends,
    InvalidTokenEnvelope,
    SchemaMismatch,
    DisallowedBackend,
    AssertionRevoked,
    StaleAssertion,
    MissingFreshnessTick,
    PrivacyDenied,
    TokenEnvelopeExceeded,
    MalformedPayload,
    OversizedPayload,
}

/// Wire locality mirror of `animus_adapters::serving::Locality`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireLocality {
    Local,
    PrivateRemote,
    HostedRemote,
}

/// Wire readiness mirror of `animus_adapters::serving::Readiness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireReadiness {
    Absent,
    Unknown,
    Loading,
    Ready,
    Draining,
    Unavailable,
    Stale,
}

/// Wire capability mirror of `animus_adapters::mesh::Capability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireCapability {
    Supported,
    Unsupported,
    Unknown,
}

/// Wire capability set mirror of `animus_adapters::serving::CapabilitySet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCapabilities {
    pub text: WireCapability,
    pub tools: WireCapability,
    pub streaming: WireCapability,
    pub structured_output: WireCapability,
    pub developer_role: WireCapability,
}

/// Wire attestation mirror of `animus_adapters::serving::Attestation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireAttestation {
    Claimed,
    Observed,
}

/// Wire capacity kind mirror of `animus_adapters::serving::CapacityKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireCapacityKind {
    RequestSlots,
    QueueDepth,
    KvCacheTokens,
    RequestQuota,
    TokenQuota,
    FreeMemory,
}

/// Wire capacity unit mirror of `animus_adapters::serving::CapacityUnit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireCapacityUnit {
    Requests,
    Tokens,
    Bytes,
}

/// Wire capacity scope mirror of `animus_adapters::serving::CapacityScope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireCapacityScope {
    Replica,
    Deployment,
    Service,
    Account,
}

/// Wire capacity origin mirror of `animus_adapters::serving::CapacityOrigin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireCapacityOrigin {
    ServingOwner,
    ProviderApi,
    HostProbe,
}

/// Wire admission offer mirror of `animus_adapters::serving::AdmissionOffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireAdmissionOffer {
    OwnerAdmission,
    NotOffered,
}

/// Wire owner rejection mirror of `animus_adapters::serving::OwnerRejection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WireOwnerRejection {
    Saturated,
    QuotaExhausted,
    NotReady,
    Draining,
    ModelNotLoaded,
    PolicyDenied,
    Unspecified,
}

/// One capacity observation in a wire serving snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCapacityEntry {
    pub kind: WireCapacityKind,
    pub unit: WireCapacityUnit,
    pub scope: WireCapacityScope,
    pub origin: WireCapacityOrigin,
    pub value: Option<u64>,
    pub observed_tick: u64,
    pub valid_until_tick: u64,
}

/// One served deployment assertion returned by a live serving owner.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireServiceAssertion {
    pub service_id: String,
    pub endpoint_identity: String,
    pub deployment_id: String,
    pub deployment_generation: u64,
    pub locality: WireLocality,
    pub model_id: Option<String>,
    pub configuration_ref: Option<String>,
    pub attestation: WireAttestation,
    pub readiness: WireReadiness,
    pub capabilities: WireCapabilities,
    pub max_context_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub capacity: Vec<WireCapacityEntry>,
    pub admission: WireAdmissionOffer,
    pub replica: Option<String>,
    pub resource_consumer_ref: Option<String>,
    pub is_revoked: bool,
}

/// Live availability snapshot assertion over `lattice.serving-binding.v1`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireSnapshotAssertion {
    pub schema: String,
    pub backend: ServingBackend,
    pub source_id: String,
    pub source_generation: u64,
    pub sequence: u64,
    pub observed_tick: u64,
    pub valid_until_tick: u64,
    pub now_tick: Option<u64>,
    pub is_revoked: bool,
    pub services: Vec<WireServiceAssertion>,
}

/// Live request-scoped admission grant assertion.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireGrantAssertion {
    pub grant_ref: String,
    pub request_id: String,
    pub service_id: String,
    pub deployment_id: String,
    pub deployment_generation: u64,
    pub model_id: String,
    pub configuration_ref: String,
    pub admission_epoch: u64,
    pub issued_tick: u64,
    pub valid_until_tick: u64,
    pub now_tick: Option<u64>,
    pub locality: WireLocality,
    pub max_context_tokens: u32,
    pub max_output_tokens: u32,
    pub replica: Option<String>,
    pub policy_generation: Option<u64>,
    pub is_revoked: bool,
}

/// Live serving-owner decision for one admission query.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireAdmitDecision {
    Granted(Box<WireGrantAssertion>),
    Rejected { reason: WireOwnerRejection },
    Unavailable {},
}

/// Live pre-dispatch recheck assertion.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCurrentAssertion {
    pub service_id: String,
    pub endpoint_identity: String,
    pub deployment_id: String,
    pub deployment_generation: u64,
    pub model_id: String,
    pub configuration_ref: String,
    pub readiness: WireReadiness,
    pub locality: WireLocality,
    pub admission_epoch: u64,
    pub valid_until_tick: u64,
    pub now_tick: Option<u64>,
    pub policy_generation: Option<u64>,
    pub is_revoked: bool,
}

/// Request sent by `LiveServingOwnerPort` to a serving owner endpoint.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveServingRequest {
    ObserveSnapshot {
        schema: String,
        attempt_id: String,
        route_name: String,
        service_id: String,
    },
    AdmitRequest {
        schema: String,
        request_id: String,
        service_id: String,
        deployment_id: String,
        deployment_generation: u64,
        model_id: String,
        configuration_ref: String,
        input_tokens: u32,
        output_tokens: u32,
        replica: Option<String>,
        policy_generation: Option<u64>,
    },
    Recheck {
        schema: String,
        request_id: String,
        service_id: String,
        deployment_id: String,
        deployment_generation: u64,
        model_id: String,
        configuration_ref: String,
        #[serde(default)]
        policy_generation: Option<u64>,
    },
}

/// Reply returned by a live serving owner endpoint.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveServingReply {
    Snapshot(Box<WireSnapshotAssertion>),
    Admit {
        schema: String,
        backend: ServingBackend,
        decision: WireAdmitDecision,
    },
    Recheck {
        schema: String,
        backend: ServingBackend,
        current: Box<WireCurrentAssertion>,
    },
    Unavailable {
        detail: String,
    },
}

/// Enforce privacy band against an observed locality.
#[must_use]
pub const fn is_locality_permitted(privacy: super::Privacy, locality: WireLocality) -> bool {
    match privacy {
        super::Privacy::LocalOnly => matches!(locality, WireLocality::Local),
        super::Privacy::RemoteAllowed => true,
    }
}

/// Enforce freshness window: `now_tick` must exist, be at or after `observed_tick`,
/// strictly before `valid_until_tick`, and within `max_age_ticks`.
pub fn check_freshness_window(
    observed_tick: u64,
    valid_until_tick: u64,
    now_tick: Option<u64>,
    max_age_ticks: u64,
) -> Result<u64, PolicyRejection> {
    let Some(now) = now_tick else {
        return Err(PolicyRejection::MissingFreshnessTick);
    };
    if valid_until_tick <= observed_tick || now < observed_tick || now >= valid_until_tick {
        return Err(PolicyRejection::StaleAssertion);
    }
    if now.saturating_sub(observed_tick) > max_age_ticks {
        return Err(PolicyRejection::StaleAssertion);
    }
    Ok(now)
}

/// Decode one bounded wire reply frame from a live serving owner.
pub fn decode_serving_reply(bytes: &[u8]) -> Result<LiveServingReply, PolicyRejection> {
    let is_bounded = u32::try_from(bytes.len()).is_ok_and(|length_bytes| length_bytes <= MAX_SERVING_FRAME_BYTES);
    if !is_bounded {
        return Err(PolicyRejection::OversizedPayload);
    }
    serde_json::from_slice(bytes).map_err(|_| PolicyRejection::MalformedPayload)
}

/// Validate a snapshot assertion against `policy` fail-closed.
pub fn validate_snapshot_assertion(
    snapshot: &WireSnapshotAssertion,
    policy: &LiveServingPolicy,
) -> Result<u64, PolicyRejection> {
    if snapshot.schema != super::DECLARATION_SCHEMA {
        return Err(PolicyRejection::SchemaMismatch);
    }
    if !policy.allows_backend(snapshot.backend) {
        return Err(PolicyRejection::DisallowedBackend);
    }
    if snapshot.is_revoked {
        return Err(PolicyRejection::AssertionRevoked);
    }
    if snapshot.services.len() > MAX_SERVICES_PER_SNAPSHOT {
        return Err(PolicyRejection::OversizedPayload);
    }
    if snapshot.services.iter().any(|service| service.is_revoked) {
        return Err(PolicyRejection::AssertionRevoked);
    }
    if snapshot.services.iter().any(|service| service.capacity.len() > MAX_CAPACITY_ENTRIES) {
        return Err(PolicyRejection::OversizedPayload);
    }
    let now = check_freshness_window(
        snapshot.observed_tick,
        snapshot.valid_until_tick,
        snapshot.now_tick,
        policy.max_snapshot_age_ticks,
    )?;
    debug_assert!(now < snapshot.valid_until_tick);
    Ok(now)
}

/// Validate a grant assertion against `policy` and the requested token envelope.
pub fn validate_grant_assertion(
    grant: &WireGrantAssertion,
    backend: ServingBackend,
    policy: &LiveServingPolicy,
    requested_tokens: (u32, u32),
) -> Result<(), PolicyRejection> {
    if !policy.allows_backend(backend) {
        return Err(PolicyRejection::DisallowedBackend);
    }
    if grant.is_revoked {
        return Err(PolicyRejection::AssertionRevoked);
    }
    if !is_locality_permitted(policy.privacy, grant.locality) {
        return Err(PolicyRejection::PrivacyDenied);
    }
    let _now = check_freshness_window(
        grant.issued_tick,
        grant.valid_until_tick,
        grant.now_tick,
        policy.max_snapshot_age_ticks,
    )?;
    if !policy.token_envelope.admits(requested_tokens.0, requested_tokens.1) {
        return Err(PolicyRejection::TokenEnvelopeExceeded);
    }
    let Some(owner_envelope) =
        TokenEnvelopeLimit::new(grant.max_context_tokens, grant.max_output_tokens, grant.max_context_tokens)
    else {
        return Err(PolicyRejection::InvalidTokenEnvelope);
    };
    if !owner_envelope.admits(requested_tokens.0, requested_tokens.1) {
        return Err(PolicyRejection::TokenEnvelopeExceeded);
    }
    debug_assert!(!grant.is_revoked);
    Ok(())
}

/// Validate a pre-dispatch recheck assertion against `policy`.
pub fn validate_current_assertion(
    current: &WireCurrentAssertion,
    backend: ServingBackend,
    policy: &LiveServingPolicy,
) -> Result<(), PolicyRejection> {
    if !policy.allows_backend(backend) {
        return Err(PolicyRejection::DisallowedBackend);
    }
    if current.is_revoked {
        return Err(PolicyRejection::AssertionRevoked);
    }
    if !is_locality_permitted(policy.privacy, current.locality) {
        return Err(PolicyRejection::PrivacyDenied);
    }
    let Some(now) = current.now_tick else {
        return Err(PolicyRejection::MissingFreshnessTick);
    };
    if now >= current.valid_until_tick {
        return Err(PolicyRejection::StaleAssertion);
    }
    debug_assert!(!current.is_revoked);
    Ok(())
}
