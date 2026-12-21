//! End-to-end client↔server and negative security tests for the live
//! `LatticeGuestReconnectPort` (`lattice.guest-reconnect.v1`) epoch-fenced
//! session handoff transport.

use std::io::Read;
use std::io::Write;

use lattice::guest_reconnect::ConfirmHandoffParams;
use lattice::guest_reconnect::GuestReconnectCoordinator;
use lattice::guest_reconnect::GuestReconnectPort;
use lattice::guest_reconnect::GuestReconnectServer;
use lattice::guest_reconnect::LatticeGuestReconnectPort;
use lattice::guest_reconnect::MAX_FRAME_BYTES;
use lattice::guest_reconnect::ReconnectCommand;
use lattice::guest_reconnect::ReconnectEndpoint;
use lattice::guest_reconnect::ReconnectPortConfig;
use lattice::guest_reconnect::ReconnectReply;
use lattice::guest_reconnect::ReconnectTransportError;
use lattice::guest_reconnect::RegisterSessionParams;
use lattice::guest_reconnect::WireRefusal;
use lattice::guest_reconnect::core::GUEST_RECONNECT_SCHEMA;
use lattice::guest_reconnect::core::ReconnectPhase;
use lattice::guest_reconnect::core::ReconnectRequest;
use lattice::guest_reconnect::core::StreamMessage;
use lattice::guest_reconnect::core::compute_handoff_token;

fn ckpt(ch: char) -> String {
    format!("blake3:{}", ch.to_string().repeat(64))
}

fn stream_msg(sequence: u64, epoch: u64, host_label: &str, payload: &str) -> StreamMessage {
    StreamMessage {
        sequence,
        stream_id: "tool-stream-1".into(),
        epoch,
        host_label: host_label.into(),
        payload: payload.into(),
    }
}

#[cfg(unix)]
#[test]
fn guest_reconnect_live_unix_socket_handoff_epoch_1_to_2_zero_dropped_messages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("reconnect.sock");
    let server = GuestReconnectServer::spawn_unix(sock).expect("spawn reconnect unix server");
    let cfg = ReconnectPortConfig::with_defaults(server.endpoint()).expect("cfg");
    let mut port = LatticeGuestReconnectPort::new(cfg).expect("port");

    // 1. Admit initial epoch 1 on britton-desktop with placement fence 10.
    let initial = match port
        .register_session(&RegisterSessionParams {
            session_id: "sess-live-1".into(),
            attempt_id: "att-live-1".into(),
            guest_id: "guest-ch-01".into(),
            host_label: "britton-desktop".into(),
            placement_fence: 10,
        })
        .expect("register")
    {
        ReconnectReply::Registered { binding } => binding,
        other => panic!("expected Registered, got {other:?}"),
    };
    assert_eq!(initial.epoch, 1);
    assert_eq!(initial.placement_fence, 10);
    assert_eq!(initial.phase, ReconnectPhase::Active);

    // 2. Deliver active tool/workflow stream messages 1 and 2 on epoch 1.
    assert_eq!(
        port.send_stream_frame("sess-live-1", &stream_msg(1, 1, "britton-desktop", "chunk-1"))
            .expect("frame 1"),
        ReconnectReply::Delivered {
            sequence: 1,
            active_epoch: 1,
        }
    );
    assert_eq!(
        port.send_stream_frame("sess-live-1", &stream_msg(2, 1, "britton-desktop", "chunk-2"))
            .expect("frame 2"),
        ReconnectReply::Delivered {
            sequence: 2,
            active_epoch: 1,
        }
    );

    // 3. Begin migration handoff epoch 1 -> 2, fence 10 -> 11 to aspen3 with BLAKE3 handoff token.
    let handoff_req = ReconnectRequest {
        session_id: "sess-live-1".into(),
        attempt_id: "att-live-1".into(),
        guest_id: "guest-ch-01".into(),
        destination_host: "aspen3".into(),
        target_epoch: 2,
        placement_fence: 11,
        checkpoint_digest: ckpt('a'),
    };
    let handoff_token = compute_handoff_token(&initial, &handoff_req);
    let pending = match port.begin_handoff(&handoff_req, &handoff_token).expect("begin handoff") {
        ReconnectReply::HandoffPending { binding } => binding,
        other => panic!("expected HandoffPending, got {other:?}"),
    };
    assert!(matches!(pending.phase, ReconnectPhase::Reconnecting {
        target_epoch: 2,
        target_fence: 11,
        ..
    }));

    // 4. Active stream pauses cleanly: in-flight messages 3, 4, 5 buffer without dropping!
    for (idx, seq) in [3_u64, 4, 5].into_iter().enumerate() {
        let reply = port
            .send_stream_frame("sess-live-1", &stream_msg(seq, 1, "britton-desktop", &format!("inflight-{seq}")))
            .expect("buffered frame");
        assert_eq!(reply, ReconnectReply::Buffered {
            sequence: seq,
            buffered_count: (idx + 1) as u64,
        });
    }

    // 5. Confirm handoff on aspen3 -> resumes at epoch 2, fence 11 and flushes ALL 3 buffered messages!
    let (resumed, flushed) = match port
        .confirm_handoff(&ConfirmHandoffParams {
            session_id: "sess-live-1".into(),
            confirmed_host: "aspen3".into(),
            confirmed_epoch: 2,
            confirmed_fence: 11,
            handoff_token,
        })
        .expect("confirm handoff")
    {
        ReconnectReply::Resumed {
            binding,
            flushed_messages,
        } => (binding, flushed_messages),
        other => panic!("expected Resumed, got {other:?}"),
    };
    assert_eq!(resumed.epoch, 2);
    assert_eq!(resumed.placement_fence, 11);
    assert_eq!(resumed.host_label, "aspen3");
    assert_eq!(resumed.phase, ReconnectPhase::Active);
    assert_ne!(resumed.epoch_receipt, initial.epoch_receipt);
    assert_eq!(flushed.len(), 3, "zero in-flight stream messages may be dropped");
    assert_eq!(flushed.iter().map(|m| m.sequence).collect::<Vec<_>>(), vec![3, 4, 5]);
    assert_eq!(flushed.iter().map(|m| m.payload.as_str()).collect::<Vec<_>>(), vec![
        "inflight-3",
        "inflight-4",
        "inflight-5"
    ]);

    // 6. Active delivery continues seamlessly on destination host aspen3 at epoch 2.
    assert_eq!(
        port.send_stream_frame("sess-live-1", &stream_msg(6, 2, "aspen3", "post-migration-6"))
            .expect("frame 6"),
        ReconnectReply::Delivered {
            sequence: 6,
            active_epoch: 2,
        }
    );

    server.shutdown();
}

