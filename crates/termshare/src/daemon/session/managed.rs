//! Port lifetime is independent of session lifetime. Reserve changes under the
//! session lock, then let the worker finish even if the caller disappears.
use super::{Backend, Data, Grid, Handle, State, supervisor};
use crate::ipc::wire::{Rejected, SerialGrant, SerialStatus};
use anyhow::{Result, bail, ensure};
use std::{
    io::Write,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use termshare_core::{Error, ids::BridgeId};
use termshare_serial_protocol::{Code, Identity, Settings, State as PortState};
use tokio::sync::oneshot;
use uuid::Uuid;

use supervisor::managed::{Change, Update};

mod agent;
pub(in crate::daemon) use agent::{Queued, SerialReceipt};

pub(super) struct Port {
    ledger: agent::Ledger,
    pub state: PortState,
    identity: Option<Identity>,
    error: Option<Code>,
    revision: u64,
}

impl Port {
    pub fn new() -> Self {
        Self {
            ledger: agent::Ledger::default(),
            state: PortState::Closed,
            identity: None,
            error: None,
            revision: 0,
        }
    }

    pub(super) fn transition(&mut self, state: PortState, error: Option<Code>) {
        let Some(next) = self.revision.checked_add(1) else {
            self.state = PortState::Unknown;
            self.error = Some(Code::OutcomeUnknown);
            return;
        };
        self.revision = next;
        self.state = state;
        self.error = error;
    }
}

fn unmanaged() -> Rejected {
    Rejected::new("not_managed_serial", "session has no managed port")
}

fn busy() -> Rejected {
    Rejected::new("busy", "a port operation is in progress")
}

impl Data {
    pub(super) fn accepts_input(&self) -> bool {
        self.port
            .as_ref()
            .is_none_or(|port| port.state == PortState::Open && !self.input.uncertain)
    }

    fn check_port(&self, revision: u64) -> Result<&Port, Rejected> {
        let port = self.port.as_ref().ok_or_else(unmanaged)?;
        if self.core.state() != State::Running {
            return Err(Rejected::new("session_exited", "session no longer running"));
        }
        if port.revision != revision {
            return Err(Rejected::new(
                "revision_conflict",
                "port changed, check serial status",
            ));
        }
        Ok(port)
    }

    fn plan_change(&self, open: bool, revision: u64) -> Result<Option<PortState>, Rejected> {
        let port = self.check_port(revision)?;
        let next = match (port.state, open) {
            (PortState::Open, true) | (PortState::Closed, false) => return Ok(None),
            (PortState::Closed | PortState::Disconnected, true) => PortState::Opening,
            (PortState::Open | PortState::Disconnected, false) => PortState::Closing,
            (PortState::Unknown, _) => return Err(Rejected::device(Code::OutcomeUnknown)),
            _ => return Err(busy()),
        };
        if revision.checked_add(3).is_none() {
            return Err(Rejected::new("overflow", "port revision exhausted"));
        }
        Ok(Some(next))
    }

    fn begin_change(&mut self, next: PortState) {
        self.port
            .as_mut()
            .expect("managed session")
            .transition(next, None);
        self.fence_input();
    }
}

impl Handle {
    pub async fn start_managed(
        name: String,
        target: String,
        settings: Settings,
    ) -> Result<Arc<Self>> {
        ensure!(
            termshare_core::ids::is_valid_name(&name),
            Rejected::new("invalid_argument", "invalid session name")
        );
        ensure!(target.len() <= 4096, Rejected::device(Code::InvalidTarget));
        let workers = supervisor::managed::start(target, settings)
            .await
            .map_err(|error| {
                if error.is::<Rejected>() {
                    error
                } else {
                    Rejected::new("helper_unavailable", &error.to_string()).into()
                }
            })?;
        Self::from_workers(workers, name, 100, 30, true, false)
    }

    pub fn serial_status(&self) -> Result<SerialStatus> {
        self.port_snapshot(&self.current(), false)
    }

    fn port_snapshot(&self, data: &Data, changed: bool) -> Result<SerialStatus> {
        let Backend::Managed(link) = &self.control else {
            bail!(unmanaged())
        };
        let port = data.port.as_ref().expect("managed worker");
        Ok(SerialStatus {
            session_id: self.id.clone(),
            name: self.name.clone(),
            pid: self.pid,
            session_state: self.describe(data).state,
            managed_serial: true,
            controller_attached: data.controller.is_some(),
            target: link.target.clone(),
            settings: link.settings,
            identity: port.identity.clone(),
            state: port.state,
            revision: port.revision,
            stream_start: data.core.stream_start().to_string(),
            changed,
            uncertain_write: data.input.uncertain,
            last_error: port.error,
            control: data.core.serial_control().map(|(turn, left)| SerialGrant {
                bridge_id: turn.grant.bridge().0.to_string(),
                control_id: turn.id.to_string(),
                remaining_ms: left.as_millis() as u64,
            }),
        })
    }

    pub fn serial_access(
        &self,
        bridge: BridgeId,
        revision: u64,
        ttl: Option<Duration>,
    ) -> Result<SerialStatus> {
        let mut data = self.current();
        let port = data.check_port(revision)?;
        if let Some(ttl) = ttl {
            ensure!(
                matches!(port.state, PortState::Open | PortState::Closed),
                busy()
            );
            ensure!(
                port.identity.is_some() && port.error != Some(Code::IdentityMismatch),
                Rejected::new(
                    "control_denied",
                    "open the approved device successfully before delegating control"
                )
            );
            let grant = data.core.grant(bridge).map_err(|_| {
                Rejected::new("control_denied", "share this session with the bridge first")
            })?;
            let turn = data.core.grant_serial(grant, ttl).map_err(|e| match e {
                Error::Busy => Rejected::new("busy", "serial control is already granted"),
                Error::InvalidSerialDuration => Rejected::new("invalid_argument", &e.to_string()),
                _ => Rejected::new("control_denied", &e.to_string()),
            })?;
            data.port.as_mut().unwrap().ledger = agent::Ledger::new(turn.id);
        } else {
            data.core.revoke_serial(bridge).map_err(|_| {
                Rejected::new("control_denied", "bridge does not hold serial control")
            })?;
        }
        self.publish();
        self.port_snapshot(&data, true)
    }

    // Capture the receipt here, before the next operation or first RX frame.
    pub(super) fn apply_port(&self, data: &mut Data, update: Update) {
        let port = data.port.as_mut().expect("managed worker");
        let mut error = update.error;
        let mut state = update.state;
        // A disconnect can overtake an already reserved close.
        if update.done.is_none() && port.state == PortState::Closing {
            state = PortState::Closing;
        }
        if let Some(identity) = update.identity {
            if port.identity.as_ref().is_some_and(|pin| *pin != identity) {
                // The helper must enforce its pin before opening. Fail closed
                // if a faulty helper nevertheless reports a different device.
                state = PortState::Unknown;
                error = Some(Code::IdentityMismatch);
                self.control.stop();
            } else {
                port.identity = Some(identity);
                let (cols, rows) = data.grid.size();
                data.grid = Grid::new(cols, rows, true);
            }
        }
        port.transition(state, error);
        if error == Some(Code::IdentityMismatch) {
            data.core.take_serial();
        }
        if update.done.is_none() || error.is_none() {
            data.core
                .stream_boundary()
                .expect("stream counter exhausted");
        }
        data.fence_input();
        if let Some(done) = update.done {
            let _ = done.send(match error {
                Some(code) => Err(code),
                None => Ok(self.port_snapshot(data, true).expect("managed worker")),
            });
        }
    }

    #[cfg(test)]
    pub async fn set_port(&self, open: bool) -> Result<()> {
        self.change_port(open, self.serial_status()?.revision)
            .await?;
        Ok(())
    }

    pub async fn change_port(&self, open: bool, revision: u64) -> Result<SerialStatus> {
        let Backend::Managed(link) = &self.control else {
            bail!(unmanaged())
        };
        let (done, reply) = oneshot::channel();
        {
            let mut data = self.current();
            let Some(next) = data.plan_change(open, revision)? else {
                return self.port_snapshot(&data, false);
            };
            let permit = link.changes.try_reserve().map_err(|_| busy())?;
            data.begin_change(next);
            self.publish();
            permit.send(Change::Owner { open, done });
        }
        let operation = Uuid::new_v4();
        let result = reply.await.unwrap_or(Err(Code::OutcomeUnknown));
        self.audit_change("owner", operation, open, revision, &result);
        Ok(result.map_err(Rejected::device)?)
    }

    fn audit_change(
        &self,
        actor: &str,
        operation: Uuid,
        open: bool,
        revision: u64,
        result: &Result<SerialStatus, Code>,
    ) {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let action = if open { "open" } else { "close" };
        let outcome = result.as_ref().map(|s| s.state);
        let _ = writeln!(
            std::io::stderr(),
            "ts_ms={timestamp} session={} actor={actor} op_id={operation} action=serial_{action} expected_revision={revision} result={outcome:?}",
            self.id
        );
    }
}

#[cfg(test)]
mod tests;
