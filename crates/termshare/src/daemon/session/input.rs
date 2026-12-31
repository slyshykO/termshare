//! Both backends share one reservation and completion path. Never wait for OS
//! input capacity while holding the session lock.
use std::{
    io::{self, Write},
    sync::{
        Arc, MutexGuard, Weak,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, ensure};
use crossterm::event::{KeyCode, KeyModifiers};
use termshare_core::{
    Error,
    ids::{BridgeId, LeaseId},
    lifecycle::State,
    policy::{Grant, Payload, Receipt},
};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;

use super::{Attachment, Backend, Data, Handle};
use crate::{
    ipc::wire::{Action, Agent, InputStatus},
    mcp::types::NamedKey,
    terminal::keys::{self, Key},
};

pub const BLOCKED: &str = "Input ignored. Check the input holder and take control before typing.";
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);

// A combined call must have time to finish both phases before the bridge gives up.
const _: () = assert!(
    WRITE_TIMEOUT.as_secs() + termshare_core::matcher::MAX_TIMEOUT.as_secs()
        < crate::ipc::wire::AGENT_TIMEOUT.as_secs()
);

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct InputState {
    generation: u64,
    in_flight: bool,
    human_writing: bool,
    pub(super) uncertain: bool,
    timer: Option<tokio::task::JoinHandle<()>>,
}

impl Data {
    pub(super) fn status(&self) -> InputStatus {
        let lease = self.core.input_lease();
        InputStatus {
            holder: lease.map(|l| l.holder.0.to_string()),
            remaining_secs: lease.map_or(0, |l| {
                self.core.remaining(l).as_millis().div_ceil(1000) as u64
            }),
            in_flight: self.input.in_flight,
            uncertain: self.input.uncertain,
            generation: self.input.generation,
        }
    }

    pub(super) fn fence_input(&mut self) {
        self.core.take_input();
        self.input.generation = self
            .input
            .generation
            .checked_add(1)
            .expect("input generation exhausted");
        if let Some(timer) = self.input.timer.take() {
            timer.abort();
        }
    }

    fn freeze(&mut self) {
        self.core.take_input();
        self.input.uncertain = true;
    }
}

impl Handle {
    pub(super) fn current(&self) -> MutexGuard<'_, Data> {
        let mut data = self.state.lock().unwrap();
        let lease = data.core.input_lease();
        data.core
            .advance_to(self.start.elapsed())
            .expect("monotonic session clock");
        if data.core.input_lease() != lease {
            self.publish();
        }
        data
    }

    pub fn give(
        self: &Arc<Self>,
        bridge: BridgeId,
        ttl: Duration,
        detached: bool,
    ) -> anyhow::Result<()> {
        let mut data = self.current();
        ensure!(
            !data.input.uncertain,
            "inspect the device, then use 'take' to acknowledge an uncertain write"
        );
        ensure!(data.accepts_input(), "serial port is not open");
        ensure!(
            !data.input.in_flight && !data.input.human_writing,
            "busy: an input action is still in flight"
        );
        let grant = data
            .core
            .grant(bridge)
            .context("share this session with the bridge first")?;
        let lease = data.core.give_input(grant, ttl, detached)?;
        data.input.generation += 1;
        if let Some(timer) = data.input.timer.take() {
            timer.abort();
        }
        // Wake idle viewers for the countdown. All authorization checks also
        // advance the clock, so a delayed timer can never extend a lease.
        let weak = Arc::downgrade(self);
        let deadline = self.start + lease.expires_at;
        data.input.timer = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(
                    deadline
                        .saturating_duration_since(std::time::Instant::now())
                        .min(Duration::from_secs(1)),
                )
                .await;
                let Some(session) = weak.upgrade() else { break };
                if session
                    .current()
                    .core
                    .input_lease()
                    .is_none_or(|l| l.id != lease.id)
                {
                    break;
                }
                session.publish();
            }
        }));
        self.publish();
        Ok(())
    }

    pub fn take(&self) -> InputStatus {
        let mut data = self.current();
        data.core.take_input();
        data.core.take_serial();
        let status = data.status();
        if !data.input.in_flight {
            data.input.uncertain = false;
        }
        self.publish();
        status
    }

    pub async fn write(self: &Arc<Self>, grant: Grant, operation: Agent) -> Result<Receipt, Error> {
        let command = Command::new(grant, operation)?;
        {
            let data = self.current();
            if let Some(receipt) = command.check(&data)? {
                return Ok(receipt);
            }
            // ConPTY can consume LF, leaving an unterminated command or
            // silently reducing CRLF to CR. Reject the entire serial action.
            if cfg!(windows)
                && data.port.is_none()
                && self.serial
                && matches!(&command.payload, Payload::Text(bytes) if bytes.ends_with(b"\n"))
            {
                return Err(Error::UnsupportedEnding);
            }
            if data.port.is_none()
                && self.plink
                && matches!(command.payload, Payload::Key(k) if k == NamedKey::CtrlC as u8)
            {
                return Err(Error::UnsupportedKey);
            }
        }
        let input = self.input.upgrade().ok_or(Error::SessionExited)?;
        let (done, reply) = oneshot::channel();
        let mut guard = DispatchGuard::new(self);
        input
            .try_send(WriteAction::Agent {
                session: Arc::downgrade(self),
                command,
                phase: guard.phase.clone(),
                done,
            })
            .map_err(|_| Error::WriterBusy)?;
        match timeout(WRITE_TIMEOUT, reply).await {
            Ok(Ok(result)) => {
                guard.armed = false;
                result
            }
            _ => Err(guard.cancel()),
        }
    }
}

