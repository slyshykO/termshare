//! Owner-only hardware controls. Never infer a managed port from the PTY hint.
use std::{collections::HashMap, time::Duration};

use termshare_serial_protocol::{Code, State};

use super::model::{Model, grant};
use crate::ipc::wire::{BridgeInfo, Info, Owner, PortChange, SerialStatus};

// A minimum-size confirmation has four rows of 56 ASCII cells for the path.
// Escape controls, invisible characters and quotes before measuring it.
pub fn device_text(target: &str) -> String {
    format!("\"{}\"", target.escape_default())
}

pub const DEVICE_WIDTH: usize = 56;
pub const DEVICE_ROWS: usize = 4;

pub type Ports = HashMap<String, SerialStatus>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortAction {
    Open,
    Close,
    Grant(u16),
    Revoke,
}

impl PortAction {
    pub fn check(
        self,
        s: &Info,
        port: &SerialStatus,
        bridge: Option<&BridgeInfo>,
    ) -> Result<(), &'static str> {
        if device_text(&port.target).len() > DEVICE_WIDTH * DEVICE_ROWS {
            return Err("Device path too long to confirm here. Use the serial CLI.");
        }
        if s.state != "running" || port.session_state != "running" {
            return Err("Session is not running.");
        }
        if self == Self::Revoke {
            let b = bridge.ok_or("Select a bridge first.")?;
            if port
                .control
                .as_ref()
                .is_none_or(|c| c.bridge_id != b.bridge_id)
            {
                return Err("Select the bridge with the hardware grant.");
            }
            return Ok(());
        }
        if s.input.in_flight || s.input.uncertain || port.uncertain_write {
            return Err("Inspect unresolved input before operating the port.");
        }
        match (self, port.state) {
            (Self::Close, State::Open) | (Self::Open, State::Closed | State::Disconnected) => {
                Ok(())
            }
            (Self::Grant(_), State::Open | State::Closed) => {
                if port.control.is_some() {
                    return Err("Revoke the current hardware grant first.");
                }
                if !port.controller_attached {
                    return Err("Attach a controller before granting hardware control.");
                }
                if port.identity.is_none() || port.last_error == Some(Code::IdentityMismatch) {
                    return Err("Open the approved device before granting hardware control.");
                }
                if bridge.and_then(|b| grant(b, s)).is_none() {
                    return Err("Share with the selected bridge first.");
                }
                Ok(())
            }
            _ => Err("Wait for a confirmed port state."),
        }
    }

    pub fn operation(
        self,
        session_id: String,
        expected_revision: u64,
        bridge_id: Option<String>,
    ) -> Owner {
        match self {
            Self::Open => Owner::SerialOpen(PortChange {
                session_id,
                expected_revision,
            }),
            Self::Close => Owner::SerialClose(PortChange {
                session_id,
                expected_revision,
            }),
            Self::Grant(seconds) => Owner::SerialGrant {
                session_id,
                expected_revision,
                bridge_id: bridge_id.expect("verified observer"),
                ttl_ms: u64::from(seconds) * 1000,
            },
            Self::Revoke => Owner::SerialRevoke {
                session_id,
                expected_revision,
                bridge_id: bridge_id.expect("verified holder"),
            },
        }
    }
}

// Compare stable fields only. Hardware grants can change without a port revision.
#[derive(Clone, PartialEq, Eq)]
pub struct PortTarget {
    pub device: String,
    pub baud: u32,
    pub revision: u64,
    state: State,
    controller: bool,
    control: Option<(String, String)>,
}

impl From<&SerialStatus> for PortTarget {
    fn from(port: &SerialStatus) -> Self {
        Self {
            device: port.target.clone(),
            baud: port.settings.baud,
            revision: port.revision,
            state: port.state,
            controller: port.controller_attached,
            control: port
                .control
                .as_ref()
                .map(|c| (c.bridge_id.clone(), c.control_id.clone())),
        }
    }
}

pub fn inconsistent(
    s: &Info,
    port: &SerialStatus,
    bridges: &[BridgeInfo],
    elapsed: Duration,
) -> bool {
    !port.managed_serial
        || port.session_id != s.session_id
        || port.pid != s.pid
        || port.name != s.name
        || port.session_state != s.state
        || port.uncertain_write != s.input.uncertain
        || port.control.as_ref().is_some_and(|c| {
            elapsed >= Duration::from_millis(c.remaining_ms)
                || !bridges
                    .iter()
                    .any(|b| b.bridge_id == c.bridge_id && grant(b, s).is_some())
        })
}

impl Model {
    pub fn selected_port(&self) -> Option<&SerialStatus> {
        self.ports.get(&self.selected_session()?.session_id)
    }

    pub fn port_result(&self, action: PortAction, bridge_id: Option<&str>) -> &'static str {
        let Some(port) = self.selected_port() else {
            return "Port unavailable. Verify serial status.";
        };
        let holder = port.control.as_ref().map(|c| c.bridge_id.as_str());
        match action {
            PortAction::Close if port.state == State::Closed => {
                "Port released. Session still running."
            }
            PortAction::Open if port.state == State::Open => "Port opened.",
            PortAction::Grant(_) if holder.is_some() && holder == bridge_id => {
                "Hardware grant confirmed."
            }
            PortAction::Revoke if holder.is_none() => "Hardware grant revoked.",
            _ => "Port or grant changed again. Check current status.",
        }
    }
}
