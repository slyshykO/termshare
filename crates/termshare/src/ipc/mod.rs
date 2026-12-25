//! Local owner and agent connections.

mod client;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
mod wire;
