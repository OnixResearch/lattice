//! Live fail-closed Aspen compute allocation client implementing readback
//! (`ComputeAllocationPort`) and lifecycle mutations (`ComputeAllocationLifecyclePort`).

use std::io::Write;

use lattice_core::execution_binding::lifecycle as core_lifecycle;

/// Live Aspen compute allocation port communicating over Unix domain socket,
/// loopback TCP, or bounded Aspen store file with zero silent fallback.
#[derive(Debug, Clone)]
pub struct AspenComputeAllocationPort {
    config: super::AspenPortConfig,
}

impl AspenComputeAllocationPort {
    /// Construct a live port after validating endpoint safety, timeout, and frame ceilings.
    pub fn new(config: super::AspenPortConfig) -> Result<Self, crate::execution_binding::ComputePortIssue> {
        super::validate_endpoint(&config.endpoint)?;
        Ok(Self { config })
    }

    /// The validated configuration of this live Aspen port.
    #[must_use]
    pub const fn config(&self) -> &super::AspenPortConfig {
        &self.config
    }

    fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.config.io_timeout_ms)
    }

    fn exchange(
        &self,
        request: &core_lifecycle::AspenPortRequest,
    ) -> Result<core_lifecycle::AspenPortReply, crate::execution_binding::ComputePortIssue> {
        let frame = lattice_workflow_transport::encode_frame(request, self.config.max_frame_bytes).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                "aspen request frame exceeds ceiling",
            )
        })?;
        let reply_bytes = match &self.config.endpoint {
            #[cfg(unix)]
            super::AspenEndpoint::UnixSocket(path) => self.exchange_unix(path, &frame)?,
            super::AspenEndpoint::LoopbackTcp(addr) => self.exchange_tcp(*addr, &frame)?,
            super::AspenEndpoint::StoreFile(_) => {
                return Err(crate::execution_binding::ComputePortIssue::new(
                    crate::execution_binding::PortIssueKind::Transport,
                    "aspen store file endpoint does not accept live mutations",
                ));
            }
        };
        core_lifecycle::decode_port_reply(&reply_bytes).map_err(|rejection| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                &format!("aspen reply rejected: {rejection:?}"),
            )
        })
    }

    #[cfg(unix)]
    fn exchange_unix(
        &self,
        path: &std::path::Path,
        frame: &[u8],
    ) -> Result<Vec<u8>, crate::execution_binding::ComputePortIssue> {
        super::reject_symlink_path(path)?;
        let mut stream = std::os::unix::net::UnixStream::connect(path).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen unix socket connect failed",
            )
        })?;
        let deadline = self.timeout();
        stream.set_read_timeout(Some(deadline)).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen unix read timeout setup failed",
            )
        })?;
        stream.set_write_timeout(Some(deadline)).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen unix write timeout setup failed",
            )
        })?;
        send_and_receive(&mut stream, frame, self.config.max_frame_bytes)
    }

    fn exchange_tcp(
        &self,
        addr: std::net::SocketAddr,
        frame: &[u8],
    ) -> Result<Vec<u8>, crate::execution_binding::ComputePortIssue> {
        if !addr.ip().is_loopback() {
            return Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen TCP endpoint must be loopback",
            ));
        }
        let deadline = self.timeout();
        let mut stream = std::net::TcpStream::connect_timeout(&addr, deadline).map_err(map_connect_error)?;
        stream.set_read_timeout(Some(deadline)).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen TCP read timeout setup failed",
            )
        })?;
        stream.set_write_timeout(Some(deadline)).map_err(|_| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::Transport,
                "aspen TCP write timeout setup failed",
            )
        })?;
        send_and_receive(&mut stream, frame, self.config.max_frame_bytes)
    }

    fn observe_store_file(
        &self,
        path: &std::path::Path,
        query: &crate::execution_binding::AllocationQuery,
    ) -> Result<crate::execution_binding::AllocationReply, crate::execution_binding::ComputePortIssue> {
        let bytes = super::read_bounded_regular_file(path, lattice_core::execution_binding::MAX_OBSERVATION_BYTES)?;
        let observation =
            lattice_core::execution_binding::validation::decode_observation(&bytes).map_err(|reason| {
                crate::execution_binding::ComputePortIssue::new(
                    crate::execution_binding::PortIssueKind::MalformedReply,
                    &format!("aspen store observation invalid: {reason:?}"),
                )
            })?;
        let expected = core_lifecycle::ExpectedIdentity {
            allocation_id: &query.allocation_id,
            host_id: &query.host_id,
            consumer_id: &query.consumer_id,
            attempt_id: &query.attempt_id,
        };
        if core_lifecycle::verify_observation_matches(&observation, expected).is_err() {
            return Ok(crate::execution_binding::AllocationReply::NotFound);
        }
        Ok(crate::execution_binding::AllocationReply::Observed(Box::new(observation)))
    }
}

