use super::*;
use crate::{
    daemon::session::Handle,
    ipc::wire::{Action, Agent},
    mcp::types::{Ending, SendAndWaitArgs, TextArgs},
};
use std::sync::Arc;
use termshare_core::{Error, ids::BridgeId, policy::Grant};
use tokio::io::{DuplexStream, duplex};

#[tokio::test]
async fn incompatible_helpers_fail_before_any_open() {
    for case in ["version", "launch", "capability", "warning"] {
        let (mut stdin, mut requests) = duplex(4096);
        let (mut replies, mut stdout) = duplex(4096);
        let helper = async {
            let frame = Frame::<Request>::receive(&mut requests)
                .await
                .unwrap()
                .unwrap();
            let Request::Hello { launch_id, .. } = frame.header else {
                panic!()
            };
            Frame::from(Event::Ready {
                version: if case == "version" {
                    VERSION + 1
                } else {
                    VERSION
                },
                launch_id: if case == "launch" {
                    Uuid::nil()
                } else {
                    launch_id
                },
                managed_serial: case != "capability",
                warning: if case == "warning" { "" } else { LINE_WARNING }.into(),
            })
            .send(&mut replies)
            .await
            .unwrap();
        };
        let (result, ()) = tokio::join!(
            handshake(
                &mut stdin,
                &mut stdout,
                "fixture".into(),
                Settings::default()
            ),
            helper
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "invalid serial handshake",
            "{case}"
        );
        drop(stdin);
        assert!(
            Frame::<Request>::receive(&mut requests)
                .await
                .unwrap()
                .is_none()
        );
    }
}

// Hold the device reply independently of a successful write to the pipe.
struct Peer {
    session: Arc<Handle>,
    pipe: DuplexStream,
    tx: mpsc::Sender<Frame<Event>>,
}

impl Peer {
    async fn open() -> Self {
        let (stdin, pipe) = duplex(2 * MAX_DATA);
        let (tx, frames) = mpsc::channel(4);
        let (input, writes) = mpsc::channel(8);
        let (changes, operations) = mpsc::channel(1);
        let (events, rx) = mpsc::channel(READER_SLOTS);
        let stop = CancellationToken::new();
        let settings = Settings::default();
        let workers = Workers {
            pid: 1,
            control: Backend::Managed(Control {
                target: "fixture".into(),
                changes,
                stop: stop.clone(),
                settings,
            }),
            input: input.downgrade(),
            events: rx,
        };
        let session = Handle::from_workers(workers, "peer".into(), 80, 24, true, false).unwrap();
        tokio::spawn(async move {
            let mut driver = Driver::new(stdin, frames, &events, settings);
            let result = tokio::select! {
                _ = stop.cancelled() => Output::Eof,
                _ = driver.run(operations, writes) => Output::Failed,
            };
            drop(input);
            let _ = events.send(Output::Exited(0)).await;
            let _ = events.send(result).await;
        });
        let mut peer = Self { session, pipe, tx };
        peer.reopen(1).await;
        peer
    }

    async fn reopen(&mut self, expected: u64) {
        let session = self.session.clone();
        let mut open = Box::pin(session.set_port(true));
        assert!(futures_util::poll!(&mut open).is_pending());
        let Request::Open { op_id, epoch } = self.next().await.header else {
            panic!()
        };
        assert_eq!(epoch, expected);
        self.reply(Event::Opened {
            op_id,
            epoch,
            identity: Identity {
                endpoint: "fixture".into(),
                usb: None,
            },
        })
        .await;
        open.await.unwrap();
    }

