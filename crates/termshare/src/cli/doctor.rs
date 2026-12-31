//! Owner-only diagnostics. Use existing read-only calls so older daemons work too.
use crate::ipc::{
    client::Client,
    wire::{BridgeInfo, Info, Owner, Rejected, SerialStatus, VERSION},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Daemon {
    pid: u32,
    version: Option<String>,
    protocol: Option<u8>,
    #[serde(default)]
    serial_control_v1: bool,
}

#[derive(Serialize)]
struct Port {
    session_id: String,
    state: termshare_serial_protocol::State,
    revision: String,
    last_error: Option<termshare_serial_protocol::Code>,
    bridge_id: Option<String>,
    remaining_ms: Option<u64>,
}

#[derive(Serialize)]
struct Report {
    client_version: &'static str,
    client_protocol: u8,
    reachable: bool,
    daemon: Option<Daemon>,
    bridges: Vec<BridgeInfo>,
    sessions: Vec<Info>,
    managed_serial: Vec<Port>,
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
            managed_serial: vec![],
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
        let serial_supported = daemon.serial_control_v1;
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
            let mut closed = false;
            if s.serial && serial_supported {
                match client
                    .call::<SerialStatus>(Owner::SerialStatus {
                        session_id: s.session_id.clone(),
                    })
                    .await
                {
                    Ok(status) => {
                        closed = status.state != termshare_serial_protocol::State::Open;
                        report.managed_serial.push(Port {
                            session_id: status.session_id,
                            state: status.state,
                            revision: status.revision.to_string(),
                            last_error: status.last_error,
                            bridge_id: status.control.as_ref().map(|c| c.bridge_id.clone()),
                            remaining_ms: status.control.map(|c| c.remaining_ms),
                        });
                    }
                    Err(e)
                        if e.downcast_ref::<Rejected>().is_some_and(|r| {
                            matches!(r.code.as_str(), "not_managed_serial" | "not_found")
                        }) => {}
                    Err(e) => return Err(e),
                }
            }
            if s.input.uncertain {
                report.advice.push(format!("{name} has an uncertain write. Inspect the device before 'termshare take {name}'. Never replay the command."));
            } else if s.state != "running" {
                report.advice.push(format!(
                    "Inspect {name} with 'termshare log {name}'. Input requires a running session."
                ));
            } else if closed {
                report.advice.push(format!("Check 'termshare serial status {name}' before reopening the port or granting input."));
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
        for port in &self.managed_serial {
            println!(
                "Managed serial {} state={:?} revision={} control={} remaining={}ms last_error={:?}",
                port.session_id,
                port.state,
                port.revision,
                port.bridge_id.as_deref().unwrap_or("owner"),
                port.remaining_ms.unwrap_or(0),
                port.last_error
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
