//! Supervise PTY children and managed serial helpers independently.
pub(super) mod managed;

use std::{
    io::{self, Read},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use portable_pty::{PtySize, native_pty_system};
use tokio::sync::{mpsc as async_queue, oneshot};

use super::session::input::WriteAction;
use crate::ipc::wire::Launch;

pub(super) const READER_SLOTS: usize = 16;
pub(super) const READ_SIZE: usize = 16 * 1024;

pub enum Output {
    Bytes(Vec<u8>),
    Port(managed::Update),
    Eof,
    Failed,
    Exited(i32),
    Resized(Resize),
}

pub struct Resize {
    pub cols: u16,
    pub rows: u16,
    pub done: oneshot::Sender<bool>,
}

pub enum Control {
    Stop,
    Resize(Resize),
}

pub enum Backend {
    Pty(SyncSender<Control>),
    Managed(managed::Control),
}

impl Backend {
    pub fn stop(&self) {
        match self {
            Self::Pty(tx) => {
                let _ = tx.try_send(Control::Stop);
            }
            Self::Managed(link) => link.stop.cancel(),
        }
    }
}

pub struct Workers {
    pub pid: u32,
    pub control: Backend,
    pub input: async_queue::WeakSender<WriteAction>,
    pub events: async_queue::Receiver<Output>,
}

pub async fn start(launch: Launch) -> Result<Workers> {
    let (ready, pid) = oneshot::channel();
    let (control, commands) = mpsc::sync_channel(2);
    let (events, rx) = async_queue::channel(READER_SLOTS);
    thread::Builder::new()
        .name("pty-supervisor".into())
        .spawn(move || {
            // Fail closed on partial startup. Neither arguments nor environment
            // from the backend's diagnostic should reach a client.
            let _ = supervise(launch, ready, commands, events);
        })?;
    let (pid, input) = tokio::time::timeout(Duration::from_secs(5), pid)
        .await
        .context("PTY startup timed out")?
        .context("could not start PTY child")?;
    Ok(Workers {
        pid,
        control: Backend::Pty(control),
        input,
        events: rx,
    })
}

fn supervise(
    launch: Launch,
    ready: oneshot::Sender<(u32, async_queue::WeakSender<WriteAction>)>,
    commands: Receiver<Control>,
    events: async_queue::Sender<Output>,
) -> Result<()> {
    launch.validate()?;
    let pair = native_pty_system().openpty(PtySize {
        cols: launch.cols,
        rows: launch.rows,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    // The supervisor owns the last strong sender. The writer must stay
    // open through child exit, even with no attached clients (Unix VEOF).
    let (input, mut writes) = async_queue::channel::<WriteAction>(8);
    let writer_events = events.clone();
    thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            while let Some(action) = writes.blocking_recv() {
                if action.dispatch(&mut writer).is_err() {
                    let _ = writer_events.blocking_send(Output::Failed);
                    break;
                }
            }
            drop(writer);
            drop(writer_events);
        })?;
    let output = events.clone();
    thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || drain(reader, output))?;

    let mut child = pair.slave.spawn_command(launch.command())?;
    drop(pair.slave);
    drop(launch);

    // From here every path owns the child through wait, including a failed
    // readiness handoff or a disconnected actor.
    let mut stopping = child
        .process_id()
        .is_none_or(|pid| ready.send((pid, input.downgrade())).is_err());
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if stopping {
            let _ = child.kill();
            if let Ok(status) = child.wait() {
                break status;
            }
            thread::sleep(Duration::from_millis(50));
        } else {
            match commands.recv_timeout(Duration::from_millis(25)) {
                Err(RecvTimeoutError::Timeout) => (),
                Ok(Control::Stop) | Err(RecvTimeoutError::Disconnected) => stopping = true,
                Ok(Control::Resize(resize)) => {
                    let size = PtySize {
                        cols: resize.cols,
                        rows: resize.rows,
                        pixel_width: 0,
                        pixel_height: 0,
                    };
                    if pair.master.resize(size).is_ok() {
                        let _ = events.blocking_send(Output::Resized(resize));
                    } else {
                        let _ = resize.done.send(false);
                    }
                }
            }
        }
    };
    let _ = events.blocking_send(Output::Exited(status.exit_code() as i32));
    drop(input);
    // ClosePseudoConsole may block, so keep the independent reader draining.
    drop(pair.master);
    Ok(())
}

fn drain(mut reader: Box<dyn Read + Send>, events: async_queue::Sender<Output>) {
    let mut buf = [0; READ_SIZE];
    let last = loop {
        match reader.read(&mut buf) {
            Ok(0) => break Output::Eof,
            Ok(count) => {
                let bytes = &buf[..count];
                if events.blocking_send(Output::Bytes(bytes.to_vec())).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => break Output::Eof,
            Err(_) => break Output::Failed,
        }
    };
    drop(reader);
    let _ = events.blocking_send(last);
}
