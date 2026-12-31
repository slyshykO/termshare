//! Owner-only managed serial commands. Never retry a mutation after an IPC loss.
use super::{attach, lease_seconds, name, prefix_key};
use crate::ipc::{
    client::Client,
    wire::{Owner, PortChange, Rejected, SerialStatus},
};
use anyhow::{Result, ensure};
use clap::{
    Args, Subcommand,
    builder::{PossibleValuesParser, TypedValueParser},
};
use serde_json::{Value, json};
use termshare_serial_protocol::{Ending, Flow, LINE_WARNING, Parity, Settings};

#[derive(Args)]
#[command(
    after_help = "Keep termshare-serial beside the daemon executable. Use start --closed to defer device access.
Opening or closing may pulse DTR/RTS and reset the board. Ctrl+X is device input here.
Wait for closed before using another tool. Exit that tool before open.
With a controller attached, share grants observation, serial grant allows open/close,
and give starts a keyboard turn. After reopening, use give again for agent input."
)]
pub(super) struct Serial {
    /// Print one machine-readable result. Starting in JSON mode implies --detached.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Start a managed session. Opening the port may reset the board.
    Start {
        #[arg(long, value_parser = name)]
        name: String,
        /// One literal absolute device path or Windows COM name.
        #[arg(short, long)]
        port: String,
        /// Leave the port closed until an explicit open.
        #[arg(long)]
        closed: bool,
        /// Print the session UUID without attaching.
        #[arg(long)]
        detached: bool,
        #[arg(long, default_value = "]", value_parser = prefix_key)]
        prefix: char,
        #[arg(short, long, default_value_t = 115200, value_parser = clap::value_parser!(u32).range(1..))]
        baud: u32,
        #[arg(long, default_value = "8", value_parser = clap::value_parser!(u8).range(5..=8))]
        databits: u8,
        #[arg(long, default_value = "1", value_parser = clap::value_parser!(u8).range(1..=2))]
        stopbits: u8,
        #[arg(long, default_value = "none", value_parser = PossibleValuesParser::new(["none","odd","even"])
            .map(|s| match s.as_str() { "odd" => Parity::Odd, "even" => Parity::Even, _ => Parity::None }))]
        parity: Parity,
        #[arg(long, default_value = "none", value_parser = PossibleValuesParser::new(["none","software","hardware"])
            .map(|s| match s.as_str() { "software" => Flow::Software, "hardware" => Flow::Hardware, _ => Flow::None }))]
        flow: Flow,
        /// Translate each CR once. Explicit LF bytes pass through.
        #[arg(long, default_value = "cr", value_parser = PossibleValuesParser::new(["cr","lf","crlf"])
            .map(|s| match s.as_str() { "lf" => Ending::Lf, "crlf" => Ending::Crlf, _ => Ending::Cr }))]
        enter: Ending,
        /// Include transmitted bytes in the shared output after acknowledgement.
        #[arg(short, long)]
        echo: bool,
    },
    /// Show the port, line settings, revision, last error and hardware grant.
    Status { session: String },
    /// Reacquire the pinned device. This may reset the board.
    Open(Target),
    /// Release the port and end the keyboard turn. Keep the session running.
    Close(Target),
    /// Delegate hardware control to one observing bridge with a controller attached.
    Grant {
        #[command(flatten)]
        target: Target,
        bridge: String,
        /// Duration from 1s to 300s. Does not grant keyboard input.
        #[arg(long = "for", value_parser = control_seconds, value_name = "DURATION")]
        seconds: u16,
    },
    /// Withdraw hardware control only. Observation and keyboard access are unchanged.
    Revoke {
        #[command(flatten)]
        target: Target,
        bridge: String,
    },
}

#[derive(Args)]
struct Target {
    session: String,
    /// Require this port revision. Defaults to the revision just read from the daemon.
    #[arg(long)]
    expected_revision: Option<u64>,
}

fn control_seconds(s: &str) -> Result<u16, &'static str> {
    lease_seconds(s)
        .ok()
        .filter(|&n| {
            termshare_core::policy::valid_serial_duration(std::time::Duration::from_secs(n.into()))
        })
        .ok_or("expected a duration from 1s to 300s")
}

async fn mutation(client: &mut Client, op: Owner) -> Result<SerialStatus> {
    client.call(op).await.map_err(|error| {
        if error.is::<Rejected>() {
            error
        } else {
            Rejected::new(
                "outcome_unknown",
                "lost the daemon reply, inspect serial status before taking further action",
            )
            .into()
        }
    })
}

