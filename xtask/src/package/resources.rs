//! Stress the session budgets and measure the daemon after each batch.
use super::cli::Cli;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs,
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix::{alive, measure};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::{alive, measure};

const LIMIT: usize = 8;

#[derive(Debug, Default)]
struct Sample {
    cpu_ms: f64,
    threads: usize,
    handles: usize,
    peak_bytes: u64,
}

#[derive(Deserialize)]
struct Owner {
    pid: u32,
}

#[derive(Deserialize)]
struct Session {
    pid: u32,
    state: String,
}

fn batch(cli: &Cli<'_>, daemon: u32, round: usize) -> Result<Sample> {
    // The isolated installation has no system directories on PATH.
    #[cfg(windows)]
    let shell = format!(r"{}\System32\cmd.exe", std::env::var("SystemRoot")?);
    #[cfg(windows)]
    let shell = [shell.as_str(), "/d", "/q"];
    #[cfg(unix)]
    let shell = ["/bin/sh"];
    fn launch<'a>(name: &'a str, shell: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec!["run", "--detached", "--name", name, "--"];
        args.extend_from_slice(shell);
        args
    }

    let mut children = Vec::new();
    for index in 1..=LIMIT {
        let name = format!("child{round}-{index}");
        let id = cli.run(&launch(&name, &shell))?;
        let info: Session = serde_json::from_str(&cli.run(&["info", &id, "--json"])?)?;
        ensure!(
            info.state == "running" && alive(info.pid)?,
            "shell {id} exited too soon"
        );
        children.push((id, info.pid));
    }
    let overflow = cli.invoke(&launch("overflow", &shell))?;
    let error = String::from_utf8_lossy(&overflow.stderr);
    ensure!(
        !overflow.status.success() && error.contains("live session limit"),
        "expected the ninth session to be rejected, got {}: {error}",
        overflow.status
    );

    for (id, pid) in children {
        cli.run(&["stop", &id])?;
        ensure!(!alive(pid)?, "shell {pid} survived stop");
    }

    let start = Instant::now();
    loop {
        let sessions: Vec<serde::de::IgnoredAny> =
            serde_json::from_str(&cli.run(&["list", "--json"])?)?;
        if sessions.len() <= LIMIT {
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "retained {} sessions after cleanup",
            sessions.len()
        );
        sleep(Duration::from_millis(100));
    }
    let sample = measure(daemon)?;
    println!(
        "After {} children, {} threads, {} handles, peak memory {} bytes",
        round * LIMIT,
        sample.threads,
        sample.handles,
        sample.peak_bytes
    );
    Ok(sample)
}

fn check_growth(first: &Sample, last: &Sample) -> Result<()> {
    // Allow normal housekeeping, but catch a leaked worker or handle per session.
    ensure!(
        last.threads <= first.threads + 4 && last.handles <= first.handles + 8,
        "daemon resource growth after warmup: {first:?} -> {last:?}"
    );
    Ok(())
}

pub(super) fn check(root: &Path) -> Result<()> {
    let cli = Cli::new(root, "pty");
    cli.with_daemon(|| {
        let owner: Owner = serde_json::from_slice(
            &fs::read(cli.runtime.join("owner.json")).context("reading daemon owner record")?,
        )?;
        let initial = measure(owner.pid)?;
        sleep(Duration::from_secs(1));
        let idle_ms = measure(owner.pid)?.cpu_ms - initial.cpu_ms;
        println!("Idle CPU time in one second {idle_ms:.1} ms");
        let first = batch(&cli, owner.pid, 1)?;
        batch(&cli, owner.pid, 2)?;
        let last = batch(&cli, owner.pid, 3)?;
        check_growth(&first, &last)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_sample_current_process() -> Result<()> {
        let pid = std::process::id();
        assert!(alive(pid)?);
        let sample = measure(pid)?;
        assert!(
            sample.threads > 0 && sample.handles > 0 && sample.peak_bytes > 0,
            "{sample:?}"
        );
        assert!(measure(pid)?.cpu_ms >= sample.cpu_ms);
        Ok(())
    }

    #[test]
    fn growth_limits_are_inclusive_and_independent() {
        let first = Sample {
            threads: 3,
            handles: 12,
            ..Default::default()
        };
        let mut last = Sample {
            threads: 7,
            handles: 20,
            ..Default::default()
        };
        assert!(check_growth(&first, &last).is_ok());
        last.threads += 1;
        assert!(check_growth(&first, &last).is_err());
        last.threads = first.threads;
        last.handles += 1;
        assert!(check_growth(&first, &last).is_err());
    }
}
