//! Local byte pipes restricted to the current logon. Rendezvous files are
//! private to the user so they can be recovered after logout or a crash.

use std::{
    env,
    ffi::{OsString, c_void},
    fs::{self, File},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr::{addr_of_mut, null_mut},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        LocalFree, SetHandleInformation,
    },
    Security::{Authorization::*, *},
    Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_ALWAYS,
    },
    System::{Pipes::GetNamedPipeServerProcessId, Threading::*},
};

use super::{Endpoint, Record};

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: created only from LocalAlloc-backed Win32 API outputs.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// SAFETY: the SID must remain valid for the duration of this call.
unsafe fn sid_string(sid: PSID) -> Result<String> {
    let mut raw = null_mut();
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut raw))?;
        let _owned = Local(raw.cast());
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        Ok(OsString::from_wide(std::slice::from_raw_parts(raw, len))
            .into_string()
            .unwrap())
    }
}

fn identity(logon: bool) -> Result<String> {
    // SAFETY: token is owned, the aligned buffer holds the returned token
    // structure and its SID, and no borrowed pointers escape the function.
    unsafe {
        let mut handle = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut handle,
        ))?;
        let _token = OwnedHandle::from_raw_handle(handle);
        let class = if logon { TokenLogonSid } else { TokenUser };
        let mut size = 0;
        GetTokenInformation(handle, class, null_mut(), 0, &mut size);
        ensure!(size > 0, "missing token identity");
        let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        let ptr = data.as_mut_ptr().cast();
        check(GetTokenInformation(handle, class, ptr, size, &mut size))?;
        let sid = if logon {
            let groups = &*ptr.cast::<TOKEN_GROUPS>();
            ensure!(groups.GroupCount == 1, "missing logon SID");
            groups.Groups[0].Sid
        } else {
            (*ptr.cast::<TOKEN_USER>()).User.Sid
        };
        sid_string(sid)
    }
}

fn restricted<T>(
    sddl: &str,
    create: impl FnOnce(*mut SECURITY_ATTRIBUTES) -> io::Result<T>,
) -> Result<T> {
    let wide: Vec<_> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: nul-terminated SDDL and valid out pointer. The descriptor stays
    // alive until the synchronous object-creation call returns.
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
    }
    let _owned = Local(descriptor);
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    Ok(create(&mut attrs)?)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub fn default_dir() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is unset")?)
            .join("termshare"),
    )
}

pub fn prepare(dir: &Path) -> Result<()> {
    let user = identity(false)?;
    if !dir.try_exists()? {
        let path = wide(dir);
        restricted(&format!("O:{user}D:P(A;OICI;FA;;;{user})"), |attrs| {
            // SAFETY: path and security attributes live throughout CreateDirectoryW.
            match check(unsafe { CreateDirectoryW(path.as_ptr(), attrs) }) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                result => result,
            }
        })?;
    }
    verify(dir, true)
}

pub fn verify(path: &Path, directory: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && meta.is_dir() == directory,
        "unsafe runtime path"
    );
    let path = wide(path);
    let user = identity(false)?;
    // SAFETY: owner and ACL borrow the returned descriptor. Only inspect the
    // single permitted ACCESS_ALLOWED_ACE and release the descriptor last.
    unsafe {
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut descriptor = null_mut();
        let err = GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err as i32).into());
        }
        let _owned = Local(descriptor);
        ensure!(
            !owner.is_null() && sid_string(owner)? == user,
            "wrong runtime owner"
        );
        ensure!(
            !acl.is_null() && (*acl).AceCount == 1,
            "runtime ACL must be private"
        );
        let mut raw = null_mut();
        check(GetAce(acl, 0, &mut raw))?;
        let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
        ensure!(
            (*ace).Header.AceType == 0 && sid_string(addr_of_mut!((*ace).SidStart).cast())? == user,
            "runtime ACL must allow only its owner"
        );
    }
    Ok(())
}

// An elevated process may default to the Administrators group as file
// owner. Specify the user at creation time, even under a private parent.
fn file_acl() -> Result<String> {
    let user = identity(false)?;
    Ok(format!("O:{user}D:P(A;;FA;;;{user})"))
}

fn open_file(path: &Path, attrs: *mut SECURITY_ATTRIBUTES, new_record: bool) -> io::Result<File> {
    let path = wide(path);
    let mut share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    if new_record {
        share |= FILE_SHARE_DELETE; // permit atomic rename of the open file
    }
    // SAFETY: restricted supplies a live descriptor for this synchronous
    // call. Transfer the resulting owned handle to File exactly once.
    unsafe {
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            share,
            attrs,
            if new_record { CREATE_NEW } else { OPEN_ALWAYS },
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}

pub fn record_file(dir: &Path) -> Result<tempfile::NamedTempFile> {
    restricted(&file_acl()?, |attrs| {
        tempfile::Builder::new().make_in(dir, |path| open_file(path, attrs, true))
    })
}

pub fn lock_file(path: &Path) -> Result<File> {
    let file = restricted(&file_acl()?, |attrs| open_file(path, attrs, false))?;
    verify(path, false)?;
    Ok(file)
}

pub fn detach(command: &mut Command) -> Result<()> {
    // Redirecting stdio alone can still pass inheritable copies of the
    // caller's pipes through CreateProcess. That would keep a capturing
    // parent waiting for EOF for the entire lifetime of the daemon.
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // SAFETY: the standard handles remain open during this call.
            check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) })?;
        }
    }
    // DETACHED_PROCESS already separates the daemon from the caller's
    // console. CREATE_NEW_PROCESS_GROUP also makes descendants ignore Ctrl+C.
    command.creation_flags(DETACHED_PROCESS);
    Ok(())
}

fn pipe_name(instance: &str, endpoint: Endpoint) -> String {
    format!(r"\\.\pipe\termshare-{}-{}", instance, endpoint.name())
}

fn listen(name: &str, acl: &str, first: bool) -> Result<NamedPipeServer> {
    restricted(acl, |attrs| {
        // SAFETY: restricted supplies a live SECURITY_ATTRIBUTES descriptor.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, attrs.cast())
        }
    })
}

pub struct Listener {
    name: String,
    acl: String,
    server: NamedPipeServer,
}

impl Listener {
    pub fn bind(_: &Path, instance: &str, endpoint: Endpoint) -> Result<Self> {
        let name = pipe_name(instance, endpoint);
        let acl = format!("D:P(A;;GA;;;{})", identity(true)?);
        let server = listen(&name, &acl, true)?;
        Ok(Self { name, acl, server })
    }

    pub async fn accept(&mut self) -> Result<NamedPipeServer> {
        self.server.connect().await?;
        let next = listen(&self.name, &self.acl, false)?;
        Ok(std::mem::replace(&mut self.server, next))
    }
}

pub type Client = NamedPipeClient;

pub(super) async fn open(_: &Path, record: &Record, endpoint: Endpoint) -> Result<Client> {
    let name = pipe_name(&record.instance, endpoint);
    let client = loop {
        match ClientOptions::new().open(&name) {
            Ok(client) => break client,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(10)).await
            }
            Err(e) => return Err(e.into()),
        }
    };
    let mut pid = 0;
    // SAFETY: the client holds the pipe handle for the duration of the call.
    check(unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) })?;
    ensure!(pid == record.pid, "wrong pipe server process");
    Ok(client)
}
