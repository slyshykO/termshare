//! Blocking PTY calls stay off the Tokio runtime.
use std::{
    io::{self, Read, Write},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use portable_pty::{PtySize, native_pty_system};
use tokio::sync::{mpsc as async_queue, oneshot};

use crate::ipc::wire::Launch;

pub enum Output {
    Bytes(Vec<u8>),
    Eof,
    Failed,
    Exited(i32),
}

pub struct Workers {
    pub pid: u32,
    pub stop: SyncSender<()>,
    pub events: async_queue::Receiver<Output>,
}

pub async fn start(launch: Launch) -> Result<Workers> {
    let (ready, pid) = oneshot::channel();
    let (stop, commands) = mpsc::sync_channel(1);
    let (events, rx) = async_queue::channel(16);
    thread::Builder::new()
        .name("pty-supervisor".into())
        .spawn(move || {
            // Fail closed on partial startup. Neither arguments nor environment
            // from the backend's diagnostic should reach a client.
            let _ = supervise(launch, ready, commands, events);
        })?;
    let pid = tokio::time::timeout(Duration::from_secs(5), pid)
        .await
        .context("PTY startup timed out")?
        .context("could not start PTY child")?;
    Ok(Workers {
        pid,
        stop,
        events: rx,
    })
}

fn supervise(
    launch: Launch,
    ready: oneshot::Sender<u32>,
    commands: Receiver<()>,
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
    // The only write in M2 is a single, solicited ConPTY startup reply.
    // Keep ownership even when the owner client has gone away. In particular
    // dropping the Unix writer before reaping can inject LF and VEOF.
    let (input, writes) = mpsc::sync_channel::<&'static [u8]>(1);
    let writer_events = events.clone();
    thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || {
            for bytes in writes {
                if writer.write_all(bytes).is_err() {
                    let _ = writer_events.blocking_send(Output::Failed);
                    break;
                }
            }
            drop(writer);
            drop(writer_events);
        })?;
    let output = events.clone();
    #[cfg(windows)]
    let replies = input.clone();
    thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || {
            drain(
                reader,
                output,
                #[cfg(windows)]
                replies,
            );
        })?;

    let mut child = pair.slave.spawn_command(launch.command())?;
    drop(pair.slave);
    drop(launch);

    // From here every path owns the child through wait, including a failed
    // readiness handoff or a disconnected actor.
    let mut stopping = child
        .process_id()
        .is_none_or(|pid| ready.send(pid).is_err());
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
            stopping = !matches!(
                commands.recv_timeout(Duration::from_millis(25)),
                Err(RecvTimeoutError::Timeout)
            );
        }
    };
    let _ = events.blocking_send(Output::Exited(status.exit_code() as i32));
    drop(input);
    // ClosePseudoConsole may block, so keep the independent reader draining.
    drop(pair.master);
    Ok(())
}

fn drain(
    mut reader: Box<dyn Read + Send>,
    events: async_queue::Sender<Output>,
    #[cfg(windows)] replies: SyncSender<&'static [u8]>,
) {
    #[cfg(windows)]
    let (mut query, started) = (
        crate::pty::StartupQuery::default(),
        std::time::Instant::now(),
    );
    let mut buf = [0; 16 * 1024];
    let last = loop {
        match reader.read(&mut buf) {
            Ok(0) => break Output::Eof,
            Ok(count) => {
                let bytes = &buf[..count];
                #[cfg(windows)]
                if started.elapsed() < Duration::from_secs(2) && query.consume(bytes) {
                    let _ = replies.try_send(b"\x1b[1;1R");
                }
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
