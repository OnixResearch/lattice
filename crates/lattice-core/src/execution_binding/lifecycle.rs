//! Pure wire DTOs and fail-closed validation for live Aspen compute
//! allocation lifecycle operations (`observe`, `reserve`, `renew`, `release`)
//! over `molten.compute.reservation.v1` and `molten.compute.offer.v1`.

/// Protocol schema for live Aspen compute allocation port exchanges.
pub const ASPEN_PORT_SCHEMA: &str = "aspen.compute-allocation-port.v1";
/// Maximum wire frame payload size in bytes for Aspen port exchanges.
pub const MAX_LIFECYCLE_FRAME_BYTES: u32 = 65_536;
/// Maximum detail message length in bytes.
pub const MAX_DETAIL_BYTES: usize = 256;

/// Readback query for one declared compute allocation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserveAllocationRequest {
    pub schema: String,
    pub allocation_id: String,
    pub host_id: String,
    pub consumer_id: String,
    pub attempt_id: String,
}

/// Request to reserve compute capacity against an Aspen host offer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReserveAllocationRequest {
    pub schema: String,
    pub offer_schema: String,
    pub allocation_id: String,
    pub host_id: String,
    pub consumer_id: String,
    pub operation_id: String,
    pub attempt_id: String,
    pub view_id: String,
    pub grant_ref: String,
    pub offer_revision: u64,
    pub topology_generation: u64,
    pub owner_generation: u64,
    pub granularity: super::model::Granularity,
    pub kind: super::model::AllocationKind,
    pub enforcement: super::model::Enforcement,
    pub lease_ticks: u64,
    pub claims: Vec<super::model::Claim>,
    pub authority_ids: Vec<String>,
    pub serving_allocation_id: Option<String>,
}

/// Request to extend an active compute allocation lease by logical ticks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewAllocationRequest {
    pub schema: String,
    pub allocation_id: String,
    pub host_id: String,
    pub consumer_id: String,
    pub attempt_id: String,
    pub expected_owner_generation: u64,
    pub additional_lease_ticks: u64,
}

/// Request to release an active compute allocation cleanly.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseAllocationRequest {
    pub schema: String,
    pub allocation_id: String,
    pub host_id: String,
    pub consumer_id: String,
    pub attempt_id: String,
    pub expected_owner_generation: u64,
    pub reason: String,
}

/// Framed request envelope sent to a live Aspen compute allocation server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum AspenPortRequest {
    Observe(ObserveAllocationRequest),
    Reserve(ReserveAllocationRequest),
    Renew(RenewAllocationRequest),
    Release(ReleaseAllocationRequest),
}

/// Typed provider rejection for a compute allocation lifecycle mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationRejection {
    Oversubscribed,
    Expired,
    StaleOwnerGeneration,
    NotFound,
    AlreadyExists,
    InvalidRequest,
    HostUnavailable,
    SchemaMismatch,
}

/// Framed reply envelope returned by a live Aspen compute allocation server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum AspenPortReply {
    Observed {
        observation: Box<super::model::ComputeAllocationObservation>,
    },
    Reserved {
        observation: Box<super::model::ComputeAllocationObservation>,
    },
    Renewed {
        observation: Box<super::model::ComputeAllocationObservation>,
    },
    Released {
        observation: Box<super::model::ComputeAllocationObservation>,
    },
    NotFound {},
    Rejected {
        reason: MutationRejection,
        detail: String,
    },
    Unavailable {
        detail: String,
    },
}

/// Expected identity tuple an observation reply must match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedIdentity<'a> {
    pub allocation_id: &'a str,
    pub host_id: &'a str,
    pub consumer_id: &'a str,
    pub attempt_id: &'a str,
}

/// Validate an observe request before transmission.
pub fn validate_observe_request(
    request: &ObserveAllocationRequest,
) -> Result<(), super::validation::ObservationRejection> {
    require(
        request.schema == super::model::RESERVATION_SCHEMA,
        super::validation::ObservationRejection::ProducerLabel { field: "schema" },
    )?;
    validate_identity_tokens(ExpectedIdentity {
        allocation_id: &request.allocation_id,
        host_id: &request.host_id,
        consumer_id: &request.consumer_id,
        attempt_id: &request.attempt_id,
    })
}

