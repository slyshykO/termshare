//! Exercise the extracted copy in a fresh runtime with no tools on PATH.
use super::{EXE, SERIAL, cli::Cli};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{
    fs,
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

// Never request an open, even on a host with real serial devices.
const START_CLOSED: &[&str] = &[
    "serial",
    "start",
    "--name",
    "board",
    "--closed",
    "--port",
    if cfg!(windows) {
        "COM99999"
    } else {
        "/dev/termshare-nonexistent"
    },
    "--json",
];

fn check_managed(cli: &Cli<'_>) -> Result<()> {
    let created: Value = serde_json::from_str(&cli.run(START_CLOSED)?)?;
    let status: Value = serde_json::from_str(&cli.run(&["serial", "status", "board", "--json"])?)?;
    ensure!(
        created == status
            && status["session_id"].is_string()
            && status["state"] == "closed"
            && status["revision"] == "0"
            && status["identity"].is_null(),
        "unexpected managed helper status: {status}"
    );
    cli.run(&["stop", "board"])?;
    Ok(())
}

fn check_bad_install(root: &Path) -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::copy(root.join(EXE), dir.path().join(EXE))?;
    let cli = Cli::new(dir.path(), "ipc");
    let helper = dir.path().join(SERIAL);
    let rejected = |case: &str| -> Result<()> {
        let out = cli.invoke(START_CLOSED)?;
        let reply: Value = serde_json::from_slice(&out.stdout)?;
        ensure!(
            !out.status.success()
                && reply["error"]["code"] == "helper_unavailable"
                && reply["session_id"].is_null()
                && cli.run(&["list", "--json"])? == "[]",
            "{case} helper did not fail cleanly: {reply}"
        );
        Ok(())
    };
    cli.with_daemon(|| {
        rejected("missing")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::copy(root.join(SERIAL), &helper)?;
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o600))?;
            rejected("non-executable")?;
        }
        // A real executable that cannot complete the private protocol.
        fs::copy(root.join(EXE), &helper)?;
        rejected("incompatible")
    })
}

pub(super) fn check(root: &Path, version: &str) -> Result<()> {
    let cli = Cli::new(root, "ipc");
    ensure!(
        cli.run(&["--version"])? == version,
        "packaged version mismatch"
    );
    cli.with_daemon(|| {
        check_pty(&cli, version)?;
        check_managed(&cli)
    })?;
    check_bad_install(root)
}