#[test]
fn guest_reconnect_rejects_stale_epoch_forged_fence_forged_token_and_replay() {
    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("loopback");
    let server = GuestReconnectServer::spawn_loopback_tcp(bind).expect("spawn tcp");
    let cfg = ReconnectPortConfig::with_defaults(server.endpoint()).expect("cfg");
    let mut port = LatticeGuestReconnectPort::new(cfg).expect("port");

    let initial = match port
        .register_session(&RegisterSessionParams {
            session_id: "sess-sec-1".into(),
            attempt_id: "att-sec-1".into(),
            guest_id: "guest-sec-01".into(),
            host_label: "britton-desktop".into(),
            placement_fence: 10,
        })
        .expect("register")
    {
        ReconnectReply::Registered { binding } => binding,
        other => panic!("expected Registered, got {other:?}"),
    };

    // Valid handoff 1 -> 2 (fence 10 -> 11).
    let req_1_to_2 = ReconnectRequest {
        session_id: "sess-sec-1".into(),
        attempt_id: "att-sec-1".into(),
        guest_id: "guest-sec-01".into(),
        destination_host: "aspen3".into(),
        target_epoch: 2,
        placement_fence: 11,
        checkpoint_digest: ckpt('b'),
    };
    let token_1_to_2 = compute_handoff_token(&initial, &req_1_to_2);

    // Forged BLAKE3 handoff token rejected fail-closed!
    assert_eq!(port.begin_handoff(&req_1_to_2, &ckpt('f')).expect("forged token"), ReconnectReply::Refused {
        refusal: WireRefusal::HandoffTokenMismatch {},
    });

    // Execute legitimate 1 -> 2 handoff.
    assert!(matches!(
        port.begin_handoff(&req_1_to_2, &token_1_to_2).expect("begin"),
        ReconnectReply::HandoffPending { .. }
    ));
    let resumed = match port
        .confirm_handoff(&ConfirmHandoffParams {
            session_id: "sess-sec-1".into(),
            confirmed_host: "aspen3".into(),
            confirmed_epoch: 2,
            confirmed_fence: 11,
            handoff_token: token_1_to_2.clone(),
        })
        .expect("confirm")
    {
        ReconnectReply::Resumed { binding, .. } => binding,
        other => panic!("expected Resumed, got {other:?}"),
    };

    // Stale epoch 1 frame from retired source host rejected!
    assert_eq!(
        port.send_stream_frame("sess-sec-1", &stream_msg(1, 1, "britton-desktop", "stale"))
            .expect("stale frame"),
        ReconnectReply::Refused {
            refusal: WireRefusal::StaleEpoch { expected: 2, got: 1 },
        }
    );

    // Spoofed epoch 2 frame from retired source host rejected!
    assert_eq!(
        port.send_stream_frame("sess-sec-1", &stream_msg(2, 2, "britton-desktop", "spoofed"))
            .expect("host mismatch"),
        ReconnectReply::Refused {
            refusal: WireRefusal::HostMismatch {
                active_host: "aspen3".into(),
                frame_host: "britton-desktop".into(),
            },
        }
    );

    // Replay of consumed handoff token rejected fail-closed!
    assert_eq!(port.begin_handoff(&req_1_to_2, &token_1_to_2).expect("replay"), ReconnectReply::Refused {
        refusal: WireRefusal::ReplayDetected {},
    });

    // Stale epoch 1 reconnect rejected!
    let stale_epoch_req = ReconnectRequest {
        target_epoch: 1,
        placement_fence: 12,
        checkpoint_digest: ckpt('c'),
        ..req_1_to_2.clone()
    };
    let stale_epoch_token = compute_handoff_token(&resumed, &stale_epoch_req);
    assert_eq!(
        port.begin_handoff(&stale_epoch_req, &stale_epoch_token).expect("stale epoch"),
        ReconnectReply::Refused {
            refusal: WireRefusal::StaleEpoch { expected: 3, got: 1 },
        }
    );

    // Forged equal/lower placement fence (11 instead of >11) rejected!
    let forged_fence_req = ReconnectRequest {
        target_epoch: 3,
        placement_fence: 11,
        checkpoint_digest: ckpt('d'),
        ..req_1_to_2.clone()
    };
    let forged_fence_token = compute_handoff_token(&resumed, &forged_fence_req);
    assert_eq!(
        port.begin_handoff(&forged_fence_req, &forged_fence_token).expect("forged fence"),
        ReconnectReply::Refused {
            refusal: WireRefusal::StalePlacementFence { current: 11, got: 11 },
        }
    );

    // Wrong guest_id rejected!
    let wrong_guest_req = ReconnectRequest {
        guest_id: "attacker-guest".into(),
        target_epoch: 3,
        placement_fence: 12,
        checkpoint_digest: ckpt('e'),
        ..req_1_to_2
    };
    let wrong_guest_token = compute_handoff_token(&resumed, &wrong_guest_req);
    assert_eq!(
        port.begin_handoff(&wrong_guest_req, &wrong_guest_token).expect("wrong guest"),
        ReconnectReply::Refused {
            refusal: WireRefusal::IdentityMismatch {
                field: "guest_id".into(),
            },
        }
    );

    server.shutdown();
}

