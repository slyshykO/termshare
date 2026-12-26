//! End-to-end M2 check. Use a disposable runtime, never the developer's daemon.
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::{self, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(15);

fn until(mut check: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    while !check()? {
        ensure!(Instant::now() < deadline, "timed out waiting for fixture");
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn child() -> Result<()> {
    let lock = File::create("device")?;
    lock.try_lock()?;
    ensure!(
        env::args()
            .skip(2)
            .eq(["two words".to_owned(), "".to_owned()]),
        "argv changed"
    );
    ensure!(env::var_os("TERMSHARE_TEST_SECRET").is_none());
    ensure!(env::var_os("TERMSHARE_RUNTIME_DIR").is_none());
    ensure!(env::var_os("SSH_AUTH_SOCK").is_none());
    ensure!(env::var("TERM")? == "xterm-256color");
    ensure!(env::var_os("PATH").is_some());
    #[cfg(windows)]
    ensure!(env::var_os("SystemRoot").is_some() && env::var_os("ComSpec").is_some());

    let mut counter = 0;
    for marker in ["advance", "finish"] {
        counter += 1;
        println!("\x1b[32mPID={} count={counter}\x1b[0m", process::id());
        io::stdout().flush()?;
        until(|| Ok(Path::new(marker).exists()))?;
    }
    for i in 0..2048 {
        println!("line {i:04} abcdefghijklmnopqrstuvwxyz");
    }
    println!("final marker");
    Ok(())
}

struct TestDaemon(tempfile::TempDir);

impl TestDaemon {
    fn check_recovery(&self) -> Result<()> {
        let runtime = self.0.path().join("runtime");
        let owner = runtime.join("owner.json");
        let agent = runtime.join("agent.json");
        let mut foreground = self.cli().args(["daemon", "serve"]).spawn()?;
        until(|| {
            ensure!(
                foreground.try_wait()?.is_none(),
                "foreground daemon failed to start"
            );
            Ok(owner.exists()
                && self
                    .cli()
                    .args(["daemon", "status"])
                    .output()?
                    .status
                    .success())
        })?;
        let old: Value = serde_json::from_slice(&fs::read(&owner)?)?;
        let bridge: Value = serde_json::from_slice(&fs::read(&agent)?)?;
        ensure!(old["token"] != bridge["token"]);
        ensure!(old["pid"] == foreground.id());
        foreground.kill()?;
        foreground.wait()?;
        self.ok(&["daemon", "start"])?;
        let fresh = fs::read(&owner)?;
        let current: Value = serde_json::from_slice(&fresh)?;
        ensure!(current["protocol"] == 1);
        let mut changed = current.clone();
        changed["protocol"] = 2.into();
        fs::write(&owner, serde_json::to_vec(&changed)?)?;
        let rejected = self.cli().args(["daemon", "status"]).output()?;
        fs::write(&owner, &fresh)?;
        ensure!(!rejected.status.success());
        ensure!(String::from_utf8_lossy(&rejected.stderr).contains("daemon uses IPC v2"));
        changed.as_object_mut().unwrap().remove("protocol");
        fs::write(&owner, serde_json::to_vec(&changed)?)?;
        let legacy = self.ok(&["daemon", "status"]);
        fs::write(&owner, &fresh)?;
        ensure!(legacy?.contains("ipc=v1"));
        ensure!(old["instance"] != current["instance"] && old["token"] != current["token"]);
        // Put a real agent token in the owner record and try the owner socket.
        fs::write(&owner, fs::read(&agent)?)?;
        let rejected = self.fails(&["list"]);
        fs::write(&owner, fresh)?;
        rejected?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(fs::metadata(&runtime)?.permissions().mode() & 0o777 == 0o700);
            for path in [
                &owner,
                &agent,
                &runtime.join("owner.sock"),
                &runtime.join("agent.sock"),
            ] {
                ensure!(fs::metadata(path)?.permissions().mode() & 0o777 == 0o600);
            }
            fs::set_permissions(&owner, fs::Permissions::from_mode(0o644))?;
            let rejected = self.fails(&["daemon", "status"]);
            fs::set_permissions(&owner, fs::Permissions::from_mode(0o600))?;
            rejected?;
        }
        Ok(())
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_termshare"));
        cmd.env("TERMSHARE_RUNTIME_DIR", self.0.path().join("runtime"))
            .env("TERMSHARE_TEST_SECRET", "must-not-leak")
            .env("SSH_AUTH_SOCK", "must-not-leak")
            .current_dir(self.0.path());
        cmd
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        let Output {
            status,
            stdout,
            stderr,
        } = self.cli().args(args).output()?;
        ensure!(
            status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&stderr)
        );
        Ok(String::from_utf8(stdout)?)
    }

    fn fails(&self, args: &[&str]) -> Result<()> {
        ensure!(
            !self.cli().args(args).output()?.status.success(),
            "unexpected success: {args:?}"
        );
        Ok(())
    }

    fn launch(&self) -> Result<String> {
        let id = self.ok(&[
            "run",
            "--name",
            "uart",
            "--detached",
            "--serial",
            "--cwd",
            "work dir",
            "--",
            &format!("./test child{}", env::consts::EXE_SUFFIX),
            "--child",
            "two words",
            "",
        ])?;
        let id = id.trim().to_owned();
        uuid::Uuid::parse_str(&id)?;
        until(|| {
            let log = self.ok(&["log", "uart"])?;
            ensure!(!log.contains('\x1b'), "raw terminal escape");
            ensure!(
                !self.ok(&["info", "uart"])?.contains("exited") || log.contains("count=1"),
                "child failed: {log}"
            );
            Ok(log.contains("count=1"))
        })?;
        Ok(id)
    }

    fn verify_release(&self) -> Result<()> {
        let device = File::options()
            .write(true)
            .open(self.0.path().join("work dir/device"))?;
        device
            .try_lock()
            .context("fixture still holds the device")?;
        Ok(())
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        let _ = self.cli().args(["daemon", "stop", "--force"]).output();
    }
}

fn main() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("--child") {
        return child();
    }
    let test = TestDaemon(tempfile::tempdir()?);
    let work = test.0.path().join("work dir");
    fs::create_dir(&work)?;
    fs::copy(
        env::current_exe()?,
        test.0
            .path()
            .join(format!("test child{}", env::consts::EXE_SUFFIX)),
    )?;
    test.check_recovery()?;
    let status = test.ok(&["daemon", "status"])?;
    ensure!(test.ok(&["daemon", "start"])?.contains("already running"));
    test.fails(&["daemon", "serve"])?;
    ensure!(test.ok(&["daemon", "status"])? == status);
    test.fails(&["run", "--name", "uart", "--", "missing"])?;
    let id = test.launch()?;
    let list = test.ok(&["list", "--json"])?;
    ensure!(!list.contains("two words") && !list.contains("must-not-leak"));
    let sessions: Vec<Value> = serde_json::from_str(&list)?;
    ensure!(sessions.len() == 1 && sessions[0]["session_id"] == id);
    let info: Value = serde_json::from_str(&test.ok(&["info", &id[..8], "--json"])?)?;
    ensure!(info == sessions[0] && info["serial"] == true && info["shared"] == false);
    let pid = info["pid"].as_u64().context("missing pid")?;
    test.fails(&["info", &id[..7]])?;
    test.fails(&[
        "run",
        "--name",
        "uart",
        "--detached",
        "--",
        &format!("./test child{}", env::consts::EXE_SUFFIX),
        "--child",
    ])?;
    test.fails(&["daemon", "stop"])?;

    // Wait until the follower has read the live session, then kill the
    // client without giving it any opportunity to send a detach request.
    let mut follower = test
        .cli()
        .args(["log", "uart", "--follow"])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdout = follower.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0; 128];
        let _ = tx.send(stdout.read(&mut buf));
    });
    let started = rx.recv_timeout(TIMEOUT);
    follower.kill()?;
    follower.wait()?;
    ensure!(started?? > 0);
    ensure!(
        test.verify_release().is_err(),
        "child disappeared with follower"
    );
    fs::write(work.join("advance"), "")?;
    until(|| {
        Ok(test
            .ok(&["log", &id])?
            .contains(&format!("PID={pid} count=2")))
    })?;
    let now: Value = serde_json::from_str(&test.ok(&["info", "uart", "--json"])?)?;
    ensure!(now["pid"] == pid && now["state"] == "running" && now["session_id"] == id);
    test.ok(&["stop", "uart"])?;
    test.verify_release()?;
    #[cfg(unix)]
    {
        use rustix::process::{Pid, test_kill_process};
        let child = Pid::from_raw(pid.try_into()?).context("invalid child PID")?;
        ensure!(
            test_kill_process(child) == Err(rustix::io::Errno::SRCH),
            "child was not reaped"
        );
    }
    ensure!(test.ok(&["info", &id])?.contains("exited"));

    let new_id = test.launch()?;
    ensure!(new_id != id);
    test.fails(&["info", &id])?;
    fs::write(work.join("finish"), "")?;
    let log = test.ok(&["log", "uart", "--follow", "--tail", "3000"])?;
    ensure!(log.contains("line 0000") && log.contains("line 2047") && log.contains("final marker"));
    until(|| Ok(test.ok(&["info", "uart"])?.contains("exit=0")))?;
    let tail = test.ok(&["log", "uart", "--tail", "0"])?;
    ensure!(tail.is_empty());
    test.verify_release()?;
    test.ok(&["daemon", "stop"])?;
    test.fails(&["daemon", "status"])?;
    fs::remove_file(work.join("finish"))?;
    test.ok(&["daemon", "start"])?;
    test.launch()?;
    test.ok(&["daemon", "stop", "--force"])?;
    test.verify_release()?;
    test.fails(&["daemon", "status"])?;
    println!(
        "M2 passed: follower killed, PID {pid} and counter survived, final output drained, child locks released"
    );
    Ok(())
}