/// Validate a reserve request before transmission.
pub fn validate_reserve_request(
    request: &ReserveAllocationRequest,
) -> Result<(), super::validation::ObservationRejection> {
    require(
        request.schema == super::model::RESERVATION_SCHEMA,
        super::validation::ObservationRejection::ProducerLabel { field: "schema" },
    )?;
    require(
        request.offer_schema == super::model::OFFER_SCHEMA,
        super::validation::ObservationRejection::ProducerLabel { field: "offer_schema" },
    )?;
    validate_identity_tokens(ExpectedIdentity {
        allocation_id: &request.allocation_id,
        host_id: &request.host_id,
        consumer_id: &request.consumer_id,
        attempt_id: &request.attempt_id,
    })?;
    for (value, field) in [(&request.operation_id, "operation_id"), (&request.view_id, "view_id")] {
        require(super::is_token(value), super::validation::ObservationRejection::Token { field })?;
    }
    require(
        request.serving_allocation_id.as_deref().is_none_or(super::is_token),
        super::validation::ObservationRejection::Token {
            field: "serving_allocation_id",
        },
    )?;
    require(super::is_reference(&request.grant_ref), super::validation::ObservationRejection::Reference {
        field: "grant_ref",
    })?;
    require(
        request.allocation_id == request.operation_id,
        super::validation::ObservationRejection::IdNotOperation,
    )?;
    validate_reserve_bounds(request)
}

fn validate_reserve_bounds(request: &ReserveAllocationRequest) -> Result<(), super::validation::ObservationRejection> {
    for (value, field) in [
        (request.offer_revision, "offer_revision"),
        (request.topology_generation, "topology_generation"),
        (request.owner_generation, "owner_generation"),
        (request.lease_ticks, "lease_ticks"),
    ] {
        require(value > 0, super::validation::ObservationRejection::Zero { field })?;
    }
    let is_bounded = (1..=super::MAX_ITEMS).contains(&request.claims.len());
    require(is_bounded, super::validation::ObservationRejection::Bound { field: "claims" })?;
    require(
        request.authority_ids.len() == request.claims.len(),
        super::validation::ObservationRejection::AuthorityCount,
    )?;
    require(
        request.authority_ids.iter().all(|id| super::is_token(id)),
        super::validation::ObservationRejection::Token { field: "authority_ids" },
    )?;
    require(
        request.claims.iter().all(|claim| super::is_token(&claim.pool_id)),
        super::validation::ObservationRejection::Token { field: "pool_id" },
    )?;
    require(
        super::is_distinct(request.claims.iter().map(|claim| claim.pool_id.as_str())),
        super::validation::ObservationRejection::RepeatedPool,
    )?;
    require(
        request.claims.iter().all(|claim| claim.quantity > 0),
        super::validation::ObservationRejection::Zero { field: "quantity" },
    )?;
    let is_serving = request.kind == super::model::AllocationKind::ServingDeployment;
    require(
        !is_serving || request.serving_allocation_id.is_none(),
        super::validation::ObservationRejection::ServingReferencesServing,
    )
}

/// Validate a renew request before transmission.
pub fn validate_renew_request(request: &RenewAllocationRequest) -> Result<(), super::validation::ObservationRejection> {
    require(
        request.schema == super::model::RESERVATION_SCHEMA,
        super::validation::ObservationRejection::ProducerLabel { field: "schema" },
    )?;
    validate_identity_tokens(ExpectedIdentity {
        allocation_id: &request.allocation_id,
        host_id: &request.host_id,
        consumer_id: &request.consumer_id,
        attempt_id: &request.attempt_id,
    })?;
    require(request.expected_owner_generation > 0, super::validation::ObservationRejection::Zero {
        field: "expected_owner_generation",
    })?;
    require(request.additional_lease_ticks > 0, super::validation::ObservationRejection::Zero {
        field: "additional_lease_ticks",
    })
}