const QUEUED: u8 = 0;
const STARTED: u8 = 1;
const CANCELLED: u8 = 2;

// Dropping a request before dispatch withdraws it. Once the writer has
// reserved its sequence, timeout or transport loss may mean partial input.
struct DispatchGuard<'a> {
    session: &'a Handle,
    phase: Arc<AtomicU8>,
    armed: bool,
}

impl<'a> DispatchGuard<'a> {
    fn new(session: &'a Handle) -> Self {
        Self {
            session,
            phase: Arc::new(AtomicU8::new(QUEUED)),
            armed: true,
        }
    }

    fn cancel(&mut self) -> Error {
        self.armed = false;
        if self.phase.swap(CANCELLED, Ordering::AcqRel) == STARTED {
            self.session.current().freeze();
            self.session.publish();
            Error::OutcomeUnknown
        } else {
            Error::WriterBusy
        }
    }
}

impl Drop for DispatchGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.cancel();
        }
    }
}

pub(in crate::daemon) enum WriteAction {
    Reply(Vec<u8>),
    Human {
        session: Weak<Handle>,
        controller: Uuid,
        action: Action,
        done: oneshot::Sender<anyhow::Result<()>>,
    },
    Agent {
        session: Weak<Handle>,
        command: Command,
        phase: Arc<AtomicU8>,
        done: oneshot::Sender<Result<Receipt, Error>>,
    },
}

// Both backends reserve at dispatch, then perform I/O without the session lock.
// Dropping a reserved action (including during supervisor cancellation) is an
// uncertain write, never a successful receipt.
pub(in crate::daemon) struct Prepared {
    pub bytes: Vec<u8>,
    completion: Option<Completion>,
}

enum Completion {
    Human {
        session: Arc<Handle>,
        done: oneshot::Sender<anyhow::Result<()>>,
    },
    Agent {
        session: Arc<Handle>,
        command: Command,
        receipt: Receipt,
        done: oneshot::Sender<Result<Receipt, Error>>,
    },
}

impl Prepared {
    pub fn finish(mut self, success: bool) {
        self.complete(success);
    }

    fn complete(&mut self, success: bool) {
        match self.completion.take() {
            None => {}
            Some(Completion::Human { session, done }) => {
                let mut data = session.current();
                data.input.human_writing = false;
                if !success && data.port.is_some() {
                    data.freeze();
                    session.publish();
                }
                drop(data);
                let _ = done.send(if success {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("write outcome unknown"))
                });
            }
            Some(Completion::Agent {
                session,
                command,
                receipt,
                done,
            }) => {
                let result = command.complete(&session, receipt, success);
                let _ = done.send(result);
            }
        }
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        self.complete(false);
    }
}

