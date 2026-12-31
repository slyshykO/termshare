//! Owner requests for session and access management.
use std::{
    env,
    io::{self, Write},
    process::{self, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::{Instant, sleep};

use super::{Command, Daemon, attach, console};
use crate::{
    daemon,
    ipc::{
        self,
        client::Client,
        wire::{BridgeInfo, Info, InputStatus, Launch, LogPage, Owner},
    },
};

pub(super) async fn execute(command: Command) -> Result<()> {
    match command {
        Command::Daemon(Daemon::Serve) => daemon::serve().await?,
        Command::Daemon(Daemon::Start) => start().await?,
        Command::Daemon(Daemon::Status) => {
            let status: Value = Client::connect().await?.call(Owner::Ping {}).await?;
            println!(
                "running pid={} sessions={} daemon={} client={} ipc=v{}",
                status["pid"],
                status["sessions"],
                status["version"].as_str().unwrap_or("unknown"),
                env!("GIT_VERSION"),
                status["protocol"].as_u64().unwrap_or(1)
            );
        }
        Command::Daemon(Daemon::Stop { force }) => Client::connect().await?.shutdown(force).await?,
        Command::Serial(serial) => super::serial::run(serial).await?,
        Command::Ui => super::ui::run().await?,
        Command::Run {
            name,
            cwd,
            argv,
            detached,
            prefix,
            serial,
            ssh_auth_sock,
        } => {
            let mut launch = Launch::capture(name, cwd, argv, serial, ssh_auth_sock)?;
            if !detached && let Ok(size) = console::size() {
                (launch.cols, launch.rows) = size;
            }
            #[derive(Deserialize)]
            struct Created {
                session_id: String,
            }
            let mut client = Client::connect().await?;
            let created: Created = client.call(Owner::Create(launch)).await?;
            println!("{}", created.session_id);
            if !detached {
                attach::run(client, created.session_id, false, prefix).await?;
            }
        }
        Command::Attach {
            session,
            view,
            prefix,
        } => {
            attach::run(Client::connect().await?, session, view, prefix).await?;
        }
        Command::Take { session } => {
            let status = Client::connect()
                .await?
                .call::<InputStatus>(Owner::Take {
                    session_id: session,
                })
                .await?;
            eprintln!("Input reclaimed. Check for partially typed input.");
            warn_status(&status);
        }
        Command::List { json } => {
            let sessions: Vec<Info> = Client::connect().await?.call(Owner::List {}).await?;
            if json {
                println!("{}", serde_json::to_string(&sessions)?);
            } else {
                for session in sessions {
                    show(&session);
                }
            }
        }
        Command::Info { session, json } => {
            let info: Info = Client::connect()
                .await?
                .call(Owner::Info {
                    session_id: session,
                })
                .await?;
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                show(&info);
            }
        }
        Command::Log {
            session,
            tail,
            follow,
        } => log(session, tail, follow).await?,
        Command::Stop { session } => {
            Client::connect()
                .await?
                .call::<()>(Owner::Stop {
                    session_id: session,
                })
                .await?
        }
        Command::Mcp { label } => crate::mcp::serve(label).await?,
        Command::Doctor { session, json } => super::doctor::run(session, json).await?,
        Command::Agents { json } => {
            let bridges: Vec<BridgeInfo> = Client::connect().await?.call(Owner::Agents {}).await?;
            if json {
                println!("{}", serde_json::to_string(&bridges)?);
            } else {
                for bridge in bridges {
                    println!(
                        "{}  label={} (untrusted)  age={}s",
                        bridge.bridge_id, bridge.label, bridge.age_secs
                    );
                    for grant in bridge.grants {
                        println!(
                            "  {}  {}  history={}  screen={}{}",
                            grant.session_id,
                            grant.name,
                            grant.history,
                            grant.screen,
                            grant
                                .remaining_ms
                                .map(|ms| format!("  input={}s", ms.div_ceil(1000)))
                                .unwrap_or_default()
                        );
                    }
                }
            }
        }
        Command::Share {
            session,
            bridge,
            history,
            screen,
        } => {
            let mut client = Client::connect().await?;
            eprintln!("Sharing future output, including any echoed input.");
            if history {
                eprintln!("--history also exposes the entire retained transcript.");
            }
            if screen {
                eprintln!("--screen also exposes the current screen, including older text.");
            }
            let status = client
                .call::<InputStatus>(Owner::Share {
                    session_id: session,
                    bridge_id: bridge,
                    history,
                    screen,
                })
                .await?;
            warn_status(&status);
        }
        Command::Revoke { session, bridge } => {
            let status = Client::connect()
                .await?
                .call::<InputStatus>(Owner::Revoke {
                    session_id: session,
                    bridge_id: bridge,
                })
                .await?;
            eprintln!("Access revoked. Check for partially typed input.");
            warn_status(&status);
        }
        Command::Give {
            session,
            bridge,
            seconds,
            allow_detached,
        } => {
            let mut client = Client::connect().await?;
            eprintln!("Grant input only at a clean prompt. The bridge can execute commands.");
            if allow_detached {
                eprintln!("Input will remain enabled without an attached controller.");
            }
            client
                .call::<()>(Owner::Give {
                    session_id: session,
                    bridge_id: bridge,
                    ttl_ms: u64::from(seconds) * 1000,
                    allow_detached,
                })
                .await?;
            eprintln!("Input granted for {seconds}s. Use 'take' to reclaim it.");
        }
    }
    Ok(())
}

fn warn_status(status: &InputStatus) {
    if status.in_flight {
        eprintln!("An already dispatched PTY write may still finish.");
    }
    if status.uncertain {
        eprintln!("Input delivery was uncertain. Inspect the device before continuing.");
    }
}

fn show(info: &Info) {
    warn_status(&info.input);
    println!(
        "{}  {}  {}  pid={}  {}x{}  viewers={}  shared={}  writer={}{}{}{}",
        info.session_id,
        info.name,
        info.state,
        info.pid,
        info.cols,
        info.rows,
        info.viewers,
        info.shared,
        if info.input.holder.is_some() {
            format!(
                "{} ({}s)",
                info.writer.as_deref().unwrap_or("-"),
                info.input.remaining_secs
            )
        } else {
            info.writer.clone().unwrap_or_else(|| "-".into())
        },
        if info.serial { "  serial" } else { "" },
        info.exit_code
            .map(|code| format!("  exit={code}"))
            .unwrap_or_default(),
        if info.incomplete { "  incomplete" } else { "" }
    );
}

async fn start() -> Result<()> {
    if let Ok(existing) = Client::connect().await {
        println!("already running pid={}", existing.pid);
        return Ok(());
    }
    let mut command = process::Command::new(env::current_exe()?);
    command
        .args(["daemon", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ipc::detach(&mut command)?;
    let mut child = command.spawn().context("could not start daemon")?;
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(client) = Client::connect().await {
            println!("running pid={}", client.pid);
            return Ok(());
        }
        if child.try_wait()?.is_some() || Instant::now() >= deadline {
            bail!("daemon failed to start, run 'termshare daemon serve' for diagnostics");
        }
        sleep(Duration::from_millis(25)).await;
    }
}

async fn log(mut session: String, tail: usize, follow: bool) -> Result<()> {
    let mut client = Client::connect().await?;
    let mut cursor = None;
    let mut snapshot = None;
    loop {
        let page: LogPage = client
            .call(Owner::Log {
                session_id: session,
                tail: cursor.is_none().then_some(tail),
                cursor,
            })
            .await?;
        // Pin both the UUID and the initial end. A reused alias must never
        // redirect a follower, and a hot producer cannot extend a plain tail.
        session = page.session_id;
        let end = *snapshot.get_or_insert(page.end.parse::<u64>()?);
        let start = page.start.parse::<u64>()?;
        let next = page.next.parse::<u64>()?;
        if page.dropped != "0" {
            eprintln!("termshare: {} transcript bytes dropped", page.dropped);
        }
        let bytes = page.text.as_bytes();
        let count = if follow {
            bytes.len()
        } else {
            bytes.len().min(end.saturating_sub(start) as usize)
        };
        {
            let mut out = io::stdout().lock();
            out.write_all(&bytes[..count])?;
            out.flush()?;
        }
        if page.eof || (!follow && next >= end) {
            if page.incomplete {
                eprintln!("termshare: output capture incomplete");
            }
            return Ok(());
        }
        cursor = Some(page.next);
        if !page.has_more {
            sleep(Duration::from_millis(75)).await;
        }
    }
}
