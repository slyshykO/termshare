//! Run the extracted binary with a private runtime and only the install directory on PATH.
use super::EXE;
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{Read, Seek},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread::sleep,
    time::{Duration, Instant},
};

pub(super) struct Cli<'a> {
    root: &'a Path,
    pub runtime: PathBuf,
}

impl<'a> Cli<'a> {
    pub fn new(root: &'a Path, runtime: &str) -> Self {
        Self {
            root,
            runtime: root.join(runtime),
        }
    }

    pub fn invoke(&self, args: &[&str]) -> Result<Output> {
        // Waiting on the process must not block on a full stdout or stderr pipe.
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        let mut child = Command::new(self.root.join(EXE))
            .args(args)
            .current_dir(self.root)
            .env("PATH", self.root)
            .env("TERMSHARE_RUNTIME_DIR", &self.runtime)
            .env_remove("CARGO_HOME")
            .env_remove("RUSTUP_HOME")
            .env_remove("RUSTC")
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("DYLD_FALLBACK_LIBRARY_PATH")
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?)
            .spawn()
            .with_context(|| format!("could not launch {EXE} {args:?}"))?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= Duration::from_secs(20) {
                let _ = child.kill();
                child.wait()?;
                bail!("timed out running {EXE} {args:?}");
            }
            sleep(Duration::from_millis(5));
        };
        stdout.rewind()?;
        stderr.rewind()?;
        let mut output = Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        stdout.read_to_end(&mut output.stdout)?;
        stderr.read_to_end(&mut output.stderr)?;
        Ok(output)
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = self.invoke(args)?;
        ensure!(
            out.status.success(),
            "{EXE} {args:?} failed with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
    }

    pub fn with_daemon(&self, check: impl FnOnce() -> Result<()>) -> Result<()> {
        let start = Instant::now();
        self.run(&["daemon", "start"])?;
        println!("Daemon startup {} ms", start.elapsed().as_millis());
        let result = check();
        let stopped = self.run(&["daemon", "stop", "--force"]);
        result?;
        stopped?;
        Ok(())
    }
}
