//! One owner for the unsplit serial stream. Only this task publishes frames,
//! so an acknowledged close is an ordering barrier for all previous RX.
mod device;

use std::{
    io::{self, IsTerminal},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use termshare_serial_protocol::{
    Code, Event, Failed, Frame, LINE_WARNING, MAX_DATA, Request, Settings, State, VERSION,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
    task::spawn_blocking,
    time::timeout,
};
use tokio_serial::{SerialPortBuilder, SerialStream};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const SETUP_TIMEOUT: Duration = Duration::from_secs(5);

pub fn run() -> Result<()> {
    let (input, output) = (io::stdin(), io::stdout());
    ensure!(
        !input.is_terminal() && !output.is_terminal(),
        "managed mode requires private pipes"
    );
    // Bypass console buffering and text conversion, including on Windows.
    #[cfg(unix)]
    let (input, output) = {
        use std::os::fd::AsFd;
        (
            input.as_fd().try_clone_to_owned()?,
            output.as_fd().try_clone_to_owned()?,
        )
    };
    #[cfg(windows)]
    let (input, output) = {
        use std::os::windows::io::AsHandle;
        (
            input.as_handle().try_clone_to_owned()?,
            output.as_handle().try_clone_to_owned()?,
        )
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve(
        File::from_std(input.into()),
        File::from_std(output.into()),
    ));
    // A blocking pipe read or a stalled OS call must not keep this dedicated
    // process alive after shutdown. No further requests can be accepted.
    runtime.shutdown_background();
    result
}

struct Pipes {
    requests: mpsc::Receiver<Frame<Request>>,
    output: File,
}

impl Pipes {
    async fn send(&mut self, event: impl Into<Frame<Event>>) -> Result<()> {
        timeout(IO_TIMEOUT, event.into().send(&mut self.output)).await??;
        Ok(())
    }

    // Until the device task completes, new operations must not queue up
    // behind it and run against a different physical opening.
    async fn transition<T>(
        &mut self,
        state: State,
        epoch: u64,
        task: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
    {
        let work = timeout(SETUP_TIMEOUT, spawn_blocking(task));
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return Ok(done??),
                frame = self.requests.recv() => {
                    let failed = match frame.context("parent disconnected")?.header {
                        Request::Status {} => {
                            self.send(Event::State {state, epoch}).await?;
                            continue;
                        }
                        Request::Open {op_id,..} | Request::Close {op_id,..} => Failed::Operation {op_id},
                        Request::Write {write_id, part,..} => Failed::Write {write_id, part},
                        Request::Hello {..} | Request::Shutdown {} => bail!("unexpected request"),
                    };
                    self.send(Event::Error {failed, code: Code::Busy, state, epoch}).await?;
                }
            }
        }
    }
}

struct Helper {
    target: String,
    line: SerialPortBuilder,
    settings: Settings,
    pin: Option<device::Pin>,
    port: Option<SerialStream>,
    disconnected: bool,
    require_serial: bool,
    epoch: u64,
    writes: Writes,
}

async fn serve(mut input: File, mut output: File) -> Result<()> {
    let hello = timeout(SETUP_TIMEOUT, Frame::<Request>::receive(&mut input)).await??;
    let Some(hello) = hello else { return Ok(()) };
    let Request::Hello {
        version,
        launch_id,
        target,
        settings,
    } = hello.header
    else {
        bail!("expected managed serial handshake");
    };
    let line = if version != VERSION || launch_id.is_nil() {
        Err(Code::VersionMismatch)
    } else if !device::valid_target(&target) {
        Err(Code::InvalidTarget)
    } else {
        crate::line::builder(&target, settings).map_err(|_| Code::InvalidSettings)
    };
    let line = match line {
        Ok(line) => line,
        Err(code) => {
            let error = Event::Error {
                failed: Failed::Hello,
                code,
                state: State::Closed,
                epoch: 0,
            };
            timeout(IO_TIMEOUT, Frame::from(error).send(&mut output)).await??;
            bail!("managed serial handshake rejected");
        }
    };
    let mut helper = Helper {
        target,
        line,
        settings,
        pin: None,
        port: None,
        disconnected: false,
        require_serial: false,
        epoch: 0,
        writes: Writes::default(),
    };
    let (tx, requests) = mpsc::channel(1);
    let mut pipes = Pipes { requests, output };
    pipes
        .send(Event::Ready {
            version,
            launch_id,
            managed_serial: true,
            warning: LINE_WARNING.into(),
        })
        .await?;
    // Keep one decoder alive across RX and pending OS operations. Losing the
    // parent interrupts even a stalled write or a blocked output pipe.
    let reader = async {
        while let Some(frame) = Frame::<Request>::receive(&mut input).await? {
            if matches!(frame.header, Request::Shutdown {}) {
                break;
            }
            tx.send(frame).await.context("request queue closed")?;
        }
        Ok(())
    };
    let result = tokio::select! {
        biased;
        result = reader => result,
        result = helper.drive(&mut pipes) => result,
    };
    if let Some(port) = helper.port.take() {
        timeout(IO_TIMEOUT, spawn_blocking(move || drop(port))).await??;
    }
    result
}

