//! Exercise the real CLI in a second PTY. No desktop terminal is required.
use anyhow::{Context, Result, ensure};
use crossterm::terminal;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;
use std::{
    env,
    io::{self, Read, Write},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const EXE: &str = env!("CARGO_BIN_EXE_termshare");
const TIMEOUT: Duration = Duration::from_secs(12);

fn fixture() -> Result<()> {
    terminal::enable_raw_mode()?;
    let mut out = io::stdout().lock();
    let mut input = io::stdin().lock();
    #[cfg(unix)]
    write!(out, "\x1b[?1h\x1b[?2004h")?;
    write!(out, "fixture-ready> ")?;
    out.flush()?;
    for n in 1.. {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        let (cols, rows) = terminal::size()?;
        write!(out, "\r\nkey-{n}-{:02x} {cols}x{rows}\r\n", byte[0])?;
        out.flush()?;
        if byte[0] == b'q' {
            break;
        }
    }
    Ok(())
}

struct Daemon(tempfile::TempDir);
impl Daemon {
    fn cli(&self, args: &[&str]) -> Result<String> {
        let result = Command::new(EXE)
            .env("TERMSHARE_RUNTIME_DIR", self.0.path().join("runtime"))
            .args(args)
            .output()?;
        ensure!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    }
    fn info(&self) -> Result<Value> {
        Ok(serde_json::from_str(
            &self.cli(&["info", "fixture", "--json"])?,
        )?)
    }
    fn wait(&self, condition: impl Fn(&Value) -> bool) -> Result<Value> {
        let start = Instant::now();
        loop {
            let info = self.info()?;
            if condition(&info) {
                return Ok(info);
            }
            ensure!(start.elapsed() < TIMEOUT, "unexpected state: {info}");
            thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.cli(&["daemon", "stop", "--force"]);
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}

struct Client {
    child: Box<dyn Child + Send + Sync>,
    output: mpsc::Receiver<Vec<u8>>,
    input: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    bytes: Vec<u8>,
    replied: bool,
    screen: vt100::Parser,
}

impl Client {
    fn open(test: &Daemon, args: &[&str]) -> Result<Self> {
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
        command.env("TERMSHARE_RUNTIME_DIR", test.0.path().join("runtime"));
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

    fn wait(&mut self, expected: &str) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        while !self.screen.screen().contents().contains(expected) {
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

    fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        self.master.resize(size(cols, rows))?;
        self.screen.set_size(rows.try_into()?, cols.try_into()?);
        Ok(())
    }

    fn finish(&mut self, success: bool) -> Result<()> {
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

// A raw-mode fixture can read ETX even when Windows disables Ctrl+C
// handling for a whole process group. Check a real console command too.
#[cfg(windows)]
fn interrupt_ping(test: &Daemon) -> Result<()> {
    let mut shell = Client::open(
        test,
        &["run", "--name", "pingtest", "--", "cmd.exe", "/d", "/q"],
    )?;
    shell.wait("CONTROL")?;
    // Keep the command finite if the interrupt fails, but longer than TIMEOUT.
    shell
        .input
        .write_all(b"set TS_MARK=alive\rping.exe -n 30 127.0.0.1\r")?;
    shell.wait("TTL=")?;
    shell.input.write_all(b"\x03")?;
    shell.input.write_all(b"echo shell-%TS_MARK%\r")?;
    shell.wait("shell-alive")?;
    shell.input.write_all(b"exit 0\r")?;
    shell.finish(true)
}

fn main() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("--child") {
        return fixture();
    }
    let test = Daemon(tempfile::tempdir()?);
    test.cli(&["daemon", "start"])?;
    let executable = env::current_exe()?;
    let mut owner = Client::open(
        &test,
        &[
            "run",
            "--name",
            "fixture",
            "--serial",
            "--",
            executable.to_str().unwrap(),
            "--child",
        ],
    )?;
    owner.wait("fixture-ready>")?;
    owner.wait("CONTROL")?;
    let first = test.info()?;
    ensure!(
        first["cols"] == 92 && first["rows"] == 25 && first["writer"] == "human",
        "{first}"
    );
    let mut busy = Client::open(&test, &["attach", "fixture"])?;
    busy.wait("busy")?;
    busy.finish(false)?;
    let mut view = Client::open(&test, &["attach", "fixture", "--view"])?;
    view.wait("VIEW ONLY")?;
    view.wait("fixture-ready>")?;
    view.input.write_all(b"x")?;
    view.wait("Read-only")?;
    view.resize(72, 20)?;
    let mut bridge = Command::new(EXE)
        .env("TERMSHARE_RUNTIME_DIR", test.0.path().join("runtime"))
        .args(["mcp", "--label", "observer"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let start = Instant::now();
    let bridge_id = loop {
        let agents: Value = serde_json::from_str(&test.cli(&["agents", "--json"])?)?;
        if let Some(id) = agents[0]["bridge_id"].as_str() {
            break id.to_owned();
        }
        ensure!(start.elapsed() < TIMEOUT, "MCP connection timed out");
        thread::sleep(Duration::from_millis(25));
    };
    test.cli(&["share", "fixture", &bridge_id])?;
    test.cli(&["give", "fixture", &bridge_id, "--for", "30s"])?;
    owner.wait("AGENT")?;
    owner.input.write_all(b"x")?;
    owner.wait("Key ignored")?;
    owner.input.write_all(b"\x1dt")?;
    owner.wait("Input reclaimed")?;
    test.wait(|i| i["writer"] == "human")?;
    owner.input.write_all(b" ")?;
    owner.wait("key-1-20 92x25")?;
    view.wait("key-1-20")?;
    ensure!(test.info()?["viewers"] == 2);
    owner.resize(88, 24)?;
    test.wait(|i| i["cols"] == 88 && i["rows"] == 23)?;
    owner.input.write_all(b"\x03")?;
    owner.wait("key-2-03 88x23")?;
    test.cli(&["give", "fixture", &bridge_id, "--for", "30s"])?;
    owner.wait("AGENT")?;
    owner.input.write_all(b"\x1d")?;
    owner.wait("Esc cancel")?;
    owner.input.write_all(b"d")?;
    owner.finish(true)?;
    test.wait(|i| i["viewers"] == 1 && i["writer"].is_null())?;
    drop(bridge.stdin.take());
    bridge.wait()?;
    let mut second = Client::open(&test, &["attach", "fixture"])?;
    second.wait("key-2-03")?;
    second.input.write_all(b"\x1dt")?;
    second.wait("Input reclaimed")?;
    second.input.write_all(b"z")?;
    second.wait("key-3-7a")?;
    second.child.kill()?;
    second.child.wait()?;
    let current = test.wait(|i| i["viewers"] == 1 && i["writer"].is_null())?;
    ensure!(current["pid"] == first["pid"] && current["session_id"] == first["session_id"]);
    let mut third = Client::open(&test, &["attach", "fixture", "--prefix", "a"])?;
    third.wait("key-3-7a")?;
    third.input.write_all(b"\x01\x01")?;
    third.wait("key-4-01")?;
    #[cfg(unix)]
    {
        third.input.write_all(b"\x1b[A")?;
        third.wait("key-7-41")?;
        // A pasted prefix + d must be delivered literally inside one paste.
        third.input.write_all(b"\x1b[200~p\n\x01d\x1b[201~")?;
        third.wait("key-23-7e")?;
    }
    third.input.write_all(b"q")?;
    third.finish(true)?;
    view.finish(true)?;
    let log = test.cli(&["log", "fixture"])?;
    ensure!(!log.contains("CONTROL"), "{log}");
    #[cfg(windows)]
    ensure!(log.contains("key-5-71"), "{log}");
    #[cfg(unix)]
    for (offset, byte) in b"\x1bOA\x1b[200~p\n\x01d\x1b[201~q".iter().enumerate() {
        ensure!(
            log.contains(&format!("key-{}-{byte:02x}", offset + 5)),
            "{log}"
        );
    }
    test.wait(|i| i["viewers"] == 0 && i["state"] == "exited")?;
    #[cfg(windows)]
    interrupt_ping(&test)?;
    println!("M3 passed: real PTY control, view, resize, detach, crash, reattach and exit");
    Ok(())
}
