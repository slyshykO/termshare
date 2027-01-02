//! Exercise the real CLI in a second PTY. No desktop terminal is required.
use anyhow::{Context, Result, ensure};
use crossterm::terminal;
#[path = "common/client.rs"]
mod client;
#[cfg(unix)]
#[path = "common/manager.rs"]
mod manager;
use client::Client;
use serde_json::Value;
use std::{
    env,
    io::{self, Read, Write},
    process::Command,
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

fn offline_manager(test: &Daemon) -> Result<()> {
    let redirected = Command::new(EXE)
        .env("TERMSHARE_RUNTIME_DIR", test.0.path().join("runtime"))
        .arg("ui")
        .output()?;
    ensure!(!redirected.status.success() && redirected.stdout.is_empty());
    ensure!(String::from_utf8_lossy(&redirected.stderr).contains("interactive terminal"));
    let mut panel = Client::open(test.0.path(), &["ui"])?;
    panel.wait("termshare daemon start")?;
    ensure!(test.cli(&["daemon", "status"]).is_err());
    test.cli(&["daemon", "start"])?;
    panel.wait("No sessions")?;
    test.cli(&["daemon", "stop"])?;
    panel.wait("STALE")?;
    test.cli(&["daemon", "start"])?;
    panel.wait("Daemon online")?;
    panel.input.write_all(b"q")?;
    panel.finish(true)
}

fn live_manager(test: &Daemon, bridge_id: &str) -> Result<()> {
    let before = test.info()?;
    let session_id = before["session_id"]
        .as_str()
        .context("missing session ID")?;
    ensure!(before["viewers"] == 2 && before["writer"] == "human");
    let grants = || -> Result<Value> {
        let agents: Vec<Value> = serde_json::from_str(&test.cli(&["agents", "--json"])?)?;
        let agent = agents
            .into_iter()
            .find(|b| b["bridge_id"] == bridge_id)
            .context("missing test bridge")?;
        Ok(agent["grants"].clone())
    };
    ensure!(grants()? == serde_json::json!([]));
    let mut panel = Client::open(test.0.path(), &["ui"])?;
    panel.wait(session_id)?;
    panel.wait(bridge_id)?;
    panel.wait("None")?;
    panel.resize(60, 15)?;
    panel.wait("Resize to at least")?;
    panel.resize(96, 24)?;
    panel.wait("Viewers")?;
    panel.input.write_all(b"s")?;
    panel.wait("Share future output")?;
    panel.input.write_all(b"n?")?;
    panel.wait("Manager help")?;
    ensure!(test.info()? == before && grants()? == serde_json::json!([]));
    panel.input.write_all(b"?")?;
    test.cli(&["share", session_id, bridge_id, "--history", "--screen"])?;
    panel.wait("Observe")?;
    panel.wait("yes")?;
    let shared = grants()?;
    ensure!(
        shared[0]["session_id"] == session_id
            && shared[0]["history"] == true
            && shared[0]["screen"] == true
    );
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process};
        let pid = panel.child.process_id().context("missing panel PID")?;
        kill_process(
            Pid::from_raw(pid as i32).context("invalid panel PID")?,
            Signal::TERM,
        )?;
    }
    #[cfg(windows)]
    panel.input.write_all(b"q")?;
    panel.finish(true)?;

    // Reopen with an existing, broader grant. Both flags must survive.
    let mut panel = Client::open(test.0.path(), &["ui"])?;
    panel.wait(bridge_id)?;
    panel.wait("Observe")?;
    panel.input.write_all(b"s")?;
    panel.wait("Already shared")?;
    panel.input.write_all(b"g")?;
    panel.wait("Give input for 60s")?;
    panel.resize(60, 15)?;
    panel.wait("Resize to at least")?;
    panel.resize(96, 24)?;
    panel.wait("Viewers")?;
    panel.input.write_all(b"y]")?;
    panel.wait("[ ] 2m")?;
    ensure!(grants()? == shared && test.info()?["writer"] == "human");
    panel.input.write_all(b"[[[g")?;
    panel.wait_confirmation("Give input for 15s")?;
    panel.input.write_all(b"yy")?;
    panel.wait("Keyboard turn confirmed")?;
    let lease = test.info()?;
    ensure!(lease["input"]["holder"] == bridge_id);
    ensure!((1..=15).contains(&lease["input"]["remaining_secs"].as_u64().unwrap()));
    panel.input.write_all(b"r")?;
    panel.wait("Revoke access")?;
    panel.input.write_all(b"ty")?;
    panel.wait("Human control confirmed")?;
    ensure!(test.info()?["writer"] == "human" && grants()? == shared);
    panel.input.write_all(b"r")?;
    panel.wait_confirmation("Revoke access")?;
    panel.input.write_all(b"y")?;
    panel.wait("Access revoked")?;
    ensure!(grants()? == serde_json::json!([]));
    panel.input.write_all(b"s")?;
    panel.wait_confirmation("Share future output")?;
    panel.input.write_all(b"y")?;
    panel.wait("Sharing future output only")?;
    let future = grants()?;
    ensure!(
        future[0]["session_id"] == session_id
            && future[0]["history"] == false
            && future[0]["screen"] == false
    );
    test.cli(&["give", session_id, bridge_id, "--for", "30s"])?;
    panel.wait("Input")?;
    panel.input.write_all(b"q")?;
    panel.finish(true)?;
    let after = test.info()?;
    for field in ["session_id", "pid", "viewers", "cols", "rows"] {
        ensure!(before[field] == after[field], "manager changed {field}");
    }
    ensure!(after["input"]["holder"] == bridge_id && after["writer"] == bridge_id);
    Ok(())
}