impl crate::execution_binding::ComputeAllocationPort for AspenComputeAllocationPort {
    fn observe_allocation(
        &mut self,
        query: &crate::execution_binding::AllocationQuery,
    ) -> Result<crate::execution_binding::AllocationReply, crate::execution_binding::ComputePortIssue> {
        let request = core_lifecycle::ObserveAllocationRequest {
            schema: lattice_core::execution_binding::model::RESERVATION_SCHEMA.to_owned(),
            allocation_id: query.allocation_id.clone(),
            host_id: query.host_id.clone(),
            consumer_id: query.consumer_id.clone(),
            attempt_id: query.attempt_id.clone(),
        };
        core_lifecycle::validate_observe_request(&request).map_err(|rejection| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                &format!("invalid observe query: {rejection:?}"),
            )
        })?;
        if let super::AspenEndpoint::StoreFile(path) = &self.config.endpoint {
            return self.observe_store_file(path, query);
        }
        let expected = core_lifecycle::ExpectedIdentity {
            allocation_id: &query.allocation_id,
            host_id: &query.host_id,
            consumer_id: &query.consumer_id,
            attempt_id: &query.attempt_id,
        };
        match self.exchange(&core_lifecycle::AspenPortRequest::Observe(request))? {
            core_lifecycle::AspenPortReply::Observed { observation } => {
                core_lifecycle::verify_observation_matches(&observation, expected).map_err(|rejection| {
                    crate::execution_binding::ComputePortIssue::new(
                        crate::execution_binding::PortIssueKind::MalformedReply,
                        &format!("aspen observation identity mismatch: {rejection:?}"),
                    )
                })?;
                Ok(crate::execution_binding::AllocationReply::Observed(observation))
            }
            core_lifecycle::AspenPortReply::NotFound {} => Ok(crate::execution_binding::AllocationReply::NotFound),
            core_lifecycle::AspenPortReply::Unavailable { .. } => {
                Ok(crate::execution_binding::AllocationReply::Unavailable {
                    reason: crate::execution_binding::PortUnavailableReason::ProviderReportedUnavailable,
                })
            }
            core_lifecycle::AspenPortReply::Reserved { .. }
            | core_lifecycle::AspenPortReply::Renewed { .. }
            | core_lifecycle::AspenPortReply::Released { .. }
            | core_lifecycle::AspenPortReply::Rejected { .. } => Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                "aspen observe received unexpected lifecycle reply variant",
            )),
        }
    }
}

