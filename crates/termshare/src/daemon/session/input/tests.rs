use super::*;
use crate::{
    daemon::supervisor::{Output, Workers},
    mcp::types::{Ending, KeyArgs, SendAndWaitArgs, TextArgs},
};
use termshare_core::policy::ShareOptions;
use tokio::sync::mpsc;

struct Fixture {
    session: Arc<Handle>,
    bridge: BridgeId,
    grant: Grant,
    _events: mpsc::Sender<Output>,
    _input: mpsc::Sender<WriteAction>,
    writes: mpsc::Receiver<WriteAction>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_pty(false, false)
    }

    fn with_pty(serial: bool, plink: bool) -> Self {
        let (events, rx) = mpsc::channel(1);
        let (input, writes) = mpsc::channel(8);
        let workers = Workers {
            pid: 1,
            control: crate::daemon::supervisor::Backend::Pty(std::sync::mpsc::sync_channel(1).0),
            input: input.downgrade(),
            events: rx,
        };
        let session =
            Handle::from_workers(workers, "fixture".into(), 80, 24, serial, plink).unwrap();
        let bridge = BridgeId::random();
        session.share(bridge, ShareOptions::default()).unwrap();
        let grant = session.grant(bridge).unwrap();
        session.give(bridge, Duration::from_secs(60), true).unwrap();
        Self {
            session,
            bridge,
            grant,
            _events: events,
            _input: input,
            writes,
        }
    }

    fn request(&self) -> Agent {
        let lease = self.session.current().core.input_lease().unwrap();
        Agent::SendInput(TextArgs {
            session_id: self.session.id.clone(),
            lease_id: lease.id.0.to_string(),
            seq: 1,
            text: "abc".into(),
            ending: Ending::Crlf,
        })
    }

    fn combined_request(&self) -> SendAndWaitArgs {
        let Agent::SendInput(input) = self.request() else {
            unreachable!()
        };
        SendAndWaitArgs {
            session_id: input.session_id,
            lease_id: input.lease_id,
            seq: input.seq,
            text: input.text,
            ending: input.ending,
            literals: Some(vec!["missing".into()]),
            idle_ms: None,
            timeout_ms: 30000,
            max_bytes: 4096,
            include_timestamps: false,
        }
    }

    fn send(&self) -> tokio::task::JoinHandle<Result<Receipt, Error>> {
        let session = self.session.clone();
        let grant = self.grant;
        let request = self.request();
        tokio::spawn(async move { session.write(grant, request).await })
    }
}

#[tokio::test]
async fn plink_ctrl_c_is_rejected_before_queueing_or_reserving_input() {
    // Simulate the Windows Plink flag on every host.
    let mut f = Fixture::with_pty(true, true);
    let Agent::SendInput(input) = f.request() else {
        unreachable!()
    };
    let ctrl_c = Agent::SendKey(KeyArgs {
        session_id: input.session_id,
        lease_id: input.lease_id,
        seq: input.seq,
        key: NamedKey::CtrlC,
    });
    assert_eq!(
        f.session.write(f.grant, ctrl_c).await,
        Err(Error::UnsupportedKey)
    );
    assert!(f.writes.try_recv().is_err());
    assert_eq!(f.session.current().core.input_lease().unwrap().next_seq, 1);
}

#[tokio::test]
async fn legacy_serial_pty_preserves_line_endings_or_rejects_before_dispatch() {
    for ending in [Ending::Cr, Ending::Lf, Ending::Crlf] {
        let mut f = Fixture::with_pty(true, false);
        let Agent::SendInput(mut input) = f.request() else {
            unreachable!()
        };
        input.ending = ending;
        let send = f.session.write(f.grant, Agent::SendInput(input));
        if cfg!(windows) && ending.bytes().ends_with(b"\n") {
            assert_eq!(send.await, Err(Error::UnsupportedEnding));
            assert!(f.writes.try_recv().is_err());
            assert_eq!(f.session.current().core.input_lease().unwrap().next_seq, 1);
        } else {
            let mut bytes = Vec::new();
            tokio::pin!(send);
            let action = tokio::select! {
                result = &mut send => panic!("write finished before dispatch: {result:?}"),
                action = f.writes.recv() => action.unwrap(),
            };
            action.dispatch(&mut bytes).unwrap();
            assert_eq!(bytes, [b"abc".as_slice(), ending.bytes()].concat());
            assert_eq!(send.await.unwrap().written_bytes, bytes.len());
        }
    }
}

// Force write_all to loop. Change policy between successful single-byte
// writes, or fail after the first byte as a disconnected serial client might.
struct ShortWriter<F> {
    bytes: Vec<u8>,
    interrupt: F,
}

impl<F: FnMut() -> io::Result<()>> Write for ShortWriter<F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.bytes.len() == 1 {
            (self.interrupt)()?;
        }
        self.bytes.push(buf[0]);
        Ok(1)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn dispatched_action_finishes_contiguously_after_takeover() {
    let mut f = Fixture::new();
    let pending = f.send();
    let action = f.writes.recv().await.unwrap();
    let duplicate = Command::new(f.grant, f.request()).unwrap();
    let mut writer = ShortWriter {
        bytes: vec![],
        interrupt: || {
            assert_eq!(
                duplicate.check(&f.session.current()),
                Err(Error::InProgress)
            );
            assert!(f.session.take().in_flight);
            assert!(
                f.session
                    .give(f.bridge, Duration::from_secs(10), true)
                    .is_err()
            );
            Ok(())
        },
    };
    action.dispatch(&mut writer).unwrap();
    assert_eq!(writer.bytes, b"abc\r\n");
    assert_eq!(pending.await.unwrap().unwrap().written_bytes, 5);
    assert!(f.session.current().core.input_lease().is_none());
}

