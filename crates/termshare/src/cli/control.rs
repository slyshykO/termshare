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
        wire::{BridgeInfo, Info, Launch, LogPage, Owner},
    },
};

pub(super) async fn execute(command: Command) -> Result<()> {
    match command {
        Command::Daemon(Daemon::Serve) => daemon::serve().await?,
        Command::Daemon(Daemon::Start) => start().await?,
        Command::Daemon(Daemon::Status) => {
            let status: Value = Client::connect().await?.call(Owner::Ping {}).await?;
            println!(
                "running pid={} sessions={}",
                status["pid"], status["sessions"]
            );
        }
        Command::Daemon(Daemon::Stop { force }) => Client::connect().await?.shutdown(force).await?,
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
            Client::connect()
                .await?
                .call::<()>(Owner::Take {
                    session_id: session,
                })
                .await?;
            eprintln!("Input reclaimed. Check for partially typed input.");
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
                            "  {}  {}  history={}  screen={}",
                            grant.session_id, grant.name, grant.history, grant.screen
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
            client
                .call::<()>(Owner::Share {
                    session_id: session,
                    bridge_id: bridge,
                    history,
                    screen,
                })
                .await?;
        }
        Command::Revoke { session, bridge } => {
            Client::connect()
                .await?
                .call::<()>(Owner::Revoke {
                    session_id: session,
                    bridge_id: bridge,
                })
                .await?;
        }
        Command::Give { .. } => bail!("agent input is not implemented in the M4 preview"),
    }
    Ok(())
}

fn show(info: &Info) {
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
        info.writer.as_deref().unwrap_or("-"),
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
