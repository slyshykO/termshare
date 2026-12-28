//! Exercise the extracted copy in a fresh runtime with no tools on PATH.
use super::{EXE, SERIAL, cli::Cli};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);

fn check_pty(cli: &Cli<'_>, version: &str) -> Result<()> {
    let status = cli.run(&["daemon", "status"])?;
    ensure!(
        status.split_whitespace().any(|s| s == "ipc=v1"),
        "unexpected daemon status: {status}"
    );
    check_child(
        cli,
        &[
            "run",
            "--name",
            "smoke",
            "--detached",
            "--",
            EXE,
            "--version",
        ],
        version,
    )?;
    check_child(
        cli,
        &[
            "run",
            "--name",
            "uart",
            "--detached",
            "--serial",
            "--",
            SERIAL,
            "--version",
        ],
        "termshare-serial ",
    )
}

fn check_child(cli: &Cli<'_>, args: &[&str], version: &str) -> Result<()> {
    let id = cli.run(args)?;
    let start = Instant::now();
    loop {
        let info: Value = serde_json::from_str(&cli.run(&["info", &id, "--json"])?)?;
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
        cli.run(&["log", &id])?.contains(version),
        "packaged PTY did not capture the version"
    );
    Ok(())
}

pub(super) fn check(root: &Path, version: &str) -> Result<()> {
    let cli = Cli::new(root, "ipc");
    ensure!(
        cli.run(&["--version"])? == version,
        "packaged version mismatch"
    );
    cli.with_daemon(|| check_pty(&cli, version))
}
