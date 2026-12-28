//! The blocking PTY writer is the sole dispatch point. Never wait for OS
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

use super::{Attachment, Data, Handle};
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
    uncertain: bool,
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
        ensure!(
            !data.input.in_flight && !data.input.human_writing,
            "busy: a PTY action is still in flight"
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
                && self.serial
                && matches!(&command.payload, Payload::Text(bytes) if bytes.ends_with(b"\n"))
            {
                return Err(Error::UnsupportedEnding);
            }
            if self.plink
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

impl WriteAction {
    pub(in crate::daemon) fn dispatch(self, writer: &mut dyn Write) -> io::Result<()> {
        match self {
            Self::Reply(bytes) => writer.write_all(&bytes)?,
            Self::Human {
                session,
                controller,
                action,
                done,
            } => {
                if let Some(session) = session.upgrade() {
                    let bytes = {
                        let mut data = session.current();
                        if done.is_closed() {
                            return Ok(());
                        }
                        match human_bytes(&data, controller, action) {
                            Ok(bytes) => {
                                data.input.human_writing = true;
                                bytes
                            }
                            Err(error) => {
                                let _ = done.send(Err(error));
                                return Ok(());
                            }
                        }
                    };
                    let result = writer.write_all(&bytes);
                    session.current().input.human_writing = false;
                    let failed = result.is_err();
                    let _ = done.send(result.map_err(Into::into));
                    if failed {
                        return Err(io::Error::other("PTY writer failed"));
                    }
                }
            }
            Self::Agent {
                session,
                command,
                phase,
                done,
            } => {
                if let Some(session) = session.upgrade() {
                    let result = command.dispatch(&session, writer, &phase);
                    let _ = done.send(result);
                }
            }
        }
        Ok(())
    }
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
        data.core
            .check_write(self.grant, self.lease, self.seq, &self.payload)
    }

    fn dispatch(
        self,
        session: &Handle,
        writer: &mut dyn Write,
        phase: &AtomicU8,
    ) -> Result<Receipt, Error> {
        let (bytes, receipt) = {
            let mut data = session.current();
            if let Some(receipt) = self.check(&data)? {
                return Ok(receipt);
            }
            let bytes = match (&self.payload, self.key) {
                (Payload::Text(bytes), _) => bytes.clone(),
                (_, Some(key)) => key
                    .encode(data.grid.screen().application_cursor())
                    .map_err(|_| Error::InvalidInput)?,
                _ => return Err(Error::InvalidInput),
            };
            phase
                .compare_exchange(QUEUED, STARTED, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| Error::WriterBusy)?;
            let receipt = data.core.reserve_write(
                self.grant,
                self.lease,
                self.seq,
                self.payload,
                bytes.len(),
            )?;
            data.input.in_flight = true;
            (bytes, receipt)
        };
        let success = writer.write_all(&bytes).is_ok();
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
            bytes.len(),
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
        ensure!(self.session.current().core.input_lease().is_none(), BLOCKED);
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