#[tokio::test]
async fn partial_write_freezes_agents_until_explicit_inspection_and_take() {
    let mut f = Fixture::new();
    let pending = f.send();
    let action = f.writes.recv().await.unwrap();
    let mut writer = ShortWriter {
        bytes: vec![],
        interrupt: || Err(io::ErrorKind::BrokenPipe.into()),
    };
    action.dispatch(&mut writer).unwrap();
    assert_eq!(writer.bytes, b"a");
    assert_eq!(pending.await.unwrap(), Err(Error::OutcomeUnknown));
    assert!(f.session.info().input.uncertain);
    let ttl = Duration::from_secs(10);
    assert!(f.session.give(f.bridge, ttl, true).is_err());
    assert!(f.session.take().uncertain);
    f.session.give(f.bridge, ttl, true).unwrap();
    assert_eq!(f.session.current().core.input_lease().unwrap().next_seq, 1);
}

#[tokio::test]
async fn queued_actions_cannot_survive_cancellation_or_a_handoff() {
    let mut f = Fixture::new();
    let mut bytes = vec![];
    let pending = f.send();
    let action = f.writes.recv().await.unwrap();
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    action.dispatch(&mut bytes).unwrap();
    assert_eq!(f.session.current().core.input_lease().unwrap().next_seq, 1);
    let pending = f.send();
    let action = f.writes.recv().await.unwrap();
    f.session.take();
    action.dispatch(&mut bytes).unwrap();
    assert_eq!(pending.await.unwrap(), Err(Error::LeaseExpired));
    let controller = f.session.attach(false).unwrap();
    let status = controller.input_status();
    let paste = Action::Paste {
        attachment_id: controller.id.to_string(),
        generation: status.generation,
        text: "unsent".into(),
    };
    let (tx, rx) = oneshot::channel();
    let action = WriteAction::Human {
        session: Arc::downgrade(&f.session),
        controller: controller.id,
        action: paste,
        done: tx,
    };
    f.session
        .give(f.bridge, Duration::from_secs(30), false)
        .unwrap();
    f.session.take();
    action.dispatch(&mut bytes).unwrap();
    assert!(rx.await.unwrap().is_err());
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn cancellation_after_dispatch_is_not_an_interrupt_or_a_retry() {
    let f = Fixture::new();
    let command = Command::new(f.grant, f.request()).unwrap();
    let mut guard = DispatchGuard::new(&f.session);
    let phase = guard.phase.clone();
    let mut writer = ShortWriter {
        bytes: vec![],
        interrupt: || {
            assert_eq!(guard.cancel(), Error::OutcomeUnknown);
            assert!(f.session.info().input.uncertain);
            Ok(())
        },
    };
    let Reservation::New(bytes, receipt) = command.reserve(&f.session, &phase).unwrap() else {
        panic!()
    };
    writer.write_all(&bytes).unwrap();
    command.complete(&f.session, receipt, true).unwrap();
    assert_eq!(writer.bytes, b"abc\r\n");
    assert!(f.session.info().input.uncertain);
}

#[test]
fn all_named_keys_encode_in_the_current_grid_mode() {
    use NamedKey::*;
    for (key, byte) in [
        (Space, 32),
        (Enter, 13),
        (Escape, 27),
        (Tab, 9),
        (Backspace, 127),
        (CtrlC, 3),
        (CtrlD, 4),
    ] {
        assert_eq!(named_key(key).encode(false).unwrap(), [byte]);
    }
    for (key, byte) in [(Up, b'A'), (Down, b'B'), (Right, b'C'), (Left, b'D')] {
        assert_eq!(named_key(key).encode(false).unwrap(), [27, b'[', byte]);
        assert_eq!(named_key(key).encode(true).unwrap(), [27, b'O', byte]);
    }
}

#[tokio::test]
async fn combined_call_cancellation_withdraws_queued_input_and_preserves_completed_receipt() {
    let mut f = Fixture::new();
    let mut bytes = Vec::new();
    let mut queued = Box::pin(f.session.send_and_wait(f.grant, f.combined_request()));
    assert!(futures_util::poll!(&mut queued).is_pending());
    drop(queued);
    f.writes.try_recv().unwrap().dispatch(&mut bytes).unwrap();
    assert!(bytes.is_empty());

    let mut waiting = Box::pin(f.session.send_and_wait(f.grant, f.combined_request()));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    f.writes.try_recv().unwrap().dispatch(&mut bytes).unwrap();
    assert!(futures_util::poll!(&mut waiting).is_pending());
    drop(waiting);
    assert_eq!(bytes, b"abc\r\n");
    assert!(!f.session.info().input.uncertain);
    let receipt = f.session.write(f.grant, f.request()).await.unwrap();
    assert_eq!(receipt.seq, 1);
    assert!(f.writes.try_recv().is_err());
}

#[tokio::test]
async fn combined_call_cannot_hide_a_partial_write_behind_a_wait() {
    let mut f = Fixture::new();
    let mut pending = Box::pin(f.session.send_and_wait(f.grant, f.combined_request()));
    assert!(futures_util::poll!(&mut pending).is_pending());
    let mut writer = ShortWriter {
        bytes: vec![],
        interrupt: || Err(io::ErrorKind::BrokenPipe.into()),
    };
    f.writes.try_recv().unwrap().dispatch(&mut writer).unwrap();
    assert_eq!(writer.bytes, b"a");
    assert!(matches!(pending.await, Err(Error::OutcomeUnknown)));
    assert!(f.session.info().input.uncertain);
}
