//! Private, one-launch pipe pair. A single driver orders all operations and
//! drains RX while waiting for a reply. No port transition is a child exit.
use super::{Backend, Output, READER_SLOTS, Workers, WriteAction};
use crate::ipc::wire::{Rejected, SerialStatus};
use anyhow::{Context, Result, bail, ensure};
use std::{env, process::Stdio, time::Duration};
use termshare_core::lifecycle::STOP_GRACE;
use termshare_serial_protocol::{
    Code, Event, Failed, Frame, Identity, LINE_WARNING, MAX_DATA, Request, Settings, State, VERSION,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    process::Command,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const SETUP: Duration = Duration::from_secs(6);
const WRITE: Duration = Duration::from_millis(2500);

pub(in crate::daemon) type Reply = oneshot::Sender<Result<SerialStatus, Code>>;

pub struct Control {
    pub target: String,
    pub changes: mpsc::Sender<Change>,
    pub stop: CancellationToken,
    pub settings: Settings,
}

pub enum Change {
    Owner { open: bool, done: Reply },
    Agent(Box<crate::daemon::session::managed::Queued>),
}

pub struct Update {
    pub state: State,
    pub identity: Option<Identity>,
    pub error: Option<Code>,
    pub done: Option<Reply>,
}

pub async fn start(target: String, settings: Settings) -> Result<Workers> {
    #[cfg(not(test))]
    let helper =
        env::current_exe()?.with_file_name(format!("termshare-serial{}", env::consts::EXE_SUFFIX));
    #[cfg(test)]
    let helper = helper::helper_path();
    ensure!(helper.is_absolute(), "expected an absolute helper path");
    let mut child = Command::new(helper)
        .arg("--managed")
        .env_clear()
        .envs(
            crate::pty::ENVIRONMENT
                .iter()
                .filter_map(|&key| env::var_os(key).map(|v| (key, v))),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Diagnostics are deliberately discarded. Only typed pipe errors
        // may cross the session boundary, and stderr cannot stall the child.
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("could not start managed serial helper")?;
    let pid = child.id().context("missing helper PID")?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    if let Err(error) = timeout(
        SETUP,
        handshake(&mut stdin, &mut stdout, target.clone(), settings),
    )
    .await
    .context("serial handshake timed out")
    .and_then(|r| r)
    {
        let _ = child.kill().await;
        return Err(error);
    }

    let (input, writes) = mpsc::channel(8);
    let (changes, operations) = mpsc::channel(1);
    let (events, rx) = mpsc::channel(READER_SLOTS);
    let stop = CancellationToken::new();
    let control = Backend::Managed(Control {
        target,
        changes,
        stop: stop.clone(),
        settings,
    });
    let weak = input.downgrade();
    tokio::spawn(async move {
        // Keep the decoder alive across select! calls, including partial frames.
        let (tx, frames) = mpsc::channel(READER_SLOTS);
        let reader = tokio::spawn(async move {
            while let Some(frame) = Frame::<Event>::receive(&mut stdout).await? {
                if tx.send(frame).await.is_err() {
                    break;
                }
            }
            Ok::<_, std::io::Error>(())
        });
        let mut driver = Driver::new(stdin, frames, &events, settings);
        let stopped = tokio::select! {
            biased;
            _ = stop.cancelled() => true,
            _ = driver.run(operations, writes) => false,
        };
        drop(input);
        // Closing the dedicated input pipe also interrupts a blocked helper.
        drop(driver.stdin);
        let shutdown = async {
            while let Some(frame) = driver.frames.recv().await {
                if stopped
                    && matches!(frame.header, Event::Rx { epoch, .. } if driver.open && epoch == driver.epoch)
                {
                    let _ = events.send(Output::Bytes(frame.data)).await;
                }
            }
            child.wait().await
        };
        let (status, clean) = match timeout(STOP_GRACE, shutdown).await {
            Ok(Ok(status)) => (Some(status), stopped && status.success()),
            _ => {
                let _ = child.start_kill();
                (child.wait().await.ok(), false)
            }
        };
        if !clean {
            reader.abort();
        }
        let clean = matches!(reader.await, Ok(Ok(()))) && clean;
        let code = status.and_then(|s| s.code()).unwrap_or(-1);
        let _ = events.send(Output::Exited(code)).await;
        let _ = events
            .send(if clean { Output::Eof } else { Output::Failed })
            .await;
    });
    Ok(Workers {
        pid,
        control,
        input: weak,
        events: rx,
    })
}

async fn handshake(
    stdin: &mut (impl AsyncWrite + Unpin),
    stdout: &mut (impl AsyncRead + Unpin),
    target: String,
    settings: Settings,
) -> Result<()> {
    let launch_id = Uuid::new_v4();
    Frame::from(Request::Hello {
        version: VERSION,
        launch_id,
        target,
        settings,
    })
    .send(stdin)
    .await?;
    let reply = Frame::<Event>::receive(stdout)
        .await?
        .context("serial helper exited")?;
    match reply.header {
        Event::Ready {
            version: VERSION,
            launch_id: id,
            managed_serial: true,
            warning,
        } if id == launch_id && warning == LINE_WARNING => Ok(()),
        Event::Error {
            failed: Failed::Hello,
            code,
            ..
        } => bail!(Rejected::device(code)),
        _ => bail!("invalid serial handshake"),
    }
}

struct Driver<'a, W> {
    stdin: W,
    frames: mpsc::Receiver<Frame<Event>>,
    output: &'a mpsc::Sender<Output>,
    settings: Settings,
    epoch: u64,
    open: bool,
    sequence: u64,
}

impl<'a, W: AsyncWrite + Unpin> Driver<'a, W> {
    fn new(
        stdin: W,
        frames: mpsc::Receiver<Frame<Event>>,
        output: &'a mpsc::Sender<Output>,
        settings: Settings,
    ) -> Self {
        Self {
            stdin,
            frames,
            output,
            settings,
            epoch: 0,
            open: false,
            sequence: 0,
        }
    }

    async fn run(
        &mut self,
        mut changes: mpsc::Receiver<Change>,
        mut writes: mpsc::Receiver<WriteAction>,
    ) -> Result<()> {
        loop {
            tokio::select! {
                change = changes.recv() => {
                    timeout(SETUP, self.change(change.context("session dropped")?)).await??;
                }
                frame = self.frames.recv() => {
                    ensure!(self.consume(frame.context("helper exited")?).await?.is_none(), "unsolicited reply");
                }
                Some(action) = writes.recv() => {
                    if !self.open {
                        action.reject_closed();
                        continue;
                    }
                    if matches!(action, WriteAction::Reply(_)) { continue; }
                    if let Some(action) = action.prepare() {
                        let written = timeout(WRITE, self.write(&action.bytes)).await??;
                        action.finish(written);
                    }
                }
            }
        }
    }

    fn next_id(&mut self) -> Result<u64> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .context("operation counter exhausted")?;
        Ok(self.sequence)
    }

    async fn publish(
        &mut self,
        state: State,
        identity: Option<Identity>,
        error: Option<Code>,
        done: Option<Reply>,
    ) -> Result<()> {
        self.open = state == State::Open;
        self.output
            .send(Output::Port(Update {
                state,
                identity,
                error,
                done,
            }))
            .await
            .map_err(|_| anyhow::anyhow!("session stopped"))
    }

    async fn consume(&mut self, frame: Frame<Event>) -> Result<Option<Event>> {
        match frame.header {
            Event::Rx { epoch, .. } => {
                ensure!(self.open && epoch == self.epoch, "unexpected serial data");
                self.output
                    .send(Output::Bytes(frame.data))
                    .await
                    .map_err(|_| anyhow::anyhow!("session stopped"))?;
            }
            Event::Disconnected { epoch, reason } => {
                ensure!(self.open && epoch == self.epoch, "unexpected disconnect");
                self.publish(State::Disconnected, None, Some(reason), None)
                    .await?;
            }
            reply => return Ok(Some(reply)),
        }
        Ok(None)
    }

    async fn request(&mut self, request: impl Into<Frame<Request>>) -> Result<Event> {
        request.into().send(&mut self.stdin).await?;
        loop {
            let frame = self.frames.recv().await.context("serial helper exited")?;
            if let Some(reply) = self.consume(frame).await? {
                return Ok(reply);
            }
        }
    }

    async fn change(&mut self, change: Change) -> Result<()> {
        let (open, done) = match change {
            Change::Owner { open, done } => (open, done),
            Change::Agent(queued) => {
                let Some(dispatch) = queued.dispatch() else {
                    return Ok(());
                };
                dispatch
            }
        };
        let op_id = self.next_id()?;
        let request = if open {
            ensure!(!self.open, "already open");
            self.epoch = self
                .epoch
                .checked_add(1)
                .context("serial epoch exhausted")?;
            Request::Open {
                op_id,
                epoch: self.epoch,
            }
        } else {
            Request::Close {
                op_id,
                epoch: self.epoch,
            }
        };
        let done = Some(done);
        match self.request(request).await? {
            Event::Opened {
                op_id: id,
                epoch,
                identity,
            } if open && id == op_id && epoch == self.epoch => {
                self.publish(State::Open, Some(identity), None, done).await
            }
            Event::Closed { op_id: id, epoch } if !open && id == op_id && epoch == self.epoch => {
                self.publish(State::Closed, None, None, done).await
            }
            Event::Error {
                failed: Failed::Operation { op_id: id },
                epoch,
                state: state @ (State::Closed | State::Disconnected),
                code,
            } if open && id == op_id && epoch == self.epoch => {
                self.publish(state, None, Some(code), done).await
            }
            _ => bail!("unconfirmed serial transition"),
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<bool> {
        let write_id = self.next_id()?;
        let chunks = bytes.chunks(MAX_DATA);
        let parts = chunks.len();
        for (i, chunk) in chunks.enumerate() {
            let part = u32::try_from(i)?;
            let request = Frame {
                header: Request::Write {
                    write_id,
                    epoch: self.epoch,
                    part,
                    last: i + 1 == parts,
                    len: chunk.len(),
                },
                data: chunk.to_vec(),
            };
            match self.request(request).await? {
                Event::Written {
                    write_id: id,
                    epoch,
                    part: n,
                    count,
                } if self.open
                    && id == write_id
                    && epoch == self.epoch
                    && n == part
                    && count == self.settings.enter.device_len(chunk) => {}
                Event::Error {
                    failed:
                        Failed::Write {
                            write_id: id,
                            part: n,
                        },
                    epoch,
                    code,
                    state: State::Disconnected,
                } if id == write_id && epoch == self.epoch && n == part => {
                    if self.open {
                        self.publish(State::Disconnected, None, Some(code), None)
                            .await?;
                    }
                    return Ok(false);
                }
                _ => bail!("unconfirmed device write"),
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
#[path = "../../../tests/common/helper.rs"]
mod helper;
#[cfg(test)]
mod tests;
