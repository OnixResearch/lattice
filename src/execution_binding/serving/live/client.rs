//! Live `OwnerPort` implementation reading `lattice.serving-binding.v1`
//! assertions over Unix or loopback TCP sockets with fail-closed privacy-band,
//! token-envelope, revocation, and freshness enforcement.

use std::io::Write;

use lattice_core::execution_binding::serving::live as core_live;

/// Live fail-closed serving-owner port returning
/// [`crate::execution_binding::serving::PortProvenance::Embedder`].
#[derive(Debug, Clone)]
pub struct LiveServingOwnerPort {
    config: super::LiveServingConfig,
}

impl LiveServingOwnerPort {
    /// Construct a validated live serving-owner port.
    pub fn new(config: super::LiveServingConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self { config })
    }

    /// Validated configuration of this port.
    #[must_use]
    pub const fn config(&self) -> &super::LiveServingConfig {
        &self.config
    }

    fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.config.io_timeout_ms)
    }

    fn exchange(&self, request: &core_live::LiveServingRequest) -> Result<core_live::LiveServingReply, TransportError> {
        let frame = lattice_workflow_transport::encode_frame(request, self.config.max_frame_bytes)
            .map_err(|_| TransportError::PortIssue)?;
        let reply_bytes = match &self.config.endpoint {
            #[cfg(unix)]
            super::ServingEndpoint::UnixSocket(path) => self.exchange_unix(path, &frame)?,
            super::ServingEndpoint::LoopbackTcp(addr) => self.exchange_tcp(*addr, &frame)?,
        };
        core_live::decode_serving_reply(&reply_bytes).map_err(|_| TransportError::PortIssue)
    }

    #[cfg(unix)]
    fn exchange_unix(&self, path: &std::path::Path, frame: &[u8]) -> Result<Vec<u8>, TransportError> {
        super::reject_symlink_path(path).map_err(|_| TransportError::PortIssue)?;
        let mut stream = std::os::unix::net::UnixStream::connect(path).map_err(|_| TransportError::Unavailable)?;
        let deadline = self.timeout();
        stream.set_read_timeout(Some(deadline)).map_err(|_| TransportError::PortIssue)?;
        stream.set_write_timeout(Some(deadline)).map_err(|_| TransportError::PortIssue)?;
        send_and_receive(&mut stream, frame, self.config.max_frame_bytes)
    }

    fn exchange_tcp(&self, addr: std::net::SocketAddr, frame: &[u8]) -> Result<Vec<u8>, TransportError> {
        if !addr.ip().is_loopback() {
            return Err(TransportError::PortIssue);
        }
        let deadline = self.timeout();
        let mut stream =
            std::net::TcpStream::connect_timeout(&addr, deadline).map_err(|_| TransportError::Unavailable)?;
        stream.set_read_timeout(Some(deadline)).map_err(|_| TransportError::PortIssue)?;
        stream.set_write_timeout(Some(deadline)).map_err(|_| TransportError::PortIssue)?;
        send_and_receive(&mut stream, frame, self.config.max_frame_bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportError {
    Unavailable,
    PortIssue,
}

impl crate::execution_binding::serving::OwnerPort for LiveServingOwnerPort {
    fn observe_snapshot(
        &mut self,
        query: &crate::execution_binding::serving::SnapshotQuery,
    ) -> crate::execution_binding::serving::SnapshotReply {
        let request = core_live::LiveServingRequest::ObserveSnapshot {
            schema: lattice_core::execution_binding::serving::DECLARATION_SCHEMA.to_owned(),
            attempt_id: query.attempt_id.clone(),
            route_name: query.route_name.clone(),
            service_id: query.service_id.clone(),
        };
        let reply = match self.exchange(&request) {
            Ok(reply) => reply,
            Err(TransportError::Unavailable) => return crate::execution_binding::serving::SnapshotReply::Unavailable,
            Err(TransportError::PortIssue) => return crate::execution_binding::serving::SnapshotReply::PortIssue,
        };
        let core_live::LiveServingReply::Snapshot(wire_snapshot) = reply else {
            return match reply {
                core_live::LiveServingReply::Unavailable { .. } => {
                    crate::execution_binding::serving::SnapshotReply::Unavailable
                }
                core_live::LiveServingReply::Snapshot(_)
                | core_live::LiveServingReply::Admit { .. }
                | core_live::LiveServingReply::Recheck { .. } => {
                    crate::execution_binding::serving::SnapshotReply::PortIssue
                }
            };
        };
        let Ok(now_tick) = core_live::validate_snapshot_assertion(&wire_snapshot, &self.config.policy) else {
            return crate::execution_binding::serving::SnapshotReply::PortIssue;
        };
        match build_availability_snapshot(&wire_snapshot) {
            Some(snapshot) => crate::execution_binding::serving::SnapshotReply::Observed {
                snapshot: Box::new(snapshot),
                now_tick: Some(now_tick),
            },
            None => crate::execution_binding::serving::SnapshotReply::PortIssue,
        }
    }

    fn admit_request(
        &mut self,
        query: &animus_adapters::serving::AdmissionQuery,
    ) -> animus_adapters::serving::OwnerReply {
        let (input_tokens, output_tokens) = query.tokens();
        if !self.config.policy.token_envelope.admits(input_tokens, output_tokens) {
            return animus_adapters::serving::OwnerReply::Rejected(
                animus_adapters::serving::OwnerRejection::PolicyDenied,
            );
        }
        let replica = match query.selected_replica() {
            animus_adapters::serving::ReplicaFact::Observed(token) => Some(token.as_str().to_owned()),
            animus_adapters::serving::ReplicaFact::Unknown => None,
        };
        let deployment = query.deployment();
        let request = core_live::LiveServingRequest::AdmitRequest {
            schema: lattice_core::execution_binding::serving::DECLARATION_SCHEMA.to_owned(),
            request_id: query.request_id().to_owned(),
            service_id: deployment.service_id().to_owned(),
            deployment_id: deployment.deployment_id().to_owned(),
            deployment_generation: deployment.deployment_generation(),
            model_id: query.model().model_id().to_owned(),
            configuration_ref: query.model().configuration_ref().to_owned(),
            input_tokens,
            output_tokens,
            replica,
            policy_generation: query.policy_generation(),
        };
        let reply = match self.exchange(&request) {
            Ok(reply) => reply,
            Err(TransportError::Unavailable) => return animus_adapters::serving::OwnerReply::Unavailable,
            Err(TransportError::PortIssue) => return animus_adapters::serving::OwnerReply::PortIssue,
        };
        let core_live::LiveServingReply::Admit {
            schema,
            backend,
            decision,
        } = reply
        else {
            return match reply {
                core_live::LiveServingReply::Unavailable { .. } => animus_adapters::serving::OwnerReply::Unavailable,
                core_live::LiveServingReply::Snapshot(_)
                | core_live::LiveServingReply::Admit { .. }
                | core_live::LiveServingReply::Recheck { .. } => animus_adapters::serving::OwnerReply::PortIssue,
            };
        };
        if schema != lattice_core::execution_binding::serving::DECLARATION_SCHEMA
            || !self.config.policy.allows_backend(backend)
        {
            return animus_adapters::serving::OwnerReply::PortIssue;
        }
        evaluate_admit_decision(decision, backend, &self.config.policy, query.tokens())
    }

    fn recheck(
        &mut self,
        query: &animus_adapters::serving::AdmissionQuery,
    ) -> crate::execution_binding::serving::Current {
        let deployment = query.deployment();
        let request = core_live::LiveServingRequest::Recheck {
            schema: lattice_core::execution_binding::serving::DECLARATION_SCHEMA.to_owned(),
            request_id: query.request_id().to_owned(),
            service_id: deployment.service_id().to_owned(),
            deployment_id: deployment.deployment_id().to_owned(),
            deployment_generation: deployment.deployment_generation(),
            model_id: query.model().model_id().to_owned(),
            configuration_ref: query.model().configuration_ref().to_owned(),
            policy_generation: query.policy_generation(),
        };
        let reply = match self.exchange(&request) {
            Ok(reply) => reply,
            Err(TransportError::Unavailable) => return crate::execution_binding::serving::Current::Unavailable,
            Err(TransportError::PortIssue) => return crate::execution_binding::serving::Current::PortIssue,
        };
        let core_live::LiveServingReply::Recheck {
            schema,
            backend,
            current,
        } = reply
        else {
            return match reply {
                core_live::LiveServingReply::Unavailable { .. } => {
                    crate::execution_binding::serving::Current::Unavailable
                }
                core_live::LiveServingReply::Snapshot(_)
                | core_live::LiveServingReply::Admit { .. }
                | core_live::LiveServingReply::Recheck { .. } => crate::execution_binding::serving::Current::PortIssue,
            };
        };
        if schema != lattice_core::execution_binding::serving::DECLARATION_SCHEMA {
            return crate::execution_binding::serving::Current::PortIssue;
        }
        if core_live::validate_current_assertion(&current, backend, &self.config.policy).is_err() {
            return crate::execution_binding::serving::Current::PortIssue;
        }
        crate::execution_binding::serving::Current::Observed(Box::new(
            crate::execution_binding::serving::CurrentFacts {
                service_id: current.service_id,
                endpoint_identity: current.endpoint_identity,
                deployment_id: current.deployment_id,
                deployment_generation: current.deployment_generation,
                model_id: current.model_id,
                configuration_ref: current.configuration_ref,
                readiness: super::to_readiness(current.readiness),
                admission_epoch: current.admission_epoch,
                now_tick: current.now_tick,
                policy_generation: current.policy_generation,
            },
        ))
    }

    fn provenance(&self) -> crate::execution_binding::serving::PortProvenance {
        crate::execution_binding::serving::PortProvenance::Embedder
    }
}

fn evaluate_admit_decision(
    decision: core_live::WireAdmitDecision,
    backend: core_live::ServingBackend,
    policy: &core_live::LiveServingPolicy,
    requested_tokens: (u32, u32),
) -> animus_adapters::serving::OwnerReply {
    match decision {
        core_live::WireAdmitDecision::Unavailable {} => animus_adapters::serving::OwnerReply::Unavailable,
        core_live::WireAdmitDecision::Rejected { reason } => {
            animus_adapters::serving::OwnerReply::Rejected(super::to_owner_rejection(reason))
        }
        core_live::WireAdmitDecision::Granted(grant) => {
            match core_live::validate_grant_assertion(&grant, backend, policy, requested_tokens) {
                Ok(()) => {}
                Err(core_live::PolicyRejection::PrivacyDenied | core_live::PolicyRejection::TokenEnvelopeExceeded) => {
                    return animus_adapters::serving::OwnerReply::Rejected(
                        animus_adapters::serving::OwnerRejection::PolicyDenied,
                    );
                }
                Err(_) => return animus_adapters::serving::OwnerReply::PortIssue,
            }
            let draft = animus_adapters::serving::GrantDraft {
                grant_ref: &grant.grant_ref,
                request_id: &grant.request_id,
                service_id: &grant.service_id,
                deployment_id: &grant.deployment_id,
                deployment_generation: grant.deployment_generation,
                model_id: &grant.model_id,
                configuration_ref: &grant.configuration_ref,
                admission_epoch: grant.admission_epoch,
                issued_tick: grant.issued_tick,
                valid_until_tick: grant.valid_until_tick,
                replica: grant.replica.as_deref(),
                policy_generation: grant.policy_generation,
            };
            animus_adapters::serving::Grant::new(&draft)
                .map_or(animus_adapters::serving::OwnerReply::PortIssue, animus_adapters::serving::OwnerReply::granted)
        }
    }
}

fn build_availability_snapshot(
    wire: &core_live::WireSnapshotAssertion,
) -> Option<animus_adapters::serving::AvailabilitySnapshot> {
    let mut capacity_lists: Vec<Vec<animus_adapters::serving::CapacityDraft>> = Vec::with_capacity(wire.services.len());
    for service in &wire.services {
        let entries = service
            .capacity
            .iter()
            .map(|entry| animus_adapters::serving::CapacityDraft {
                kind: super::to_capacity_kind(entry.kind),
                unit: super::to_capacity_unit(entry.unit),
                scope: super::to_capacity_scope(entry.scope),
                origin: super::to_capacity_origin(entry.origin),
                value: entry
                    .value
                    .map_or(animus_adapters::serving::Counter::Unknown, animus_adapters::serving::Counter::Known),
                observed_tick: entry.observed_tick,
                valid_until_tick: entry.valid_until_tick,
            })
            .collect();
        capacity_lists.push(entries);
    }
    let mut service_drafts = Vec::with_capacity(wire.services.len());
    for (service, capacities) in wire.services.iter().zip(capacity_lists.iter()) {
        let model = match (service.model_id.as_deref(), service.configuration_ref.as_deref()) {
            (Some(model_id), Some(configuration_ref)) => Some(animus_adapters::serving::ModelDraft {
                model_id,
                configuration_ref,
                attestation: super::to_attestation(service.attestation),
            }),
            (None, None) => None,
            (Some(_), None) | (None, Some(_)) => return None,
        };
        let envelope = match (service.max_context_tokens, service.max_output_tokens) {
            (Some(max_ctx), Some(max_out)) => Some(animus_adapters::serving::Envelope::new(max_ctx, max_out).ok()?),
            (None, None) => None,
            (Some(_), None) | (None, Some(_)) => return None,
        };
        service_drafts.push(animus_adapters::serving::ServiceDraft {
            service_id: &service.service_id,
            endpoint_identity: &service.endpoint_identity,
            deployment_id: &service.deployment_id,
            deployment_generation: service.deployment_generation,
            locality: super::to_locality(service.locality),
            model,
            readiness: super::to_readiness(service.readiness),
            capabilities: super::to_capabilities(service.capabilities),
            envelope,
            capacity: capacities.as_slice(),
            admission: super::to_admission_offer(service.admission),
            replica: service.replica.as_deref(),
            resource_consumer_ref: service.resource_consumer_ref.as_deref(),
            rollout: None,
        });
    }
    animus_adapters::serving::AvailabilitySnapshot::new(&animus_adapters::serving::SnapshotDraft {
        source_id: &wire.source_id,
        source_generation: wire.source_generation,
        sequence: wire.sequence,
        observed_tick: wire.observed_tick,
        valid_until_tick: wire.valid_until_tick,
        services: &service_drafts,
    })
    .ok()
}

fn send_and_receive<S: std::io::Read + Write>(
    stream: &mut S,
    frame: &[u8],
    max_frame_bytes: u32,
) -> Result<Vec<u8>, TransportError> {
    lattice_workflow_transport::write_frame(stream, frame).map_err(|_| TransportError::PortIssue)?;
    stream.flush().map_err(|_| TransportError::PortIssue)?;
    lattice_workflow_transport::read_frame(stream, max_frame_bytes).map_err(|_| TransportError::PortIssue)
}
