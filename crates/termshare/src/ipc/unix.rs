//! Owner-verified Unix sockets and peer credentials.
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use rustix::process::{geteuid, setsid};
use tokio::net::{UnixListener, UnixStream};

use super::{Endpoint, Record};

pub fn default_dir() -> Result<PathBuf> {
    if let Some(path) = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        && path.is_absolute()
        && verify(&path, true).is_ok()
    {
        return Ok(path.join("termshare"));
    }
    Ok(PathBuf::from(env::var_os("HOME").context("HOME is unset")?).join(".termshare"))
}

pub fn verify(path: &Path, directory: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let kind = if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    let mode = if directory { 0o700 } else { 0o600 };
    ensure!(
        kind && meta.uid() == geteuid().as_raw() && meta.mode() & 0o777 == mode,
        "unsafe owner, permissions or type for {}",
        path.display()
    );
    Ok(())
}

pub fn prepare(dir: &Path) -> Result<()> {
    if let Err(e) = DirBuilder::new().mode(0o700).create(dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    verify(dir, true)
}

pub fn lock_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    verify(path, false)?;
    Ok(file)
}

pub fn detach(command: &mut Command) {
    // SAFETY: setsid is async-signal-safe and the hook touches no shared state.
    unsafe {
        command.pre_exec(|| setsid().map(|_| ()).map_err(Into::into));
    }
}

fn socket(dir: &Path, endpoint: Endpoint) -> PathBuf {
    dir.join(format!("{}.sock", endpoint.name()))
}

fn check_socket(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.file_type().is_socket()
            && meta.uid() == geteuid().as_raw()
            && meta.mode() & 0o777 == 0o600,
        "unsafe socket"
    );
    Ok(())
}

fn check_peer(stream: UnixStream) -> Result<UnixStream> {
    ensure!(
        stream.peer_cred()?.uid() == geteuid().as_raw(),
        "wrong peer UID"
    );
    Ok(stream)
}

pub struct Listener {
    inner: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub fn bind(dir: &Path, _: &str, endpoint: Endpoint) -> Result<Self> {
        let path = socket(dir, endpoint);
        // Only reached with the singleton lock held.
        if fs::symlink_metadata(&path).is_ok() {
            check_socket(&path)?;
            match std::os::unix::net::UnixStream::connect(&path) {
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(&path)?,
                _ => bail!("socket still in use"),
            }
        }
        let inner = UnixListener::bind(&path)
            .context("cannot bind local socket, check runtime path length")?;
        let listener = Self { inner, path };
        fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    pub async fn accept(&mut self) -> Result<UnixStream> {
        check_peer(self.inner.accept().await?.0)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub type Client = UnixStream;

pub(super) async fn open(dir: &Path, _: &Record, endpoint: Endpoint) -> Result<Client> {
    let path = socket(dir, endpoint);
    check_socket(&path)?;
    check_peer(UnixStream::connect(path).await?)
}