fn attached_manager(test: &Daemon, owner: &mut Client, bridge: &str) -> Result<()> {
    let before = test.info()?;
    owner.input.write_all(b"\x1d?")?;
    owner.wait("m manager")?;
    owner.input.write_all(b"\x1dm")?;
    owner.wait("Pinned session")?;
    owner.wait(before["session_id"].as_str().unwrap())?;
    owner.wait(bridge)?;
    owner.wait("Observe")?;
    ensure!(test.info()? == before);
    owner.input.write_all(b"[[[g")?;
    owner.wait_confirmation("Give input for 3h")?;
    owner.input.write_all(b"y")?;
    // A verified give closes the menu on its own.
    owner.wait("AGENT")?;
    owner.wait("fixture-ready>")?;
    let input = &test.info()?["input"];
    ensure!(input["holder"] == bridge);
    ensure!((10_700..=10_800).contains(&input["remaining_secs"].as_u64().unwrap()));
    owner.input.write_all(b"x")?;
    owner.wait("Key ignored")?;
    owner.input.write_all(b"\x1dm")?;
    owner.wait("Pinned session")?;
    owner.wait(bridge)?;
    owner.input.write_all(b"t")?;
    owner.wait("Human control confirmed")?;
    // No input during the menu or queued during the restoring paint
    // may precede the fixture's first real space byte.
    #[cfg(unix)]
    owner.input.write_all(b"\x1b[200~q\x1dm\x1b[201~")?;
    owner.input.write_all(b"?")?;
    owner.wait("Manager help")?;
    #[cfg(unix)]
    owner.input.write_all(b"q\r\x03\x1b[200~oops\x1b[201~")?;
    #[cfg(windows)]
    owner.input.write_all(b"q")?;
    owner.wait("CONTROL")?;
    owner.wait("fixture-ready>")?;
    let after = test.info()?;
    for field in [
        "pid",
        "session_id",
        "viewers",
        "writer",
        "cols",
        "rows",
        "end",
    ] {
        ensure!(before[field] == after[field], "menu changed {field}");
    }
    Ok(())
}

fn stop_shortcut(test: &Daemon, executable: &str) -> Result<()> {
    let mut owner = Client::open(
        test.0.path(),
        &["run", "--name", "fixture", "--", executable, "--child"],
    )?;
    owner.wait("fixture-ready>")?;
    owner.wait("Ctrl+] x stop")?;
    let session = test.info()?["session_id"].clone();
    let mut view = Client::open(test.0.path(), &["attach", "fixture", "--view"])?;
    view.wait("VIEW ONLY")?;
    view.input.write_all(b"\x1dx")?;
    view.wait("Unknown prefix command")?;

    owner.input.write_all(b"\x1dx")?;
    owner.wait("Stop session for everyone?")?;
    owner.input.write_all(b"\x1b")?;
    owner.wait("Stop cancelled")?;
    // Neither the shortcut nor Escape reached the fixture. Plain Ctrl+X still does.
    owner.input.write_all(b"\x18")?;
    owner.wait("key-1-18")?;
    view.wait("key-1-18")?;
    owner.input.write_all(b"\x1dd")?;
    owner.finish(true)?;
    test.wait(|i| i["viewers"] == 1 && i["writer"].is_null())?;

    let mut owner = Client::open(test.0.path(), &["attach", "fixture", "--prefix", "a"])?;
    owner.wait("Ctrl+A x stop")?;
    owner.input.write_all(b"\x01x")?;
    owner.wait("Stop session for everyone?")?;
    owner.input.write_all(b"y")?;
    owner.finish(true)?;
    view.finish(true)?;
    let info = test.wait(|i| i["state"] == "exited" && i["viewers"] == 0)?;
    ensure!(info["session_id"] == session);
    let log = test.cli(&["log", "fixture"])?;
    for local in ["Stop session for everyone?", "Stop cancelled", "key-2-"] {
        ensure!(!log.contains(local), "{log}");
        view.assert_absent(local)?;
    }
    Ok(())
}