/// Validate a release request before transmission.
pub fn validate_release_request(
    request: &ReleaseAllocationRequest,
) -> Result<(), super::validation::ObservationRejection> {
    require(
        request.schema == super::model::RESERVATION_SCHEMA,
        super::validation::ObservationRejection::ProducerLabel { field: "schema" },
    )?;
    validate_identity_tokens(ExpectedIdentity {
        allocation_id: &request.allocation_id,
        host_id: &request.host_id,
        consumer_id: &request.consumer_id,
        attempt_id: &request.attempt_id,
    })?;
    require(request.expected_owner_generation > 0, super::validation::ObservationRejection::Zero {
        field: "expected_owner_generation",
    })?;
    require(super::is_token(&request.reason), super::validation::ObservationRejection::Token { field: "reason" })
}

/// Decode and fail-closed validate one bounded reply frame from an Aspen server.
pub fn decode_port_reply(bytes: &[u8]) -> Result<AspenPortReply, super::validation::ObservationRejection> {
    let is_bounded = u64::try_from(bytes.len()).is_ok_and(|length_bytes| length_bytes <= super::MAX_OBSERVATION_BYTES);
    require(is_bounded, super::validation::ObservationRejection::Oversized)?;
    let reply: AspenPortReply =
        serde_json::from_slice(bytes).map_err(|_| super::validation::ObservationRejection::Malformed)?;
    validate_port_reply(&reply)?;
    Ok(reply)
}

/// Validate the internal invariants of a decoded Aspen port reply.
pub fn validate_port_reply(reply: &AspenPortReply) -> Result<(), super::validation::ObservationRejection> {
    match reply {
        AspenPortReply::Observed { observation } => super::validation::validate_observation(observation),
        AspenPortReply::Reserved { observation } | AspenPortReply::Renewed { observation } => {
            super::validation::validate_observation(observation)?;
            require(
                observation.allocation.status == super::model::ReservationStatus::Active,
                super::validation::ObservationRejection::ActivationEvidence,
            )?;
            require(!is_observation_expired(observation), super::validation::ObservationRejection::Bound {
                field: "valid_until",
            })
        }
        AspenPortReply::Released { observation } => {
            super::validation::validate_observation(observation)?;
            require(
                observation.allocation.status == super::model::ReservationStatus::Released,
                super::validation::ObservationRejection::ReadbackRow { field: "status" },
            )
        }
        AspenPortReply::NotFound {} => Ok(()),
        AspenPortReply::Rejected { detail, .. } | AspenPortReply::Unavailable { detail } => {
            require(detail.len() <= MAX_DETAIL_BYTES, super::validation::ObservationRejection::Bound {
                field: "detail",
            })
        }
    }
}

/// Ensure an observed/mutated allocation matches the exact requested identity tuple.
pub fn verify_observation_matches(
    observation: &super::model::ComputeAllocationObservation,
    expected: ExpectedIdentity<'_>,
) -> Result<(), super::validation::ObservationRejection> {
    let alloc = &observation.allocation;
    for (is_match, field) in [
        (alloc.id == expected.allocation_id, "id"),
        (alloc.host_id == expected.host_id, "host_id"),
        (alloc.consumer_id == expected.consumer_id, "consumer_id"),
        (alloc.attempt_id == expected.attempt_id, "attempt_id"),
    ] {
        require(is_match, super::validation::ObservationRejection::ReadbackRow { field })?;
    }
    debug_assert_eq!(alloc.id, expected.allocation_id);
    debug_assert_eq!(alloc.host_id, expected.host_id);
    Ok(())
}

/// Whether the provider's logical clock has reached or passed the allocation's expiry.
/// Fails closed (`true`) when `provider_logical_now` is absent.
#[must_use]
pub const fn is_observation_expired(observation: &super::model::ComputeAllocationObservation) -> bool {
    match observation.port.provider_logical_now {
        Some(now_tick) => now_tick >= observation.allocation.valid_until,
        None => true,
    }
}

fn validate_identity_tokens(identity: ExpectedIdentity<'_>) -> Result<(), super::validation::ObservationRejection> {
    for (value, field) in [
        (identity.allocation_id, "allocation_id"),
        (identity.host_id, "host_id"),
        (identity.consumer_id, "consumer_id"),
        (identity.attempt_id, "attempt_id"),
    ] {
        require(super::is_token(value), super::validation::ObservationRejection::Token { field })?;
    }
    Ok(())
}

fn require(
    condition: bool,
    rejection: super::validation::ObservationRejection,
) -> Result<(), super::validation::ObservationRejection> {
    if condition { Ok(()) } else { Err(rejection) }
}
