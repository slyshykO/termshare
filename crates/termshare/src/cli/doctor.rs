//! Owner-only diagnostics. Use existing read-only calls so older daemons work too.
use crate::ipc::{
    client::Client,
    wire::{BridgeInfo, Info, Owner, VERSION},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Daemon {
    pid: u32,
    version: Option<String>,
    protocol: Option<u8>,
}

#[derive(Serialize)]
struct Report {
    client_version: &'static str,
    client_protocol: u8,
    reachable: bool,
    daemon: Option<Daemon>,
    bridges: Vec<BridgeInfo>,
    sessions: Vec<Info>,
    advice: Vec<String>,
}

impl Report {
    async fn collect(session: Option<String>) -> Result<Self> {
        let mut report = Self {
            client_version: env!("GIT_VERSION"),
            client_protocol: VERSION,
            reachable: false,
            daemon: None,
            bridges: vec![],
            sessions: vec![],
            advice: vec![],
        };
        let Ok(mut client) = Client::connect().await else {
            report.advice.push("Cannot reach the daemon. Check 'termshare daemon status' and the runtime directory. Start it with 'termshare daemon start' if needed.".into());
            return Ok(report);
        };
        let daemon: Daemon = client.call(Owner::Ping {}).await?;
        if daemon.version.as_deref() != Some(report.client_version)
            || daemon.protocol.unwrap_or(1) != VERSION
        {
            report.advice.push("Check client and daemon versions. Finish live sessions before restarting with matching binaries.".into());
        }
        report.reachable = true;
        report.daemon = Some(daemon);
        report.bridges = client.call(Owner::Agents {}).await?;
        report.sessions = if let Some(session_id) = session {
            let info: Info = client.call(Owner::Info { session_id }).await?;
            for bridge in &mut report.bridges {
                bridge.grants.retain(|g| g.session_id == info.session_id);
            }
            vec![info]
        } else {
            client.call(Owner::List {}).await?
        };
        if report.bridges.is_empty() {
            report.advice.push(
                "No live bridge. Check the client's MCP settings and ask it to call list_sessions."
                    .into(),
            );
        } else {
            report.advice.push("Compare the bridge UUID from list_sessions with the connected IDs before sharing. Labels are untrusted.".into());
        }
        if report.sessions.is_empty() {
            report
                .advice
                .push("Start a session with 'termshare run'.".into());
        }
        for s in &report.sessions {
            let name = &s.name;
            if s.input.uncertain {
                report.advice.push(format!("{name} has an uncertain write. Inspect the device before 'termshare take {name}'. Never replay the command."));
            } else if s.state != "running" {
                report.advice.push(format!(
                    "Inspect {name} with 'termshare log {name}'. Input requires a running session."
                ));
            } else if s.input.holder.is_some() {
                report.advice.push(format!(
                    "Reclaim the keyboard with 'termshare take {name}'."
                ));
            } else if !report.bridges.is_empty() && !s.shared {
                report.advice.push(format!(
                    "To allow observation use 'termshare share {name} BRIDGE_ID'."
                ));
            } else if s.shared {
                report.advice.push(format!("For temporary input, attach a controller and use 'termshare give {name} BRIDGE_ID --for 60s' at a clean prompt."));
            }
        }
        Ok(report)
    }

    fn show(&self) {
        println!(
            "Client {} ipc=v{}",
            self.client_version, self.client_protocol
        );
        if let Some(d) = &self.daemon {
            println!(
                "Daemon reachable pid={} {} ipc=v{}",
                d.pid,
                d.version.as_deref().unwrap_or("unknown"),
                d.protocol.unwrap_or(1)
            );
        }
        for b in &self.bridges {
            println!(
                "Bridge {} label={:?} age={}s",
                b.bridge_id, b.label, b.age_secs
            );
            for g in &b.grants {
                let access = g
                    .remaining_ms
                    .map_or_else(|| "read-only".into(), |ms| format!("input {ms}ms"));
                println!(
                    "  {} {access} history={} screen={}",
                    g.name, g.history, g.screen
                );
            }
        }
        for s in &self.sessions {
            println!(
                "Session {} {} {} writer={} remaining={}s in_flight={} uncertain={}",
                s.name,
                s.session_id,
                s.state,
                s.writer.as_deref().unwrap_or("none"),
                s.input.remaining_secs,
                s.input.in_flight,
                s.input.uncertain
            );
        }
        for hint in &self.advice {
            println!("{hint}");
        }
    }
}

pub(super) async fn run(session: Option<String>, json: bool) -> Result<()> {
    let report = Report::collect(session).await?;
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        report.show();
    }
    Ok(())
}
