//! Drive the fixture without a viewer or access to a real device.

use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use super::BURST_LINES;

const TIMEOUT: Duration = Duration::from_secs(10);

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub fn run() -> Result<()> {
    let pair = native_pty_system().openpty(size(100, 30))?;
    let mut writer = pair.master.take_writer()?;
    let mut output = Output::start(pair.master.try_clone_reader()?);
    let mut command = CommandBuilder::new(std::env::current_exe()?);
    command.arg("--child");
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);

    let result = (|| -> Result<()> {
        // Only answer a real startup query. The empty PTY starts at row 1, column 1.
        let mut replied = false;
        let deadline = Instant::now() + TIMEOUT;
        while !output.contains("ready>") {
            output.receive(deadline)?;
            if cfg!(windows) && !replied && output.contains("\x1b[6n") {
                writer.write_all(b"\x1b[1;1R")?;
                replied = true;
            }
        }
        ensure!(
            output.contains("size=100x30"),
            "incorrect initial dimensions"
        );
        writer.write_all(b" ")?;
        output.wait_for("input[1]=20")?;

        pair.master.resize(size(110, 35))?;
        writer.write_all(b"z")?;
        output.wait_for("input[2]=7a")?;
        output.wait_for("size=110x35")?;
        writer.write_all(b"q")?;

        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "fixture exited with {status}");
                return Ok(());
            }
            ensure!(Instant::now() < deadline, "fixture did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    })();

    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // Keep the writer until the child is reaped and drain while closing ConPTY.
    drop(writer);
    drop(pair.master);
    result.with_context(|| format!("PTY output: {:?}", output.tail()))?;
    let deadline = Instant::now() + TIMEOUT;
    while !output.eof {
        output.receive(deadline)?;
    }
    ensure!(
        output.contains("input[3]=71"),
        "unexpected input before quit"
    );
    let transcript = String::from_utf8_lossy(&output.bytes);
    let mut remaining = transcript.as_ref();
    for i in 0..BURST_LINES {
        let marker = format!("line-{i:04} ");
        (_, remaining) = remaining
            .split_once(&marker)
            .with_context(|| format!("missing or out-of-order burst line {i}"))?;
    }
    ensure!(
        output.contains(&format!("done-{BURST_LINES}")),
        "missing final marker: {:?}",
        output.tail()
    );
    println!("PTY check passed: prompt, input, resize, final burst and EOF");
    Ok(())
}

struct Output {
    rx: Receiver<io::Result<Vec<u8>>>,
    bytes: Vec<u8>,
    eof: bool,
}

impl Output {
    fn start(mut reader: Box<dyn Read + Send>) -> Self {
        // The only producer is our fixed-size fixture. Drain even while the parent
        // is waiting for exit or synchronously closing the pseudoconsole.
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0; 16 * 1024];
            loop {
                let chunk = match reader.read(&mut buf) {
                    Ok(n) => Ok(buf[..n].to_vec()),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(Vec::new()),
                    Err(e) => Err(e),
                };
                let done = !matches!(&chunk, Ok(bytes) if !bytes.is_empty());
                if tx.send(chunk).is_err() || done {
                    break;
                }
            }
        });
        Self {
            rx,
            bytes: Vec::new(),
            eof: false,
        }
    }

    fn receive(&mut self, deadline: Instant) -> Result<()> {
        ensure!(!self.eof, "unexpected EOF");
        let chunk = self
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("waiting for PTY output")??;
        self.eof = chunk.is_empty();
        self.bytes.extend_from_slice(&chunk);
        Ok(())
    }

    fn wait_for(&mut self, marker: &str) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        while !self.contains(marker) {
            self.receive(deadline)
                .with_context(|| format!("waiting for {marker}"))?;
        }
        Ok(())
    }

    fn contains(&self, marker: &str) -> bool {
        self.bytes
            .windows(marker.len())
            .any(|s| s == marker.as_bytes())
    }

    fn tail(&self) -> String {
        String::from_utf8_lossy(&self.bytes[self.bytes.len().saturating_sub(512)..]).into_owned()
    }
}