// A raw-mode fixture can read ETX even when Windows disables Ctrl+C
// handling for a whole process group. Check a real console command too.
#[cfg(windows)]
fn interrupt_ping(test: &Daemon) -> Result<()> {
    let mut shell = Client::open(
        test.0.path(),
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
    #[cfg(unix)]
    {
        manager::legacy_daemon_rejects_serial_locally()?;
        manager::lost_reply_and_slow_refresh()?;
        manager::covered_attachment()?;
    }
    let test = Daemon(tempfile::tempdir()?);
    offline_manager(&test)?;
    let executable = env::current_exe()?;
    let mut owner = Client::open(
        test.0.path(),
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
    let mut busy = Client::open(test.0.path(), &["attach", "fixture"])?;
    busy.wait("busy")?;
    busy.finish(false)?;
    let mut view = Client::open(test.0.path(), &["attach", "fixture", "--view"])?;
    view.wait("VIEW ONLY")?;
    view.wait("fixture-ready>")?;
    view.input.write_all(b"x")?;
    view.wait("Read-only")?;
    view.input.write_all(b"\x1dm")?;
    view.wait("Unknown prefix command")?;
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
    live_manager(&test, &bridge_id)?;
    owner.wait("AGENT")?;
    owner.input.write_all(b"x")?;
    owner.wait("Key ignored")?;
    owner.input.write_all(b"\x1dt")?;
    owner.wait("Input reclaimed")?;
    test.wait(|i| i["writer"] == "human")?;
    attached_manager(&test, &mut owner, &bridge_id)?;
    owner.input.write_all(b" ")?;
    owner.wait("key-1-20 92x25")?;
    view.wait("key-1-20")?;
    ensure!(test.info()?["viewers"] == 2);
    owner.input.write_all(b"\x1dm")?;
    owner.wait("Pinned session")?;
    owner.resize(60, 15)?;
    owner.wait("Resize to at least")?;
    owner.resize(88, 24)?;
    owner.wait("Pinned session")?;
    ensure!(test.info()?["cols"] == 92);
    owner.input.write_all(b"q")?;
    owner.wait("key-1-20")?;
    owner.wait("CONTROL")?;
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
    let mut second = Client::open(test.0.path(), &["attach", "fixture"])?;
    second.wait("key-2-03")?;
    second.input.write_all(b"\x1dt")?;
    second.wait("Input reclaimed")?;
    second.input.write_all(b"z")?;
    second.wait("key-3-7a")?;
    second.input.write_all(b"\x1dm")?;
    second.wait("Pinned session")?;
    second.child.kill()?;
    second.child.wait()?;
    let current = test.wait(|i| i["viewers"] == 1 && i["writer"].is_null())?;
    ensure!(current["pid"] == first["pid"] && current["session_id"] == first["session_id"]);
    let mut third = Client::open(test.0.path(), &["attach", "fixture", "--prefix", "a"])?;
    third.wait("key-3-7a")?;
    third.input.write_all(b"\x01m")?;
    third.wait("Pinned session")?;
    third.input.write_all(b"q")?;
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
    for local in [
        "CONTROL",
        "Pinned session",
        "Manager help",
        "Restoring session",
        "Give input",
    ] {
        ensure!(!log.contains(local), "{log}");
        view.assert_absent(local)?;
    }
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
    stop_shortcut(&test, executable.to_str().unwrap())?;
    #[cfg(windows)]
    interrupt_ping(&test)?;
    println!(
        "Passed: real PTY control, view, standalone and attached managers, resize, detach, crash, reattach and exit"
    );
    Ok(())
}