impl WriteAction {
    // Drain stale work even if the port stays closed indefinitely. The
    // session actor may still be applying the last RX and disconnect events.
    pub(in crate::daemon) fn reject_closed(self) {
        match self {
            Self::Human { done, .. } => {
                let _ = done.send(Err(anyhow::anyhow!(BLOCKED)));
            }
            Self::Agent { done, .. } => {
                let _ = done.send(Err(Error::PortChanged));
            }
            Self::Reply(_) => {}
        }
    }

    pub(in crate::daemon) fn prepare(self) -> Option<Prepared> {
        let (bytes, completion) = match self {
            Self::Reply(bytes) => (bytes, None),
            Self::Human {
                session,
                controller,
                action,
                done,
            } => {
                let session = session.upgrade()?;
                let mut data = session.current();
                if done.is_closed() {
                    return None;
                }
                let bytes = match human_bytes(&data, controller, action) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let _ = done.send(Err(error));
                        return None;
                    }
                };
                data.input.human_writing = true;
                drop(data);
                (bytes, Some(Completion::Human { session, done }))
            }
            Self::Agent {
                session,
                command,
                phase,
                done,
            } => {
                let session = session.upgrade()?;
                match command.reserve(&session, &phase) {
                    Ok(Reservation::New(bytes, receipt)) => (
                        bytes,
                        Some(Completion::Agent {
                            session,
                            command,
                            receipt,
                            done,
                        }),
                    ),
                    Ok(Reservation::Cached(receipt)) => {
                        let _ = done.send(Ok(receipt));
                        return None;
                    }
                    Err(error) => {
                        let _ = done.send(Err(error));
                        return None;
                    }
                }
            }
        };
        Some(Prepared { bytes, completion })
    }

    pub(in crate::daemon) fn dispatch(self, writer: &mut dyn Write) -> io::Result<()> {
        if let Some(action) = self.prepare() {
            let result = writer.write_all(&action.bytes);
            let agent = matches!(action.completion, Some(Completion::Agent { .. }));
            action.finish(result.is_ok());
            if !agent {
                result?;
            }
        }
        Ok(())
    }
}

enum Reservation {
    Cached(Receipt),
    New(Vec<u8>, Receipt),
}

pub(in crate::daemon) struct Command {
    grant: Grant,
    lease: LeaseId,
    seq: u32,
    payload: Payload,
    key: Option<Key>,
}

impl Command {
    fn new(grant: Grant, operation: Agent) -> Result<Self, Error> {
        operation.validate()?;
        let (lease, seq, payload, key) = match operation {
            Agent::SendInput(args) => {
                let mut bytes = args.text.into_bytes();
                bytes.extend_from_slice(args.ending.bytes());
                (args.lease_id, args.seq, Payload::Text(bytes), None)
            }
            Agent::SendKey(args) => (
                args.lease_id,
                args.seq,
                Payload::Key(args.key as u8),
                Some(named_key(args.key)),
            ),
            _ => return Err(Error::InvalidInput),
        };
        Ok(Self {
            grant,
            lease: LeaseId(Uuid::parse_str(&lease).map_err(|_| Error::LeaseExpired)?),
            seq,
            payload,
            key,
        })
    }

    fn check(&self, data: &Data) -> Result<Option<Receipt>, Error> {
        if let Some(port) = &data.port {
            use termshare_serial_protocol::State;
            data.core.authorize(self.grant)?;
            match port.state {
                State::Closed => return Err(Error::PortClosed),
                State::Open => {}
                _ => return Err(Error::PortChanged),
            }
        }
        let cached = data
            .core
            .check_write(self.grant, self.lease, self.seq, &self.payload)?;
        if !data.accepts_input() {
            return Err(Error::WriteDenied);
        }
        Ok(cached)
    }