    async fn next(&mut self) -> Frame<Request> {
        timeout(Duration::from_secs(3), Frame::receive(&mut self.pipe))
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    async fn reply(&self, event: Event) {
        self.tx.send(event.into()).await.unwrap();
    }

    fn lease(&self) -> (Grant, TextArgs) {
        let bridge = BridgeId::random();
        self.session.share(bridge, Default::default()).unwrap();
        self.session
            .give(bridge, Duration::from_secs(30), true)
            .unwrap();
        let lease = self.session.visible(bridge).unwrap().lease.unwrap();
        (
            self.session.grant(bridge).unwrap(),
            TextArgs {
                session_id: self.session.id.clone(),
                lease_id: lease.lease_id,
                seq: 1,
                text: "x".into(),
                ending: Ending::Lf,
            },
        )
    }
}

#[tokio::test]
async fn missing_or_mismatched_device_ack_is_never_a_receipt() {
    for fault in [
        "wrong id",
        "wrong epoch",
        "wrong part",
        "wrong count",
        "lost",
        "partial",
        "stalled",
    ] {
        let mut peer = Peer::open().await;
        let session = peer.session.clone();
        let (grant, args) = peer.lease();
        let mut send = Box::pin(session.write(grant, Agent::SendInput(args)));
        assert!(futures_util::poll!(&mut send).is_pending());
        let frame = peer.next().await;
        let Request::Write {
            write_id,
            epoch,
            part,
            ..
        } = frame.header
        else {
            panic!()
        };
        assert_eq!(frame.data, b"x\n");
        assert!(futures_util::poll!(&mut send).is_pending());
        assert!(session.info().input.in_flight);
        match fault {
            "lost" => drop(peer.tx),
            "stalled" => (),
            "partial" => {
                peer.reply(Event::Error {
                    failed: Failed::Write { write_id, part },
                    epoch,
                    state: State::Disconnected,
                    code: Code::OutcomeUnknown,
                })
                .await
            }
            _ => {
                peer.reply(Event::Written {
                    write_id: write_id + u64::from(fault == "wrong id"),
                    epoch: epoch + u64::from(fault == "wrong epoch"),
                    part: part + u32::from(fault == "wrong part"),
                    count: if fault == "wrong count" { 1 } else { 2 },
                })
                .await
            }
        }
        assert_eq!(send.await, Err(Error::OutcomeUnknown), "{fault}");
        let status = session.info().input;
        assert!(status.uncertain && !status.in_flight && status.holder.is_none());
        session.request_stop();
        session.wait().await.unwrap();
    }
}

#[tokio::test]
async fn close_fences_queued_keys_and_preserves_an_acknowledged_combined_write() {
    let mut peer = Peer::open().await;
    let session = peer.session.clone();
    let controller = session.attach(false).unwrap();
    let (grant, args) = peer.lease();
    let mut pending = Box::pin(session.send_and_wait(
        grant,
        SendAndWaitArgs {
            session_id: args.session_id,
            lease_id: args.lease_id,
            seq: 1,
            text: args.text,
            ending: args.ending,
            literals: Some(vec!["missing".into()]),
            idle_ms: None,
            timeout_ms: 30_000,
            max_bytes: 4096,
            include_timestamps: false,
        },
    ));
    assert!(futures_util::poll!(&mut pending).is_pending());
    let Request::Write {
        write_id,
        epoch,
        part,
        ..
    } = peer.next().await.header
    else {
        panic!()
    };
    session.take();
    let paste = |text: &str| Action::Paste {
        generation: controller.input_status().generation,
        attachment_id: controller.id.to_string(),
        text: text.to_owned(),
    };
    let mut stale = Box::pin(controller.input(paste("stale")));
    assert!(futures_util::poll!(&mut stale).is_pending());
    let mut close = Box::pin(session.set_port(false));
    assert!(futures_util::poll!(&mut close).is_pending());
    assert!(session.set_port(true).await.is_err());
    assert!(controller.input(paste("closing")).await.is_err());
    peer.tx
        .send(Frame {
            header: Event::Rx { epoch, len: 2 },
            data: b"ok".to_vec(),
        })
        .await
        .unwrap();
    peer.reply(Event::Written {
        write_id,
        epoch,
        part,
        count: 2,
    })
    .await;
    let Request::Close { op_id, epoch } = peer.next().await.header else {
        panic!("stale input reached device")
    };
    assert!(futures_util::poll!(&mut close).is_pending());
    peer.reply(Event::Closed { op_id, epoch }).await;
    close.await.unwrap();
    assert_eq!(session.page(None, None).unwrap().text, "ok");
    peer.reopen(2).await;
    assert!(stale.await.is_err());
    let (receipt, wait) = pending.await.unwrap();
    assert_eq!(receipt.written_bytes, 2);
    assert_eq!(wait.status, "gap");
    assert_eq!(wait.next, "2");
    let mut fresh = Box::pin(controller.input(paste(&"z".repeat(MAX_DATA + 1))));
    assert!(futures_util::poll!(&mut fresh).is_pending());
    let mut previous = None;
    for (i, size) in [MAX_DATA, 1].into_iter().enumerate() {
        let frame = peer.next().await;
        let Request::Write {
            write_id,
            epoch,
            part,
            last,
            ..
        } = frame.header
        else {
            panic!()
        };
        assert_eq!((epoch, part, last), (2, i as u32, i == 1));
        assert_eq!(frame.data, vec![b'z'; size]);
        assert_eq!(*previous.get_or_insert(write_id), write_id);
        assert!(futures_util::poll!(&mut fresh).is_pending());
        peer.reply(Event::Written {
            write_id,
            epoch,
            part,
            count: size,
        })
        .await;
    }
    fresh.await.unwrap();
    session.request_stop();
    session.wait().await.unwrap();
}

#[tokio::test]
async fn a_stale_close_ack_never_confirms_release() {
    let mut peer = Peer::open().await;
    let session = peer.session.clone();
    let mut close = Box::pin(session.set_port(false));
    assert!(futures_util::poll!(&mut close).is_pending());
    let Request::Close { op_id, epoch } = peer.next().await.header else {
        panic!()
    };
    peer.reply(Event::Closed {
        op_id,
        epoch: epoch - 1,
    })
    .await;
    assert!(close.await.is_err());
    session.wait().await.unwrap();
    assert_eq!(session.info().state, "failed");
    assert!(session.info().incomplete);
}

#[tokio::test]
async fn cancelled_close_still_commits_and_flushes_partial_utf8() {
    let mut peer = Peer::open().await;
    let session = peer.session.clone();
    let mut close = Box::pin(session.set_port(false));
    assert!(futures_util::poll!(&mut close).is_pending());
    drop(close);
    let Request::Close { op_id, epoch } = peer.next().await.header else {
        panic!()
    };
    peer.tx
        .send(Frame {
            header: Event::Rx { epoch, len: 2 },
            data: vec![0xf0, 0x9f],
        })
        .await
        .unwrap();
    let mut viewer = session.attach(true).unwrap();
    peer.reply(Event::Closed { op_id, epoch }).await;
    timeout(Duration::from_secs(2), async {
        while session.page(None, None).unwrap().text.is_empty() {
            viewer.changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(session.page(None, None).unwrap().text, "\u{fffd}");
    peer.reopen(2).await;
    peer.tx
        .send(Frame {
            header: Event::Rx { epoch: 2, len: 3 },
            data: vec![0xa6, 0x80, b'x'],
        })
        .await
        .unwrap();
    timeout(Duration::from_secs(2), async {
        while !session.page(None, None).unwrap().text.ends_with('x') {
            viewer.changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(!session.page(None, None).unwrap().text.contains('🦀'));
    session.request_stop();
    session.wait().await.unwrap();
}

use crate::mcp::types::SerialChangeArgs;

fn hardware(session: &Handle) -> (Grant, SerialChangeArgs) {
    let bridge = BridgeId::random();
    session.share(bridge, Default::default()).unwrap();
    let status = session
        .serial_access(bridge, 2, Some(Duration::from_secs(60)))
        .unwrap();
    (
        session.grant(bridge).unwrap(),
        SerialChangeArgs {
            session_id: session.id.clone(),
            control_id: status.control.unwrap().control_id,
            request_id: Uuid::new_v4().to_string(),
            expected_revision: "2".into(),
        },
    )
}

#[tokio::test]
async fn recheck_hardware_rights_when_driver_dequeues() {
    for reason in [
        "revoke",
        "take",
        "replace",
        "other keyboard",
        "controller loss",
        "cancel",
    ] {
        let mut peer = Peer::open().await;
        let session = peer.session.clone();
        let controller = session.attach(false).unwrap();
        let (grant, args) = hardware(&session);
        // Current-thread runtime. Enqueue the request without polling the driver.
        let mut close = Box::pin(session.agent_change(grant, args.clone(), false));
        assert!(futures_util::poll!(&mut close).is_pending());
        let expected = match reason {
            "revoke" => {
                session.serial_access(grant.bridge(), 2, None).unwrap();
                "control_denied"
            }
            "take" => {
                session.take();
                "control_denied"
            }
            "replace" => {
                session.share(grant.bridge(), Default::default()).unwrap();
                "not_found"
            }
            "other keyboard" => {
                peer.lease();
                "busy"
            }
            "controller loss" => {
                drop(controller);
                "control_denied"
            }
            "cancel" => {
                drop(close);
                timeout(Duration::from_secs(1), async {
                    while session
                        .agent_change(grant, args.clone(), false)
                        .await
                        .err()
                        .unwrap()
                        .code
                        == "in_progress"
                    {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                close = Box::pin(session.agent_change(grant, args, false));
                "outcome_unknown"
            }
            _ => unreachable!(),
        };
        assert_eq!(close.await.err().unwrap().code, expected, "{reason}");
        assert_eq!(session.serial_status().unwrap().revision, 2);
        assert!(
            timeout(
                Duration::from_millis(30),
                Frame::<Request>::receive(&mut peer.pipe)
            )
            .await
            .is_err()
        );
        session.request_stop();
        session.wait().await.unwrap();
    }
}

#[tokio::test]
async fn lost_caller_after_dispatch_preserves_exactly_one_receipt() {
    let mut peer = Peer::open().await;
    let session = peer.session.clone();
    let _controller = session.attach(false).unwrap();
    let (grant, args) = hardware(&session);
    let mut close = Box::pin(session.agent_change(grant, args.clone(), false));
    assert!(futures_util::poll!(&mut close).is_pending());
    let Request::Close { op_id, epoch } = peer.next().await.header else {
        panic!()
    };
    drop(close);
    let retry = || session.agent_change(grant, args.clone(), false);
    assert_eq!(retry().await.err().unwrap().code, "in_progress");
    assert_eq!(session.agent_status(grant).unwrap().state, State::Closing);
    let input = Agent::SendInput(TextArgs {
        session_id: session.id.clone(),
        lease_id: Uuid::new_v4().to_string(),
        seq: 1,
        text: "x".into(),
        ending: Ending::None,
    });
    assert_eq!(session.write(grant, input).await, Err(Error::PortChanged));
    peer.reply(Event::Closed { op_id, epoch }).await;
    let receipt = timeout(Duration::from_secs(2), async {
        loop {
            match retry().await {
                Ok(receipt) => break serde_json::json!(receipt),
                Err(e) => assert_eq!(e.code, "in_progress"),
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(receipt["revision"], "4");
    assert_eq!(receipt["changed"], true);
    peer.reopen(2).await;
    assert_eq!(serde_json::json!(retry().await.unwrap()), receipt);
    assert_eq!(session.serial_status().unwrap().revision, 6);
    session.request_stop();
    session.wait().await.unwrap();
}

#[tokio::test]
async fn agent_open_errors_are_terminal_and_never_replayed() {
    let mut peer = Peer::open().await;
    let session = peer.session.clone();
    let _controller = session.attach(false).unwrap();
    let (grant, mut args) = hardware(&session);
    let mut close = Box::pin(session.agent_change(grant, args.clone(), false));
    assert!(futures_util::poll!(&mut close).is_pending());
    let Request::Close { op_id, epoch } = peer.next().await.header else {
        panic!()
    };
    peer.reply(Event::Closed { op_id, epoch }).await;
    close.await.unwrap();
    for code in [
        Code::DeviceMissing,
        Code::PermissionDenied,
        Code::PortBusy,
        Code::IdentityMismatch,
    ] {
        let before = session.serial_status().unwrap().revision;
        args.request_id = Uuid::new_v4().to_string();
        args.expected_revision = before.to_string();
        let open = || session.agent_change(grant, args.clone(), true);
        let mut attempt = Box::pin(open());
        assert!(futures_util::poll!(&mut attempt).is_pending());
        let Request::Open { op_id, epoch } = peer.next().await.header else {
            panic!()
        };
        peer.reply(Event::Error {
            failed: Failed::Operation { op_id },
            epoch,
            state: State::Closed,
            code,
        })
        .await;
        let error = attempt.await.err().unwrap();
        assert_eq!(serde_json::json!(code), error.code);
        let retry = open().await.err().unwrap();
        if code == Code::IdentityMismatch {
            assert_eq!(retry.code, "control_denied");
            assert!(session.agent_status(grant).unwrap().control.is_none());
        } else {
            assert_eq!(retry.code, error.code);
        }
        assert_eq!(session.serial_status().unwrap().revision, before + 2);
    }
    session.request_stop();
    session.wait().await.unwrap();
}

#[tokio::test]
async fn missing_agent_ack_never_confirms_a_close() {
    let mut peer = Peer::open().await;
    let session = peer.session.clone();
    let _controller = session.attach(false).unwrap();
    let (grant, args) = hardware(&session);
    let mut close = Box::pin(session.agent_change(grant, args, false));
    assert!(futures_util::poll!(&mut close).is_pending());
    assert!(matches!(peer.next().await.header, Request::Close { .. }));
    drop(peer.tx);
    assert_eq!(close.await.err().unwrap().code, "outcome_unknown");
    session.wait().await.unwrap();
    assert_eq!(session.serial_status().unwrap().state, State::Unknown);
}
