//! Bind a decision to the observed UUIDs and permissions, never to table positions.
use std::time::{Duration, Instant};

use super::model::{Connection, Model, Scope, grant, inconsistent};
use super::port::{self, PortAction, PortTarget};
use crate::ipc::wire::{BridgeInfo, Info, SerialStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Share,
    Give(u16),
    Revoke,
    Port(PortAction),
}

#[derive(Clone, PartialEq, Eq)]
pub struct BridgeTarget {
    pub id: String,
    pub label: String,
    grant: Option<(bool, bool)>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub session_id: String,
    pub alias: String,
    pub bridge: Option<BridgeTarget>,
    pub port: Option<PortTarget>,
    epoch: u64,
    state: String,
    writer: Option<String>,
    holder: Option<String>,
    generation: u64,
    uncertain: bool,
    in_flight: bool,
}

pub struct Pending {
    pub intent: Intent,
    pub target: Target,
    pub deadline: Instant,
    pub armed: Option<Instant>,
    pub check_id: Option<u64>,
}

#[derive(Clone)]
pub enum Action {
    Confirmed(Intent, Box<Target>, Instant),
    Take(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    UnresolvedWrite,
    Rejected,
    NotSent,
    Unknown,
}

impl Target {
    fn observe(
        intent: Intent,
        s: &Info,
        b: Option<&BridgeInfo>,
        port: Option<&SerialStatus>,
        epoch: u64,
    ) -> Result<Self, &'static str> {
        let bridge = match intent {
            Intent::Port(PortAction::Open | PortAction::Close) => None,
            _ => Some(b.ok_or("Select a live bridge first.")?),
        };
        let access = bridge.and_then(|b| grant(b, s));
        match intent {
            Intent::Port(action) => {
                action.check(s, port.ok_or("Managed port unavailable.")?, bridge)?
            }
            Intent::Give(_)
                if port.is_some_and(|p| p.state != termshare_serial_protocol::State::Open) =>
            {
                return Err("Open the managed port before giving input.");
            }
            Intent::Share if access.is_some() => {
                return Err("Already shared. Existing history and screen access are unchanged.");
            }
            Intent::Share if matches!(s.state.as_str(), "starting" | "removed") => {
                return Err("Session unavailable for sharing.");
            }
            Intent::Give(_) if access.is_none() => {
                return Err("Share this session with the selected bridge first.");
            }
            Intent::Give(_) if s.state != "running" => {
                return Err("Input requires a running session.");
            }
            Intent::Give(_) if s.input.uncertain || s.input.in_flight => {
                return Err("Input unresolved. Inspect the device before taking control.");
            }
            Intent::Give(_) if s.input.holder.is_some() => {
                return Err("Another keyboard turn is active. Take control first.");
            }
            Intent::Give(_) if s.writer.as_deref() != Some("human") => {
                return Err("A human controller must be attached before giving input.");
            }
            Intent::Revoke if access.is_none() => {
                return Err("This bridge has no grant for this session.");
            }
            _ => {}
        }
        Ok(Self {
            session_id: s.session_id.clone(),
            bridge: bridge.map(|b| BridgeTarget {
                id: b.bridge_id.clone(),
                label: b.label.clone(),
                grant: access.map(|g| (g.history, g.screen)),
            }),
            port: port.map(PortTarget::from),
            alias: s.name.clone(),
            epoch,
            state: s.state.clone(),
            writer: s.writer.clone(),
            holder: s.input.holder.clone(),
            generation: s.input.generation,
            uncertain: s.input.uncertain,
            in_flight: s.input.in_flight,
        })
    }
}

