//! Command-line interface for the owner and the stdio bridge.

mod attach;
mod console;
mod control;
mod doctor;
mod serial;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use termshare_core::{ids::is_valid_name, policy::valid_input_lease_duration};

#[derive(Parser)]
#[command(
    version = env!("GIT_VERSION"),
    about,
    after_help = "Start with 'termshare daemon start'. Press Ctrl+] then d to detach or ? for help. Controllers can also press Ctrl+] then m for the menu or x then y to stop the session. Use 'termshare agents' to find a connected MCP bridge."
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
        /// Local Ctrl+KEY prefix for the menu, detach, stop and help.
        #[arg(long, default_value = "]", value_parser = prefix_key)]
        prefix: char,
        /// Run a serial client in a PTY. For managed close and reopen use 'termshare serial start'.
        #[arg(long)]
        serial: bool,
        /// Forward SSH_AUTH_SOCK from this caller.
        #[arg(long)]
        ssh_auth_sock: bool,
        /// Executable and separate arguments, passed without a shell.
        #[arg(last = true, required = true, value_name = "PROGRAM")]
        argv: Vec<String>,
    },
    /// Manage a pinned serial device without detaching the session.
    Serial(serial::Serial),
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
        /// Local Ctrl+KEY prefix for the menu, detach, stop and help.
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
        /// Lease duration from 1s to 3h, e.g. 90s, 45m or 3h.
        #[arg(long = "for", value_name = "DURATION", value_parser = lease_seconds)]
        seconds: u16,
        /// Allow agent input without a controller, even after its disconnect.
        #[arg(long)]
        allow_detached: bool,
    },
    /// Reclaim the keyboard and any delegated serial control.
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
    const INVALID: &str = "expected a duration from 1s to 3h, e.g. 90s, 45m or 3h";
    let (number, unit) = value
        .split_at_checked(value.len().saturating_sub(1))
        .ok_or(INVALID)?;
    let scale = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err(INVALID),
    };
    number
        .parse::<u16>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|&s| valid_input_lease_duration(Duration::from_secs(u64::from(s))))
        .ok_or(INVALID)
}

// The two manager tables reserve seven columns for the live countdown.
fn lease_countdown(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}:{:02}", seconds / 60, seconds % 60),
        _ => format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        ),
    }
}

pub async fn run() -> ExitCode {
    let command = match Command::try_parse() {
        Ok(command) => command,
        Err(error)
            if error.use_stderr()
                && std::env::args_os().nth(1).is_some_and(|s| s == "serial")
                && std::env::args_os().any(|s| s == "--json") =>
        {
            println!(
                "{}",
                serde_json::json!({"session_id": null, "error": {"code":"invalid_argument","message":error.to_string()}})
            );
            return ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    match control::execute(command).await {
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
    fn keyboard_turns_accept_whole_seconds_minutes_or_hours() {
        for (value, seconds) in [
            ("1s", 1),
            ("301s", 301),
            ("45m", 2700),
            ("3600s", 3600),
            ("60m", 3600),
            ("1h", 3600),
            ("2h", 7200),
            ("180m", 10_800),
            ("10800s", 10_800),
            ("3h", 10_800),
        ] {
            assert_eq!(lease_seconds(value), Ok(seconds));
        }
        for value in [
            "", "0m", "1h30m", "1.5m", "10801s", "181m", "4h", "65535h", "65536s", "é",
        ] {
            assert!(lease_seconds(value).is_err(), "{value}");
        }
    }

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