#[test]
fn guest_reconnect_uncertain_locks_session_and_malformed_frames_never_panic() {
    // Non-loopback TCP endpoint refused fail-closed.
    let public_addr: std::net::SocketAddr = "203.0.113.9:4040".parse().expect("addr");
    assert!(ReconnectPortConfig::with_defaults(ReconnectEndpoint::LoopbackTcp(public_addr)).is_err());

    let bind: std::net::SocketAddr = "127.0.0.1:0".parse().expect("loopback");
    let server = GuestReconnectServer::spawn_loopback_tcp(bind).expect("spawn tcp");
    let ReconnectEndpoint::LoopbackTcp(addr) = server.endpoint() else {
        panic!("expected loopback tcp");
    };

    // Send malformed JSON, truncated header, and oversized length prefix -> zero panics!
    {
        let mut raw = std::net::TcpStream::connect(addr).expect("connect raw 1");
        let garbage = b"{{{bad json";
        raw.write_all(&(garbage.len() as u32).to_be_bytes()).expect("hdr");
        raw.write_all(garbage).expect("body");
    }
    {
        let mut raw = std::net::TcpStream::connect(addr).expect("connect raw 2");
        raw.write_all(&MAX_FRAME_BYTES.saturating_add(1).to_be_bytes()).expect("oversized");
    }
    {
        let mut raw = std::net::TcpStream::connect(addr).expect("connect raw 3");
        raw.write_all(&[0, 1]).expect("truncated");
    }

    // Legitimate client still works seamlessly after malformed peers!
    let mut port = LatticeGuestReconnectPort::new(ReconnectPortConfig::with_defaults(server.endpoint()).expect("cfg"))
        .expect("port");
    let initial = match port
        .register_session(&RegisterSessionParams {
            session_id: "sess-uncertain-1".into(),
            attempt_id: "att-u-1".into(),
            guest_id: "guest-u-1".into(),
            host_label: "host-a".into(),
            placement_fence: 5,
        })
        .expect("register")
    {
        ReconnectReply::Registered { binding } => binding,
        other => panic!("expected Registered, got {other:?}"),
    };
    let req = ReconnectRequest {
        session_id: "sess-uncertain-1".into(),
        attempt_id: "att-u-1".into(),
        guest_id: "guest-u-1".into(),
        destination_host: "host-b".into(),
        target_epoch: 2,
        placement_fence: 6,
        checkpoint_digest: ckpt('9'),
    };
    let token = compute_handoff_token(&initial, &req);
    assert!(matches!(port.begin_handoff(&req, &token).expect("begin"), ReconnectReply::HandoffPending { .. }));

    // Mark uncertain locks session against further automatic transitions or frames!
    let marked = port.mark_uncertain("sess-uncertain-1", "reply lost on vsock").expect("mark");
    assert!(matches!(marked, ReconnectReply::MarkedUncertain { .. }));
    assert_eq!(
        port.confirm_handoff(&ConfirmHandoffParams {
            session_id: "sess-uncertain-1".into(),
            confirmed_host: "host-b".into(),
            confirmed_epoch: 2,
            confirmed_fence: 6,
            handoff_token: token,
        })
        .expect("confirm uncertain"),
        ReconnectReply::Refused {
            refusal: WireRefusal::PhaseNotReconnecting {},
        }
    );
    assert_eq!(
        port.send_stream_frame("sess-uncertain-1", &stream_msg(1, 1, "host-a", "blocked"))
            .expect("frame uncertain"),
        ReconnectReply::Refused {
            refusal: WireRefusal::PhaseNotActive {},
        }
    );
    assert!(server.coordinator().lock().dropped_malformed_frames() >= 3);

    server.shutdown();
}