impl Model {
    fn target(&self, intent: Intent, now: Instant) -> Result<Target, &'static str> {
        if self.busy.is_some() {
            return Err("Waiting for the previous operation.");
        }
        if self.connection != Connection::Online {
            return Err("Wait for the daemon to reconnect.");
        }
        let s = self.selected_session().ok_or("Select a session first.")?;
        let b = self.bridge_index().map(|i| &self.bridges[i]);
        if self.updating(s, now) {
            return Err("Wait for consistent session and bridge data.");
        }
        Target::observe(intent, s, b, self.selected_port(), self.epoch)
    }

    pub fn propose(&mut self, intent: Intent, now: Instant) {
        if self.busy.is_some() {
            return;
        }
        match self.target(intent, now) {
            Ok(target) => {
                self.notice = None;
                self.pending = Some(Pending {
                    intent,
                    target,
                    deadline: now + Duration::from_secs(10),
                    armed: None,
                    check_id: None,
                });
            }
            Err(message) => self.notice = Some(message),
        }
    }

    pub fn cancel(&mut self, reason: &'static str) {
        if self.pending.take().is_some() {
            self.notice = Some(reason);
        }
    }

    pub fn validate(&mut self, now: Instant) {
        let Some(p) = &self.pending else { return };
        if now >= p.deadline {
            self.cancel("Confirmation expired. No change sent.");
        } else if self.target(p.intent, now).as_ref() != Ok(&p.target) {
            self.cancel("Target or access changed. No change sent.");
        }
    }

    pub fn after_draw(&mut self, small: bool, now: Instant) {
        if small {
            self.cancel("Terminal too small. No change sent.");
        } else if let Some(p) = &mut self.pending
            && p.armed.is_none()
        {
            p.armed = Some(now);
            p.deadline = now + Duration::from_secs(10);
        }
    }

    pub fn confirm(&mut self, captured: Instant, now: Instant) {
        self.validate(now);
        if let Some(p) = &mut self.pending
            && p.check_id.is_none()
            && p.armed.is_some_and(|armed| captured > armed)
        {
            self.check_number += 1;
            p.check_id = Some(self.check_number);
        }
    }

    // Final Info + Agents results are a guard, not a replacement for the
    // complete list. Take the pending decision exactly once before dispatch.
    pub fn verified(
        &mut self,
        s: &Info,
        bridges: &[BridgeInfo],
        port: Option<&SerialStatus>,
        epoch: u64,
        now: Instant,
    ) -> Option<Action> {
        self.validate(now);
        let p = self.pending.as_ref().filter(|p| p.check_id.is_some())?;
        let bridge = p
            .target
            .bridge
            .as_ref()
            .and_then(|target| bridges.iter().find(|b| b.bridge_id == target.id));
        let fresh = Target::observe(p.intent, s, bridge, port, epoch);
        if fresh.as_ref() != Ok(&p.target)
            || inconsistent(s, bridges, Duration::ZERO)
            || port.is_some_and(|port| port::inconsistent(s, port, bridges, Duration::ZERO))
        {
            self.cancel("Target or access changed. No change sent.");
            return None;
        }
        let p = self.pending.take()?;
        Some(Action::Confirmed(p.intent, Box::new(p.target), p.deadline))
    }

    pub fn offline(&mut self) {
        if self.busy.is_none() {
            self.notice = None;
        }
        self.connection = Connection::Offline;
        self.cancel("Disconnected. No change sent.");
    }

    pub fn begin(&mut self, action: Action) {
        self.outcome = None;
        self.busy = Some(action);
        self.notice = Some("Waiting for daemon confirmation.");
    }

    pub fn completed(&mut self, outcome: Outcome) {
        self.outcome = Some(outcome);
        self.notice = Some(match outcome {
            Outcome::Unknown => "Outcome unknown. Checking state without retrying.",
            Outcome::NotSent => "Request not sent. Check the connection and deadline.",
            Outcome::Rejected => "Request rejected. Refreshing state.",
            Outcome::UnresolvedWrite => "Inspect the device. A dispatched write may still finish.",
            Outcome::Accepted => "Checking the resulting state.",
        });
    }

    pub fn reconcile_action(&mut self) {
        let Some(outcome) = self.outcome.take() else {
            return;
        };
        let Some(action) = self.busy.take() else {
            return;
        };
        self.notice = Some(match outcome {
            Outcome::Unknown => "Reply lost. Check current state. No automatic retry.",
            Outcome::NotSent => "Request not sent. Check the connection and deadline.",
            Outcome::Rejected => "Daemon rejected the request. Check current state.",
            Outcome::UnresolvedWrite => {
                "Inspect the device for partial input. A write may still finish."
            }
            Outcome::Accepted => self.observed_result(action),
        });
    }

    fn observed_result(&mut self, action: Action) -> &'static str {
        let Some(s) = self.selected_session() else {
            return "Session disappeared. Check current state.";
        };
        if self.updating(s, self.observed) {
            return "Conflicting observations. Verify the holder and grants.";
        }
        match action {
            Action::Take(id) if s.session_id == id => {
                if s.input.holder.is_some() {
                    "Bridge still holds input. Inspect the device and take again."
                } else if self.selected_port().is_some_and(|p| p.control.is_some()) {
                    "A hardware grant is still active. Check port controls."
                } else if s.writer.as_deref() == Some("human") {
                    "Human control confirmed. Check for partially typed input."
                } else {
                    "No bridge holds input. Check for partially typed input."
                }
            }
            Action::Confirmed(intent, target, _) if s.session_id == target.session_id => {
                if let Intent::Port(op) = intent {
                    return self.port_result(op, target.bridge.as_ref().map(|b| b.id.as_str()));
                }
                let Some(b) = self
                    .bridges
                    .iter()
                    .find(|b| target.bridge.as_ref().is_some_and(|t| t.id == b.bridge_id))
                else {
                    return "Bridge disconnected. Check current state.";
                };
                match (intent, grant(b, s)) {
                    (Intent::Share, Some(g)) if !g.history && !g.screen => {
                        "Sharing future output only."
                    }
                    (Intent::Give(_), Some(g))
                        if s.input.holder.as_ref() == Some(&b.bridge_id)
                            && g.remaining_ms.is_some() =>
                    {
                        self.return_to_session = matches!(self.scope, Scope::Attached { .. });
                        "Keyboard turn confirmed. Press t to reclaim input."
                    }
                    (Intent::Revoke, None) => "Access revoked. Check for partially typed input.",
                    _ => "Access changed again. Check the current holder and grants.",
                }
            }
            _ => "Session changed. Check current state.",
        }
    }
}