impl crate::execution_binding::ComputeAllocationLifecyclePort for AspenComputeAllocationPort {
    fn reserve_allocation(
        &mut self,
        request: &core_lifecycle::ReserveAllocationRequest,
    ) -> Result<super::AllocationLifecycleReply, crate::execution_binding::ComputePortIssue> {
        core_lifecycle::validate_reserve_request(request).map_err(|rejection| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                &format!("invalid reserve request: {rejection:?}"),
            )
        })?;
        let expected = core_lifecycle::ExpectedIdentity {
            allocation_id: &request.allocation_id,
            host_id: &request.host_id,
            consumer_id: &request.consumer_id,
            attempt_id: &request.attempt_id,
        };
        match self.exchange(&core_lifecycle::AspenPortRequest::Reserve(request.clone()))? {
            core_lifecycle::AspenPortReply::Reserved { observation } => {
                core_lifecycle::verify_observation_matches(&observation, expected).map_err(|rejection| {
                    crate::execution_binding::ComputePortIssue::new(
                        crate::execution_binding::PortIssueKind::MalformedReply,
                        &format!("reserved observation identity mismatch: {rejection:?}"),
                    )
                })?;
                Ok(super::AllocationLifecycleReply::Active(observation))
            }
            core_lifecycle::AspenPortReply::Rejected { reason, detail } => {
                Ok(super::AllocationLifecycleReply::Rejected { reason, detail })
            }
            core_lifecycle::AspenPortReply::Unavailable { .. } => Ok(super::AllocationLifecycleReply::Unavailable {
                reason: crate::execution_binding::PortUnavailableReason::ProviderReportedUnavailable,
            }),
            core_lifecycle::AspenPortReply::Observed { .. }
            | core_lifecycle::AspenPortReply::Renewed { .. }
            | core_lifecycle::AspenPortReply::Released { .. }
            | core_lifecycle::AspenPortReply::NotFound {} => Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                "aspen reserve received unexpected reply variant",
            )),
        }
    }

    fn renew_allocation(
        &mut self,
        request: &core_lifecycle::RenewAllocationRequest,
    ) -> Result<super::AllocationLifecycleReply, crate::execution_binding::ComputePortIssue> {
        core_lifecycle::validate_renew_request(request).map_err(|rejection| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                &format!("invalid renew request: {rejection:?}"),
            )
        })?;
        let expected = core_lifecycle::ExpectedIdentity {
            allocation_id: &request.allocation_id,
            host_id: &request.host_id,
            consumer_id: &request.consumer_id,
            attempt_id: &request.attempt_id,
        };
        match self.exchange(&core_lifecycle::AspenPortRequest::Renew(request.clone()))? {
            core_lifecycle::AspenPortReply::Renewed { observation } => {
                core_lifecycle::verify_observation_matches(&observation, expected).map_err(|rejection| {
                    crate::execution_binding::ComputePortIssue::new(
                        crate::execution_binding::PortIssueKind::MalformedReply,
                        &format!("renewed observation identity mismatch: {rejection:?}"),
                    )
                })?;
                Ok(super::AllocationLifecycleReply::Active(observation))
            }
            core_lifecycle::AspenPortReply::Rejected { reason, detail } => {
                Ok(super::AllocationLifecycleReply::Rejected { reason, detail })
            }
            core_lifecycle::AspenPortReply::Unavailable { .. } => Ok(super::AllocationLifecycleReply::Unavailable {
                reason: crate::execution_binding::PortUnavailableReason::ProviderReportedUnavailable,
            }),
            core_lifecycle::AspenPortReply::Observed { .. }
            | core_lifecycle::AspenPortReply::Reserved { .. }
            | core_lifecycle::AspenPortReply::Released { .. }
            | core_lifecycle::AspenPortReply::NotFound {} => Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                "aspen renew received unexpected reply variant",
            )),
        }
    }

    fn release_allocation(
        &mut self,
        request: &core_lifecycle::ReleaseAllocationRequest,
    ) -> Result<super::AllocationLifecycleReply, crate::execution_binding::ComputePortIssue> {
        core_lifecycle::validate_release_request(request).map_err(|rejection| {
            crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                &format!("invalid release request: {rejection:?}"),
            )
        })?;
        let expected = core_lifecycle::ExpectedIdentity {
            allocation_id: &request.allocation_id,
            host_id: &request.host_id,
            consumer_id: &request.consumer_id,
            attempt_id: &request.attempt_id,
        };
        match self.exchange(&core_lifecycle::AspenPortRequest::Release(request.clone()))? {
            core_lifecycle::AspenPortReply::Released { observation } => {
                core_lifecycle::verify_observation_matches(&observation, expected).map_err(|rejection| {
                    crate::execution_binding::ComputePortIssue::new(
                        crate::execution_binding::PortIssueKind::MalformedReply,
                        &format!("released observation identity mismatch: {rejection:?}"),
                    )
                })?;
                Ok(super::AllocationLifecycleReply::Released(observation))
            }
            core_lifecycle::AspenPortReply::Rejected { reason, detail } => {
                Ok(super::AllocationLifecycleReply::Rejected { reason, detail })
            }
            core_lifecycle::AspenPortReply::Unavailable { .. } => Ok(super::AllocationLifecycleReply::Unavailable {
                reason: crate::execution_binding::PortUnavailableReason::ProviderReportedUnavailable,
            }),
            core_lifecycle::AspenPortReply::Observed { .. }
            | core_lifecycle::AspenPortReply::Reserved { .. }
            | core_lifecycle::AspenPortReply::Renewed { .. }
            | core_lifecycle::AspenPortReply::NotFound {} => Err(crate::execution_binding::ComputePortIssue::new(
                crate::execution_binding::PortIssueKind::MalformedReply,
                "aspen release received unexpected reply variant",
            )),
        }
    }
}

fn send_and_receive<S: std::io::Read + Write>(
    stream: &mut S,
    frame: &[u8],
    max_frame_bytes: u32,
) -> Result<Vec<u8>, crate::execution_binding::ComputePortIssue> {
    lattice_workflow_transport::write_frame(stream, frame).map_err(|_| {
        crate::execution_binding::ComputePortIssue::new(
            crate::execution_binding::PortIssueKind::Transport,
            "aspen request frame write failed",
        )
    })?;
    stream.flush().map_err(|_| {
        crate::execution_binding::ComputePortIssue::new(
            crate::execution_binding::PortIssueKind::Transport,
            "aspen request frame flush failed",
        )
    })?;
    lattice_workflow_transport::read_frame(stream, max_frame_bytes).map_err(|failure| match failure {
        lattice_workflow_transport::FrameFailure::TooLarge
        | lattice_workflow_transport::FrameFailure::InvalidLength
        | lattice_workflow_transport::FrameFailure::Encoding => crate::execution_binding::ComputePortIssue::new(
            crate::execution_binding::PortIssueKind::MalformedReply,
            "aspen reply frame exceeded bounds or was malformed",
        ),
        lattice_workflow_transport::FrameFailure::InputEnded
        | lattice_workflow_transport::FrameFailure::ReadFailed
        | lattice_workflow_transport::FrameFailure::WriteFailed => crate::execution_binding::ComputePortIssue::new(
            crate::execution_binding::PortIssueKind::Transport,
            "aspen reply frame read failed",
        ),
    })
}

fn map_connect_error(error: std::io::Error) -> crate::execution_binding::ComputePortIssue {
    let kind = if error.kind() == std::io::ErrorKind::TimedOut {
        crate::execution_binding::PortIssueKind::Timeout
    } else {
        crate::execution_binding::PortIssueKind::Transport
    };
    crate::execution_binding::ComputePortIssue::new(kind, "aspen TCP connect failed")
}
