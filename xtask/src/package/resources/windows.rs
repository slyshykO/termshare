use super::Sample;
use anyhow::{Context, Result, bail};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{
            GetProcessHandleCount, GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION,
            PROCESS_SYNCHRONIZE, PROCESS_VM_READ, WaitForSingleObject,
        },
    },
};

fn open(pid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: a successful OpenProcess transfers a new handle to the caller.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(super) fn alive(pid: u32) -> Result<bool> {
    let process = match open(pid, PROCESS_SYNCHRONIZE) {
        Ok(handle) => handle,
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    // SAFETY: the owned process handle has SYNCHRONIZE access throughout the wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        _ => Err(io::Error::last_os_error().into()),
    }
}

fn threads(pid: u32) -> Result<usize> {
    // SAFETY: the snapshot is owned until enumeration finishes. The output
    // structure is writable and its size is set as required by Process32FirstW.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let snapshot = OwnedHandle::from_raw_handle(handle);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while more != 0 {
            if entry.th32ProcessID == pid {
                return Ok(entry.cntThreads as usize);
            }
            more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
    }
    bail!("process {pid} missing from process snapshot")
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

pub(super) fn measure(pid: u32) -> Result<Sample> {
    let process = open(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)
        .context("opening daemon for resource measurements")?;
    let handle = process.as_raw_handle();
    let mut handles = 0;
    let mut memory = PROCESS_MEMORY_COUNTERS::default();
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: process remains open and every out pointer refers to a distinct
    // local of the required size. FILETIME counts intervals of 100 ns.
    unsafe {
        if GetProcessHandleCount(handle, &mut handles) == 0
            || K32GetProcessMemoryInfo(
                handle,
                &mut memory,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ) == 0
            || GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) == 0
        {
            return Err(io::Error::last_os_error()).context("reading process counters");
        }
    }
    Ok(Sample {
        cpu_ms: (ticks(kernel) + ticks(user)) as f64 / 10_000.0,
        threads: threads(pid)?,
        handles: handles as usize,
        peak_bytes: memory.PeakWorkingSetSize as u64,
    })
}
