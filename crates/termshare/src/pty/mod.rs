//! Native PTY adapters shared by all sessions.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