impl Helper {
    fn state(&self) -> State {
        if self.port.is_some() {
            State::Open
        } else if self.disconnected {
            State::Disconnected
        } else {
            State::Closed
        }
    }

    fn error(&self, failed: Failed, code: Code) -> Event {
        Event::Error {
            failed,
            code,
            state: self.state(),
            epoch: self.epoch,
        }
    }

    async fn drive(&mut self, pipes: &mut Pipes) -> Result<()> {
        let mut buf = [0; MAX_DATA];
        loop {
            let request = if let Some(port) = &mut self.port {
                tokio::select! {
                    frame = pipes.requests.recv() => frame,
                    read = port.read(&mut buf) => {
                        match read {
                            Ok(n) if n > 0 => rx(pipes, self.epoch, &buf[..n]).await?,
                            _ => {
                                self.release(pipes, true).await?;
                                pipes.send(Event::Disconnected {epoch: self.epoch, reason: Code::Disconnected}).await?;
                            }
                        }
                        continue;
                    }
                }
            } else {
                pipes.requests.recv().await
            };
            let Some(Frame { header, data }) = request else {
                return Ok(());
            };
            let event = match header {
                Request::Hello { .. } => bail!("unexpected handshake"),
                Request::Shutdown {} => return Ok(()),
                Request::Status {} => Event::State {
                    state: self.state(),
                    epoch: self.epoch,
                },
                Request::Open { op_id, epoch } => self.open(pipes, op_id, epoch).await?,
                Request::Close { op_id, epoch } if epoch != self.epoch => {
                    self.error(Failed::Operation { op_id }, Code::PortChanged)
                }
                Request::Close { op_id, epoch } => {
                    self.release(pipes, false).await?;
                    Event::Closed { op_id, epoch }
                }
                Request::Write {
                    write_id,
                    epoch,
                    part,
                    last,
                    ..
                } => {
                    let failed = Failed::Write { write_id, part };
                    if epoch != self.epoch {
                        self.error(failed, Code::PortChanged)
                    } else if let Some(port) = &mut self.port {
                        match self
                            .writes
                            .send(port, write_id, part, last, &data, self.settings)
                            .await
                        {
                            Ok(bytes) => {
                                pipes
                                    .send(Event::Written {
                                        write_id,
                                        epoch,
                                        part,
                                        count: bytes.len(),
                                    })
                                    .await?;
                                if self.settings.echo {
                                    rx(pipes, epoch, &bytes).await?;
                                }
                                continue;
                            }
                            Err(code) => {
                                if code == Code::OutcomeUnknown {
                                    self.release(pipes, true).await?;
                                }
                                self.error(failed, code)
                            }
                        }
                    } else {
                        self.error(failed, Code::PortClosed)
                    }
                }
            };
            pipes.send(event).await?;
        }
    }

    async fn open(&mut self, pipes: &mut Pipes, op_id: u64, epoch: u64) -> Result<Event> {
        let failed = Failed::Operation { op_id };
        if self.port.is_some() {
            if epoch != self.epoch {
                return Ok(self.error(failed, Code::PortChanged));
            }
        } else {
            if epoch <= self.epoch {
                return Ok(self.error(failed, Code::PortChanged));
            }
            self.epoch = epoch;
            let target = self.target.clone();
            let line = self.line.clone();
            let mut pinned = self.pin.take();
            let require_serial = self.require_serial;
            let (pin, result) = pipes
                .transition(State::Opening, epoch, move || {
                    let result = device::open(&target, line, &mut pinned, require_serial);
                    (pinned, result)
                })
                .await?;
            self.pin = pin;
            match result {
                Ok(port) => {
                    self.port = Some(port);
                    self.require_serial = false;
                    self.disconnected = false;
                    self.writes = Writes::default();
                }
                Err(code) => {
                    if self.pin.is_some()
                        && matches!(code, Code::DeviceMissing | Code::IdentityMismatch)
                    {
                        self.require_serial = true;
                    }
                    return Ok(self.error(failed, code));
                }
            }
        }
        Ok(Event::Opened {
            op_id,
            epoch,
            identity: self.pin.as_ref().unwrap().identity.clone(),
        })
    }

