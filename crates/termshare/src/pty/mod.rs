//! Native PTY adapters shared by all sessions.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix::executable;
#[cfg(windows)]
pub use windows::StartupQuery;
#[cfg(windows)]
use windows::executable;

use std::{
    env,
    path::{self, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use portable_pty::CommandBuilder;
use termshare_core::ids::is_valid_name;

use crate::ipc::wire::Launch;

pub(crate) const ENVIRONMENT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TMP",
    "TEMP",
    "TMPDIR",
    "USERPROFILE",
    "USERNAME",
    "SystemRoot",
    "WINDIR",
    "ComSpec",
    "PATHEXT",
    "LOCALAPPDATA",
    "APPDATA",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
];

fn resolve(program: &str) -> Result<PathBuf> {
    ensure!(!program.is_empty(), "missing program");
    let path = Path::new(program);
    let found = if path.components().count() > 1 || path.is_absolute() {
        executable(path)
    } else {
        let search = env::var_os("PATH").context("PATH is unset")?;
        env::split_paths(&search).find_map(|dir| executable(&dir.join(path)))
    };
    Ok(path::absolute(
        found.context("executable not found or unsupported")?,
    )?)
}

impl Launch {
    pub fn capture(
        name: String,
        cwd: Option<PathBuf>,
        argv: Vec<String>,
        serial: bool,
        ssh: bool,
    ) -> Result<Self> {
        let mut argv = argv.into_iter();
        let program = resolve(&argv.next().context("missing program")?)?;
        let cwd = path::absolute(cwd.unwrap_or_else(|| PathBuf::from(".")))?;
        let mut env = std::collections::BTreeMap::new();
        for &key in ENVIRONMENT {
            if let Some(value) = env::var_os(key) {
                env.insert(
                    key.to_owned(),
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("{key} must be UTF-8"))?,
                );
            }
        }
        env.insert("TERM".into(), "xterm-256color".into());
        if ssh {
            env.insert(
                "SSH_AUTH_SOCK".into(),
                env::var("SSH_AUTH_SOCK").context("SSH_AUTH_SOCK is unset or invalid")?,
            );
        }
        let launch = Self {
            name,
            program,
            cwd,
            args: argv.collect(),
            env,
            serial,
            cols: 100,
            rows: 30,
        };
        launch.validate()?;
        Ok(launch)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(is_valid_name(&self.name), "invalid session name");
        ensure!(
            self.cwd.to_str().is_some() && self.cwd.is_absolute() && self.cwd.is_dir(),
            "expected an existing UTF-8 working directory"
        );
        ensure!(
            self.program.to_str().is_some()
                && self.program.is_absolute()
                && executable(&self.program).as_ref() == Some(&self.program),
            "invalid absolute executable"
        );
        ensure!(
            (2..=300).contains(&self.cols) && (2..=120).contains(&self.rows),
            "invalid terminal size"
        );
        ensure!(
            self.args.iter().all(|arg| !arg.contains('\0')),
            "invalid argument"
        );
        for (key, value) in &self.env {
            ensure!(
                (ENVIRONMENT.contains(&key.as_str())
                    || matches!(key.as_str(), "TERM" | "SSH_AUTH_SOCK"))
                    && !value.contains('\0'),
                "invalid environment"
            );
        }
        Ok(())
    }

    pub fn command(&self) -> CommandBuilder {
        let mut command = CommandBuilder::new(&self.program);
        command.args(&self.args);
        command.cwd(&self.cwd);
        command.env_clear();
        for (name, value) in &self.env {
            command.env(name, value);
        }
        command
    }
}
