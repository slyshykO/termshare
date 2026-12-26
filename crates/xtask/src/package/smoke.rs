//! Exercise the extracted copy in a fresh runtime with no tools on PATH.
use super::EXE;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::{Read, Seek},
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);

fn run(root: &Path, args: &[&str]) -> Result<String> {
    // Capture to a file so waiting for a slow child cannot fill a pipe.
    let mut stdout = tempfile::tempfile()?;
    let mut child = Command::new(root.join(EXE))
        .args(args)
        .current_dir(root)
        .env("PATH", root)
        .env("TERMSHARE_RUNTIME_DIR", root.join("ipc"))
        .env_remove("CARGO_HOME")
        .env_remove("RUSTUP_HOME")
        .env_remove("RUSTC")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("DYLD_FALLBACK_LIBRARY_PATH")
        .stdout(stdout.try_clone()?)
        .spawn()
        .with_context(|| format!("could not launch {EXE} {args:?}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "{EXE} {args:?} failed with {status}");
            break;
        }
        if start.elapsed() >= TIMEOUT {
            let _ = child.kill();
            child.wait()?;
            bail!("timed out running {EXE} {args:?}");
        }
        sleep(Duration::from_millis(5));
    }
    stdout.rewind()?;
    let mut text = String::new();
    stdout.read_to_string(&mut text)?;
    Ok(text.trim_end().to_owned())
}

fn check_pty(root: &Path, version: &str) -> Result<()> {
    let status = run(root, &["daemon", "status"])?;
    ensure!(
        status.split_whitespace().any(|s| s == "ipc=v1"),
        "unexpected daemon status: {status}"
    );
    let id = run(
        root,
        &[
            "run",
            "--name",
            "smoke",
            "--detached",
            "--",
            EXE,
            "--version",
        ],
    )?;
    let start = Instant::now();
    loop {
        let info: Value = serde_json::from_str(&run(root, &["info", &id, "--json"])?)?;
        if info["state"] == "exited" {
            ensure!(
                info["exit_code"] == 0 && info["incomplete"] == false,
                "packaged child failed: {info}"
            );
            break;
        }
        ensure!(
            info["state"] != "failed" && start.elapsed() < TIMEOUT,
            "packaged child did not exit: {info}"
        );
        sleep(Duration::from_millis(50));
    }
    ensure!(
        run(root, &["log", &id])?.contains(version),
        "packaged PTY did not capture the version"
    );
    Ok(())
}

pub(super) fn check(root: &Path, version: &str) -> Result<()> {
    ensure!(
        run(root, &["--version"])? == version,
        "packaged version mismatch"
    );
    let start = Instant::now();
    run(root, &["daemon", "start"])?;
    println!("Daemon startup {} ms", start.elapsed().as_millis());
    let result = check_pty(root, version);
    let stopped = run(root, &["daemon", "stop", "--force"]);
    result?;
    stopped?;
    Ok(())
}