    async fn release(&mut self, pipes: &mut Pipes, disconnected: bool) -> Result<()> {
        if let Some(port) = self.port.take() {
            pipes
                .transition(State::Closing, self.epoch, move || drop(port))
                .await?;
        }
        // Acknowledge the physical close without letting a close request
        // bypass the stronger identity check required after an unplug.
        self.require_serial |= disconnected;
        self.disconnected = disconnected;
        Ok(())
    }
}

async fn rx(pipes: &mut Pipes, epoch: u64, data: &[u8]) -> Result<()> {
    for chunk in data.chunks(MAX_DATA) {
        pipes
            .send(Frame {
                header: Event::Rx {
                    epoch,
                    len: chunk.len(),
                },
                data: chunk.to_vec(),
            })
            .await?;
    }
    Ok(())
}

// Write IDs increase within an epoch. A failed or partial OS write is never
// retried. The daemon must fence input and obtain a fresh owner decision.
#[derive(Default)]
struct Writes {
    completed: Option<u64>,
    next: Option<(u64, u32)>,
}

impl Writes {
    async fn send(
        &mut self,
        port: &mut (impl AsyncWrite + Unpin),
        id: u64,
        part: u32,
        last: bool,
        data: &[u8],
        line: Settings,
    ) -> Result<Vec<u8>, Code> {
        if self.completed.is_some_and(|n| id <= n) || self.next.unwrap_or((id, 0)) != (id, part) {
            return Err(Code::InvalidPart);
        }
        if last {
            self.completed = Some(id);
            self.next = None;
        } else {
            self.next = Some((id, part.checked_add(1).ok_or(Code::InvalidPart)?));
        }
        let bytes = crate::line::translate(data, line.enter);
        timeout(IO_TIMEOUT, port.write_all(&bytes))
            .await
            .map_err(|_| Code::OutcomeUnknown)?
            .map_err(|_| Code::OutcomeUnknown)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Device;

    #[tokio::test]
    async fn parts_cannot_interleave_repeat_or_skip() {
        let device = Device::default();
        let (mut port, _peer) = device.open(0).unwrap();
        let mut writes = Writes::default();
        let line = Settings {
            enter: crate::Ending::Lf,
            ..Settings::default()
        };
        writes
            .send(&mut port, 4, 0, false, b"\r", line)
            .await
            .unwrap();
        for (id, part) in [(4, 0), (4, 2), (5, 0)] {
            assert_eq!(
                writes.send(&mut port, id, part, true, b"bad", line).await,
                Err(Code::InvalidPart)
            );
        }
        writes
            .send(&mut port, 4, 1, true, b"\x18\x19", line)
            .await
            .unwrap();
        assert_eq!(
            writes.send(&mut port, 4, 0, true, b"bad", line).await,
            Err(Code::InvalidPart)
        );
        assert_eq!(device.counts().sent, b"\n\x18\x19");
    }

    #[tokio::test]
    async fn unplug_mid_message_does_not_resume_on_a_fresh_handle() {
        let device = Device::default();
        let (mut port, peer) = device.open(0).unwrap();
        let line = Settings::default();
        let mut writes = Writes::default();
        writes
            .send(&mut port, 1, 0, false, b"a", line)
            .await
            .unwrap();
        drop(peer);
        assert_eq!(
            writes.send(&mut port, 1, 1, true, b"b", line).await,
            Err(Code::OutcomeUnknown)
        );
        drop(port);
        assert_eq!(device.counts().handles, 0);
        let (mut port, _peer) = device.open(0).unwrap();
        let mut fresh = Writes::default();
        assert_eq!(
            fresh.send(&mut port, 1, 1, true, b"b", line).await,
            Err(Code::InvalidPart)
        );
        fresh.send(&mut port, 1, 0, true, b"Z", line).await.unwrap();
        drop(port);
        let counts = device.counts();
        assert_eq!(counts.sent, b"aZ");
        assert_eq!((counts.opens, counts.closes, counts.handles), (2, 2, 0));
    }

    #[tokio::test]
    async fn partial_and_stalled_writes_are_uncertain_and_never_repeated() {
        for limit in [Some(3), None] {
            let device = Device::default();
            let (mut port, _peer) = device.open(0).unwrap();
            port.write_limit = limit;
            let mut writes = Writes::default();
            for code in [Code::OutcomeUnknown, Code::InvalidPart] {
                let result = timeout(
                    IO_TIMEOUT + Duration::from_secs(1),
                    writes.send(&mut port, 1, 0, true, &[42; MAX_DATA], Settings::default()),
                )
                .await
                .unwrap();
                assert_eq!(result, Err(code));
            }
            assert_eq!(device.counts().sent, vec![42; limit.unwrap_or(1024)]);
        }
    }
}
