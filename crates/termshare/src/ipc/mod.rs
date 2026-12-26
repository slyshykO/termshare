//! Local owner and agent connections.

pub mod agent;
pub mod client;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
pub mod wire;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

use std::{
    env,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use platform::Listener;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Owner,
    Agent,
}

impl Endpoint {
    fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
        }
    }

    fn record(self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.json", self.name()))
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    pid: u32,
    instance: String,
    token: String,
    // Older v1 records predate the explicit protocol field.
    #[serde(default = "legacy_protocol")]
    protocol: u8,
}

fn legacy_protocol() -> u8 {
    1
}

fn runtime_dir() -> Result<PathBuf> {
    let path = match env::var_os("TERMSHARE_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => platform::default_dir()?,
    };
    ensure!(path.is_absolute(), "runtime directory must be absolute");
    Ok(path)
}

pub fn detach(command: &mut Command) -> Result<()> {
    #[cfg(unix)]
    {
        platform::detach(command);
        Ok(())
    }
    #[cfg(windows)]
    platform::detach(command)
}

pub struct Runtime {
    dir: PathBuf,
    instance: String,
    _lock: File,
}

impl Runtime {
    pub fn acquire() -> Result<Self> {
        let dir = runtime_dir()?;
        platform::prepare(&dir).context("cannot prepare private runtime directory")?;
        let lock =
            platform::lock_file(&dir.join("daemon.lock")).context("cannot open daemon lock")?;
        lock.try_lock()
            .context("a daemon already holds the runtime lock")?;
        Ok(Self {
            dir,
            instance: Uuid::new_v4().simple().to_string(),
            _lock: lock,
        })
    }

    pub fn listen(&self, endpoint: Endpoint) -> Result<Listener> {
        Listener::bind(&self.dir, &self.instance, endpoint)
    }

    /// The owner record is published last, after both listeners are ready.
    pub fn publish(&self, endpoint: Endpoint) -> Result<String> {
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)
            .map_err(|_| anyhow::anyhow!("could not generate IPC credential"))?;
        let token: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        #[cfg(unix)]
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        #[cfg(windows)]
        let mut file = platform::record_file(&self.dir)?;
        platform::verify(file.path(), false).context("unsafe daemon credential file")?;
        let record = Record {
            pid: std::process::id(),
            instance: self.instance.clone(),
            token,
            protocol: wire::VERSION,
        };
        serde_json::to_writer(&mut file, &record)?;
        file.flush()?;
        file.persist(endpoint.record(&self.dir))?;
        Ok(record.token)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        for endpoint in [Endpoint::Owner, Endpoint::Agent] {
            let _ = fs::remove_file(endpoint.record(&self.dir));
        }
    }
}

fn read_record(dir: &Path, endpoint: Endpoint) -> Result<Record> {
    platform::verify(dir, true)?;
    let path = endpoint.record(dir);
    platform::verify(&path, false)?;
    let record: Record = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        record.protocol == wire::VERSION,
        "daemon uses IPC v{}, this client needs v{}. Stop the old daemon with its matching binary before upgrading",
        record.protocol,
        wire::VERSION
    );
    ensure!(
        record.instance.len() == 32 && record.instance.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid daemon instance"
    );
    Ok(record)
}
