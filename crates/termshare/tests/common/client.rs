use anyhow::{Context, Result, ensure};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const EXE: &str = env!("CARGO_BIN_EXE_termshare");
const TIMEOUT: Duration = Duration::from_secs(12);

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub struct Client {
    pub child: Box<dyn Child + Send + Sync>,
    output: mpsc::Receiver<Vec<u8>>,
    pub input: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    bytes: Vec<u8>,
    replied: bool,
    screen: vt100::Parser,
}

impl Client {
    pub fn open(dir: &std::path::Path, args: &[&str]) -> Result<Self> {
        let pair = native_pty_system().openpty(size(92, 26))?;
        let mut reader = pair.master.try_clone_reader()?;
        let input = pair.master.take_writer()?;
        let (tx, output) = mpsc::channel();
        thread::spawn(move || {
            let mut chunk = [0; 8192];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 || tx.send(chunk[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let mut command = CommandBuilder::new(EXE);
        command.args(args);
        command.env("TERMSHARE_RUNTIME_DIR", dir.join("runtime"));
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        Ok(Self {
            child,
            output,
            input,
            master: pair.master,
            bytes: Vec::new(),
            replied: false,
            screen: vt100::Parser::new(26.try_into()?, 92.try_into()?, 0),
        })
    }

    pub fn wait(&mut self, expected: &str) -> Result<()> {
        self.wait_until(expected, |screen| screen.contains(expected))
    }

    fn wait_until(&mut self, expected: &str, ready: impl Fn(&str) -> bool) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        while !ready(&self.screen.screen().contents()) {
            let chunk = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .with_context(|| {
                    format!(
                        "waiting for {expected:?}, saw {:?}",
                        self.screen.screen().contents()
                    )
                })?;
            self.bytes.extend_from_slice(&chunk);
            if cfg!(windows) && !self.replied && self.bytes.windows(4).any(|s| s == b"\x1b[6n") {
                self.input.write_all(b"\x1b[1;1R")?;
                self.replied = true;
            }
            self.screen.process(&chunk);
        }
        Ok(())
    }

    // The first PTY chunk can contain the title before the manager has
    // finished drawing and armed the confirmation. A countdown tick is
    // observable proof of a subsequent paint. Never retry an ignored key.
    pub fn wait_confirmation(&mut self, title: &str) -> Result<()> {
        self.wait(title)?;
        self.wait_until("armed confirmation", |screen| {
            screen.lines().any(|line| {
                line.contains("y confirm") && (1..10).any(|s| line.contains(&format!("{s}s left")))
            })
        })
    }

    pub fn assert_absent(&self, text: &str) -> Result<()> {
        ensure!(
            !String::from_utf8_lossy(&self.bytes).contains(text),
            "unexpected {text:?} on terminal"
        );
        Ok(())
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        self.master.resize(size(cols, rows))?;
        self.screen.set_size(rows.try_into()?, cols.try_into()?);
        Ok(())
    }

    pub fn finish(&mut self, success: bool) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait()? {
                ensure!(
                    status.success() == success,
                    "unexpected client status: {status:?}"
                );
                break;
            }
            ensure!(Instant::now() < deadline, "client failed to exit");
            thread::sleep(Duration::from_millis(20));
        }
        #[cfg(unix)]
        if success {
            while let Ok(bytes) = self.output.recv_timeout(Duration::from_millis(200)) {
                self.bytes.extend_from_slice(&bytes);
            }
            let text = String::from_utf8_lossy(&self.bytes);
            ensure!(
                text.contains("\x1b[?1049l")
                    && text.contains("\x1b[?2004l")
                    && text.contains("\x1b[?25h"),
                "terminal was not restored"
            );
        }
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