async fn request(
    client: &mut Client,
    command: Operation,
    id: &mut Option<String>,
) -> Result<SerialStatus> {
    let ping: Value = client.call(Owner::Ping {}).await?;
    ensure!(
        ping["serial_control_v1"] == true,
        Rejected::new(
            "unsupported_operation",
            "this daemon does not support managed serial sessions"
        )
    );
    let target = match command {
        Operation::Start {
            name,
            port,
            closed,
            baud,
            databits,
            stopbits,
            flow,
            parity,
            enter,
            echo,
            ..
        } => {
            let settings = Settings {
                baud,
                databits,
                stopbits,
                flow,
                parity,
                enter,
                echo,
            };
            let created = mutation(
                client,
                Owner::SerialStart {
                    name,
                    target: port,
                    settings,
                },
            )
            .await?;
            *id = Some(created.session_id.clone());
            if closed {
                return Ok(created);
            }
            eprintln!("{LINE_WARNING}");
            return mutation(
                client,
                Owner::SerialOpen(PortChange {
                    session_id: created.session_id,
                    expected_revision: created.revision,
                }),
            )
            .await;
        }
        Operation::Status { session } => {
            return client
                .call(Owner::SerialStatus {
                    session_id: session,
                })
                .await;
        }
        Operation::Open(ref t)
        | Operation::Close(ref t)
        | Operation::Grant { target: ref t, .. }
        | Operation::Revoke { target: ref t, .. } => t,
    };
    let status: SerialStatus = client
        .call(Owner::SerialStatus {
            session_id: target.session.clone(),
        })
        .await?;
    let session_id = status.session_id;
    *id = Some(session_id.clone());
    let expected_revision = target.expected_revision.unwrap_or(status.revision);
    let op = match command {
        Operation::Open(_) => {
            eprintln!("{LINE_WARNING}");
            Owner::SerialOpen(PortChange {
                session_id,
                expected_revision,
            })
        }
        Operation::Close(_) => {
            eprintln!(
                "{LINE_WARNING} Closing ends any keyboard turn. A dispatched write may still finish."
            );
            Owner::SerialClose(PortChange {
                session_id,
                expected_revision,
            })
        }
        Operation::Grant {
            bridge, seconds, ..
        } => {
            eprintln!("{LINE_WARNING} Granting hardware control only.");
            Owner::SerialGrant {
                session_id,
                bridge_id: bridge,
                expected_revision,
                ttl_ms: u64::from(seconds) * 1000,
            }
        }
        Operation::Revoke { bridge, .. } => Owner::SerialRevoke {
            session_id,
            bridge_id: bridge,
            expected_revision,
        },
        _ => unreachable!(),
    };
    mutation(client, op).await
}

pub(super) async fn run(serial: Serial) -> Result<()> {
    let Serial { json, command } = serial;
    let start = matches!(command, Operation::Start { .. });
    let attach = match &command {
        Operation::Start {
            detached: false,
            prefix,
            ..
        } if !json => Some(*prefix),
        _ => None,
    };
    let mut id = None;
    let result = async {
        let mut client = Client::connect().await?;
        let status = request(&mut client, command, &mut id).await?;
        Ok::<_, anyhow::Error>((client, status))
    }
    .await;
    let (client, status) = match result {
        Ok(pair) => pair,
        Err(error) => {
            let code = error
                .downcast_ref::<Rejected>()
                .map_or("daemon_unavailable", |e| &e.code);
            let mut message = error.to_string();
            if start && let Some(session) = &id {
                message.push_str(&format!(". Session {session} exists. Check 'termshare serial status {session}' before retrying 'termshare serial open {session}'."));
                if !json {
                    println!("{session}");
                }
            }
            if json {
                println!(
                    "{}",
                    json!({"session_id": id, "error": {"code": code, "message": message}})
                );
            }
            anyhow::bail!("{code}: {message}");
        }
    };
    if json {
        println!("{}", serde_json::to_string(&status)?);
    } else if start {
        println!("{}", status.session_id);
    } else {
        println!(
            "{}  {}  session={}  port={}  revision={}  pid={}",
            status.name,
            status.session_id,
            status.session_state,
            json!(status.state).as_str().unwrap(),
            status.revision,
            status.pid
        );
        println!(
            "Target {:?}  settings={}  stream_start={}",
            status.target,
            json!(status.settings),
            status.stream_start
        );
        if let Some(identity) = &status.identity {
            println!("Pinned device {}", json!(identity));
        }
        if let Some(turn) = &status.control {
            println!(
                "Serial control {}  {}s remaining",
                turn.bridge_id,
                turn.remaining_ms.div_ceil(1000)
            );
        } else {
            println!("Serial control owner only");
        }
        if let Some(code) = status.last_error {
            println!("Last port error {}", json!(code));
        }
        if status.uncertain_write {
            eprintln!("Input delivery uncertain. Inspect the device before using 'take'.");
        }
    }
    if let Some(prefix) = attach {
        attach::run(client, status.session_id, false, prefix).await?;
    }
    Ok(())
}