    fn reserve(&self, session: &Handle, phase: &AtomicU8) -> Result<Reservation, Error> {
        let mut data = session.current();
        if let Some(receipt) = self.check(&data)? {
            return Ok(Reservation::Cached(receipt));
        }
        let bytes = match (&self.payload, self.key) {
            (Payload::Text(bytes), _) => bytes.clone(),
            (_, Some(key)) => key
                .encode(data.grid.screen().application_cursor())
                .map_err(|_| Error::InvalidInput)?,
            _ => return Err(Error::InvalidInput),
        };
        let count = match &session.control {
            Backend::Pty(_) => bytes.len(),
            Backend::Managed(link) => link.settings.enter.device_len(&bytes),
        };
        if count > 4096 {
            return Err(Error::InvalidInput);
        }
        phase
            .compare_exchange(QUEUED, STARTED, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::WriterBusy)?;
        let receipt = data.core.reserve_write(
            self.grant,
            self.lease,
            self.seq,
            self.payload.clone(),
            count,
        )?;
        data.input.in_flight = true;
        Ok(Reservation::New(bytes, receipt))
    }

    fn complete(self, session: &Handle, receipt: Receipt, success: bool) -> Result<Receipt, Error> {
        {
            let mut data = session.current();
            data.input.in_flight = false;
            data.core.finish_write(self.lease, self.seq, success);
            if !success {
                data.freeze();
            }
            session.publish();
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let action = if self.key.is_some() {
            "send_key"
        } else {
            "send_input"
        };
        let result = if success {
            "written"
        } else {
            "outcome_unknown"
        };
        let _ = writeln!(
            io::stderr(),
            "ts_ms={timestamp} bridge={} session={} action={action} bytes={} seq={} result={result}",
            self.grant.bridge().0,
            session.id,
            receipt.written_bytes,
            self.seq
        );
        if success {
            Ok(receipt)
        } else {
            Err(Error::OutcomeUnknown)
        }
    }
}

fn named_key(key: NamedKey) -> Key {
    use NamedKey::*;
    let code = match key {
        Enter => KeyCode::Enter,
        Space => KeyCode::Char(' '),
        Tab => KeyCode::Tab,
        Escape => KeyCode::Esc,
        Backspace => KeyCode::Backspace,
        Up => KeyCode::Up,
        Down => KeyCode::Down,
        Left => KeyCode::Left,
        Right => KeyCode::Right,
        CtrlC => KeyCode::Char('c'),
        CtrlD => KeyCode::Char('d'),
    };
    Key {
        code,
        modifiers: if matches!(key, CtrlC | CtrlD) {
            KeyModifiers::CONTROL
        } else {
            KeyModifiers::NONE
        },
    }
}

fn human_bytes(data: &Data, controller: Uuid, action: Action) -> anyhow::Result<Vec<u8>> {
    ensure!(data.controller == Some(controller), "read-only viewer");
    ensure!(
        data.core.state() == State::Running,
        "session no longer running"
    );
    ensure!(data.accepts_input(), BLOCKED);
    let screen = data.grid.screen();
    let allowed =
        |generation| data.core.input_lease().is_none() && data.input.generation == generation;
    match action {
        Action::Key {
            key, generation, ..
        } if allowed(generation) => key.encode(screen.application_cursor()),
        Action::Paste {
            text, generation, ..
        } if allowed(generation) => keys::paste(text, screen.bracketed_paste()),
        _ => anyhow::bail!(BLOCKED),
    }
}

impl Attachment {
    pub fn take(&self) -> anyhow::Result<InputStatus> {
        ensure!(!self.view, "read-only viewer");
        self.session.take();
        Ok(self.input_status())
    }

    pub async fn input(&self, action: Action) -> anyhow::Result<()> {
        ensure!(!self.view, "read-only viewer");
        {
            let data = self.session.current();
            let generation = match &action {
                Action::Key { generation, .. } | Action::Paste { generation, .. } => *generation,
                _ => anyhow::bail!(BLOCKED),
            };
            ensure!(
                data.accepts_input()
                    && data.core.input_lease().is_none()
                    && generation == data.input.generation,
                BLOCKED
            );
        }
        let (done, reply) = oneshot::channel();
        let input = self.session.input.upgrade().context("writer stopped")?;
        input
            .try_send(WriteAction::Human {
                session: Arc::downgrade(&self.session),
                controller: self.id,
                action,
                done,
            })
            .map_err(|_| anyhow::anyhow!("writer busy"))?;
        timeout(WRITE_TIMEOUT, reply)
            .await
            .context("write outcome unknown")?
            .context("writer stopped")?
    }
}
