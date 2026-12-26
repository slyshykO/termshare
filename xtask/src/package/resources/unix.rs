use super::Sample;
use anyhow::{Result, ensure};
use std::io;

pub(super) fn alive(pid: u32) -> Result<bool> {
    let pid = libc::pid_t::try_from(pid)?;
    ensure!(pid > 0, "missing child PID");
    // SAFETY: signal zero checks one positive PID without delivering a signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        _ => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn measure(pid: u32) -> Result<Sample> {
    use anyhow::Context;
    use std::{fs, path::PathBuf};

    let dir = PathBuf::from(format!("/proc/{pid}"));
    let stat = fs::read_to_string(dir.join("stat"))?;
    // The parenthesized process name can itself contain spaces and ')'.
    // Fields 14 and 15 are user and system ticks. The suffix starts at field 3.
    let mut fields = stat
        .rsplit_once(')')
        .context("invalid process stat")?
        .1
        .split_whitespace();
    let user: u64 = fields.nth(11).context("missing user time")?.parse()?;
    let system: u64 = fields.next().context("missing system time")?.parse()?;
    // SAFETY: _SC_CLK_TCK is a valid sysconf selector with no pointer arguments.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    ensure!(hz > 0, "invalid clock tick frequency");

    let status = fs::read_to_string(dir.join("status"))?;
    let counter = |field: &str| -> Result<u64> {
        Ok(status
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .and_then(|line| line.split_whitespace().next())
            .with_context(|| format!("missing {field} in process status"))?
            .parse()?)
    };
    Ok(Sample {
        cpu_ms: (user + system) as f64 * 1000.0 / hz as f64,
        threads: counter("Threads:")? as usize,
        handles: fs::read_dir(dir.join("fd"))?.count(),
        peak_bytes: counter("VmHWM:")? * 1024,
    })
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc still exposes the native Mach timebase conversion.
pub(super) fn measure(pid: u32) -> Result<Sample> {
    use std::{mem, ptr};

    let pid = libc::pid_t::try_from(pid)?;
    // SAFETY: the three native output structures contain only integer fields.
    // The flavor constants and buffer sizes match their corresponding types.
    unsafe {
        let mut task: libc::proc_taskinfo = mem::zeroed();
        let size = size_of::<libc::proc_taskinfo>() as i32;
        let mut usage: libc::rusage_info_v4 = mem::zeroed();
        let mut timebase: libc::mach_timebase_info = mem::zeroed();
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            ptr::from_mut(&mut task).cast(),
            size,
        ) != size
            || libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, ptr::from_mut(&mut usage).cast())
                != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        ensure!(
            libc::mach_timebase_info(&mut timebase) == 0 && timebase.denom > 0,
            "no Mach timebase"
        );

        // A null buffer reports estimated space. Only the filled buffer tells
        // us how many descriptors are actually open.
        let bytes = libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, ptr::null_mut(), 0);
        ensure!(bytes > 0, "could not size file descriptor list");
        let mut descriptors = vec![0u8; bytes as usize];
        let used = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            descriptors.as_mut_ptr().cast(),
            bytes,
        );
        ensure!(used > 0, "could not read file descriptors");
        Ok(Sample {
            cpu_ms: (task.pti_total_user + task.pti_total_system) as f64
                * f64::from(timebase.numer)
                / f64::from(timebase.denom)
                / 1e6,
            threads: task.pti_threadnum.try_into()?,
            handles: (used / libc::PROC_PIDLISTFD_SIZE) as usize,
            peak_bytes: usage.ri_lifetime_max_phys_footprint,
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn measure(_: u32) -> Result<Sample> {
    anyhow::bail!("resource measurements support Linux, macOS and Windows")
}