#[cfg(unix)]
#[test]
fn guest_reconnect_refuses_symlink_socket_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("real-reconnect.sock");
    let link = dir.path().join("link-reconnect.sock");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    assert!(ReconnectPortConfig::with_defaults(ReconnectEndpoint::UnixSocket(link)).is_err());

    // Symlink two directories up (ancestor walk) refused fail-closed!
    let real_parent = dir.path().join("real-parent");
    let nested_dir = real_parent.join("nested");
    std::fs::create_dir_all(&nested_dir).expect("mkdir nested");
    let link_parent = dir.path().join("link-parent");
    std::os::unix::fs::symlink(&real_parent, &link_parent).expect("symlink parent");
    let deep_sock = link_parent.join("nested").join("reconnect.sock");
    assert!(ReconnectPortConfig::with_defaults(ReconnectEndpoint::UnixSocket(deep_sock)).is_err());
}

#[test]
fn guest_reconnect_enforces_config_bounds_atomic_resume_framing_and_strict_client_replies() {
    // 1. Manually constructed out-of-bounds config rejected in LatticeGuestReconnectPort::new!
    assert!(
        LatticeGuestReconnectPort::new(ReconnectPortConfig {
            endpoint: ReconnectEndpoint::LoopbackTcp("127.0.0.1:9000".parse().expect("addr")),
            io_timeout_ms: 0,
            max_frame_bytes: 1_024,
        })
        .is_err()
    );
    assert!(
        LatticeGuestReconnectPort::new(ReconnectPortConfig {
            endpoint: ReconnectEndpoint::LoopbackTcp("127.0.0.1:9000".parse().expect("addr")),
            io_timeout_ms: 1_000,
            max_frame_bytes: MAX_FRAME_BYTES.saturating_add(1),
        })
        .is_err()
    );

    // 2. Atomic handle_command_framed: if encoding Resumed exceeds frame bound, session stays
    //    Reconnecting with ALL buffered messages intact and handoff token unconsumed!
    let mut coord = GuestReconnectCoordinator::new();
    let initial = match coord.handle_command(ReconnectCommand::RegisterSession {
        schema: GUEST_RECONNECT_SCHEMA.into(),
        params: RegisterSessionParams {
            session_id: "sess-atomic".into(),
            attempt_id: "att-atomic".into(),
            guest_id: "guest-atomic".into(),
            host_label: "host-a".into(),
            placement_fence: 1,
        },
    }) {
        ReconnectReply::Registered { binding } => binding,
        other => panic!("expected Registered, got {other:?}"),
    };
    let req = ReconnectRequest {
        session_id: "sess-atomic".into(),
        attempt_id: "att-atomic".into(),
        guest_id: "guest-atomic".into(),
        destination_host: "host-b".into(),
        target_epoch: 2,
        placement_fence: 2,
        checkpoint_digest: ckpt('a'),
    };
    let token = compute_handoff_token(&initial, &req);
    assert!(matches!(
        coord.handle_command(ReconnectCommand::BeginHandoff {
            schema: GUEST_RECONNECT_SCHEMA.into(),
            request: req,
            handoff_token: token.clone(),
        }),
        ReconnectReply::HandoffPending { .. }
    ));
    assert!(matches!(
        coord.handle_command(ReconnectCommand::StreamFrame {
            schema: GUEST_RECONNECT_SCHEMA.into(),
            session_id: "sess-atomic".into(),
            message: stream_msg(1, 1, "host-a", &"z".repeat(1_024)),
        }),
        ReconnectReply::Buffered { buffered_count: 1, .. }
    ));
    let confirm_cmd = ReconnectCommand::ConfirmHandoff {
        schema: GUEST_RECONNECT_SCHEMA.into(),
        params: ConfirmHandoffParams {
            session_id: "sess-atomic".into(),
            confirmed_host: "host-b".into(),
            confirmed_epoch: 2,
            confirmed_fence: 2,
            handoff_token: token,
        },
    };
    // Encoding under an artificially tiny 256-byte limit fails WITHOUT mutating coordinator!
    assert!(coord.handle_command_framed(confirm_cmd.clone(), 256).is_err());
    match coord.handle_command(ReconnectCommand::ObserveSession {
        schema: GUEST_RECONNECT_SCHEMA.into(),
        session_id: "sess-atomic".into(),
    }) {
        ReconnectReply::Observed {
            binding,
            buffered_count,
        } => {
            assert_eq!(binding.epoch, 1);
            assert!(matches!(binding.phase, ReconnectPhase::Reconnecting { .. }));
            assert_eq!(buffered_count, 1, "buffered message must not be lost on frame encode failure");
        }
        other => panic!("expected Observed still Reconnecting, got {other:?}"),
    }
    // Retrying with the real MAX_FRAME_BYTES succeeds and flushes the intact buffered message!
    let encoded = coord.handle_command_framed(confirm_cmd, MAX_FRAME_BYTES).expect("real frame fits");
    assert!(!encoded.is_empty());

    // 3. Client rejects wrong reply variant from rogue server with UnexpectedReply!
    let rogue = std::net::TcpListener::bind("127.0.0.1:0").expect("bind rogue");
    let rogue_addr = rogue.local_addr().expect("addr");
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = rogue.accept().expect("accept");
        let mut hdr = [0_u8; 4];
        if stream.read_exact(&mut hdr).is_ok() {
            let len = u32::from_be_bytes(hdr) as usize;
            let mut sink = vec![0_u8; len.min(65_536)];
            let _read = stream.read_exact(&mut sink);
        }
        let wrong_reply = ReconnectReply::Delivered {
            sequence: 1,
            active_epoch: 1,
        };
        let frame = lattice_workflow_transport::encode_frame(&wrong_reply, MAX_FRAME_BYTES).expect("encode");
        let _w = stream.write_all(&frame);
        let _f = stream.flush();
    });
    let mut rogue_port = LatticeGuestReconnectPort::new(
        ReconnectPortConfig::with_defaults(ReconnectEndpoint::LoopbackTcp(rogue_addr)).expect("cfg"),
    )
    .expect("port");
    let err = rogue_port
        .register_session(&RegisterSessionParams {
            session_id: "sess-wrong".into(),
            attempt_id: "att-wrong".into(),
            guest_id: "guest-wrong".into(),
            host_label: "host-a".into(),
            placement_fence: 1,
        })
        .expect_err("wrong reply variant must fail closed");
    assert_eq!(err, ReconnectTransportError::UnexpectedReply);
    thread.join().expect("join rogue");
}
