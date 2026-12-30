//! Command-line interface for the owner and the stdio bridge.

mod attach;
mod console;
mod control;
mod doctor;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use termshare_core::ids::is_valid_name;

#[derive(Parser)]
#[command(
    version = env!("GIT_VERSION"),
    about,
    after_help = "Start with 'termshare daemon start'. In an attachment press Ctrl+] then m for the controller menu, d to detach or ? for help. Use 'termshare agents' to find a connected MCP bridge."
)]
enum Command {
    /// Manage the per-user daemon.
    #[command(subcommand)]
    Daemon(Daemon),
    /// Monitor sessions and manage MCP observation and keyboard access.
    Ui,
    /// Create a private session and attach unless detached.
    Run {
        #[arg(long, value_parser = name)]
        name: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        detached: bool,
        /// Local Ctrl+KEY prefix for the controller menu, detach and help.
        #[arg(long, default_value = "]", value_parser = prefix_key)]
        prefix: char,
        /// Use conservative settings for a serial client.
        #[arg(long)]
        serial: bool,
        /// Forward SSH_AUTH_SOCK from this caller.
        #[arg(long)]
        ssh_auth_sock: bool,
        /// Executable and separate arguments, passed without a shell.
        #[arg(last = true, required = true, value_name = "PROGRAM")]
        argv: Vec<String>,
    },
    /// List sessions.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Inspect one session.
    Info {
        session: String,
        #[arg(long)]
        json: bool,
    },
    /// Attach as the human controller or a read-only viewer.
    Attach {
        session: String,
        #[arg(long)]
        view: bool,
        /// Local Ctrl+KEY prefix for the controller menu, detach and help.
        #[arg(long, default_value = "]", value_parser = prefix_key)]
        prefix: char,
    },
    /// Read the plain transcript.
    Log {
        session: String,
        #[arg(long, default_value_t = 100)]
        tail: usize,
        #[arg(long)]
        follow: bool,
    },
    /// Diagnose daemon connectivity, MCP bridges and session access.
    Doctor {
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List connected bridges and their grants.
    Agents {
        #[arg(long)]
        json: bool,
    },
    /// Grant a bridge access to future output.
    Share {
        session: String,
        bridge: String,
        /// Also expose all retained transcript history.
        #[arg(long)]
        history: bool,
        /// Also expose the current screen, including older text.
        #[arg(long)]
        screen: bool,
    },
    /// Grant temporary input control to an observing bridge.
    Give {
        session: String,
        bridge: String,
        /// Lease duration from 1s to 300s.
        #[arg(long = "for", value_name = "DURATION", value_parser = lease_seconds)]
        seconds: u16,
        /// Allow agent input without a controller, even after its disconnect.
        #[arg(long)]
        allow_detached: bool,
    },
    /// Reclaim input control.
    Take { session: String },
    /// Remove all bridge access to a session.
    Revoke { session: String, bridge: String },
    /// Stop the session and reap its child.
    Stop { session: String },
    /// Serve one MCP bridge over stdio.
    Mcp {
        #[arg(long, value_parser = name)]
        label: String,
    },
}

#[derive(Subcommand)]
enum Daemon {
    /// Start in the background.
    Start,
    /// Run in the foreground.
    Serve,
    /// Inspect daemon status.
    Status,
    /// Shut down the daemon.
    Stop {
        /// Also terminate live sessions.
        #[arg(long)]
        force: bool,
    },
}

fn prefix_key(value: &str) -> Result<char, &'static str> {
    let c = value
        .parse::<char>()
        .map_err(|_| "expected a single control key")?
        .to_ascii_uppercase();
    if matches!(c, 'A'..='Z' | ']') && !matches!(c, 'I' | 'M' | 'J') {
        Ok(c)
    } else {
        Err("expected ] or a letter other than I, J or M (Tab and Enter)")
    }
}

fn name(value: &str) -> Result<String, &'static str> {
    if is_valid_name(value) {
        Ok(value.to_owned())
    } else {
        Err("expected 1–48 ASCII letters, digits, underscores or hyphens, starting with a letter")
    }
}

fn lease_seconds(value: &str) -> Result<u16, &'static str> {
    value
        .strip_suffix('s')
        .and_then(|s| s.parse().ok())
        .filter(|s| (1..=300).contains(s))
        .ok_or("expected a duration from 1s to 300s")
}

pub async fn run() -> ExitCode {
    match control::execute(Command::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("termshare: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_preserves_child_arguments() {
        let Command::Run { argv, .. } = Command::try_parse_from([
            "termshare",
            "run",
            "--name",
            "uart",
            "--",
            "my client",
            "-p",
            "",
            "--help",
        ])
        .unwrap() else {
            panic!("expected run")
        };
        assert_eq!(argv, ["my client", "-p", "", "--help"]);
    }
}
