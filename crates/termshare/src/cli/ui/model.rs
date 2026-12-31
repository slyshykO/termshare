//! Owner observations. Row numbers are never authority for a selection.
use std::time::{Duration, Instant};
use termshare_core::policy::MAX_INPUT_LEASE;

use super::access::{Action, Outcome, Pending};
use super::port::{self, Ports};
use crate::ipc::wire::{BridgeInfo, GrantInfo, Info};

#[derive(Clone)]
pub enum Scope {
    All,
    Attached { session_id: String },
}

#[derive(PartialEq, Eq)]
pub enum Connection {
    Loading,
    Online,
    Offline,
}

enum Selection {
    Initial,
    Selected(String),
    // A replacement with the same name must not silently become the target.
    Lost,
}

impl Selection {
    fn index<T>(&self, rows: &[T], id: fn(&T) -> &str) -> Option<usize> {
        match self {
            Self::Selected(selected) => rows.iter().position(|r| id(r) == selected),
            _ => None,
        }
    }

    fn reconcile<T>(&mut self, rows: &[T], id: fn(&T) -> &str) {
        match self {
            Self::Initial if !rows.is_empty() => *self = Self::Selected(id(&rows[0]).into()),
            Self::Selected(_) if self.index(rows, id).is_none() => *self = Self::Lost,
            _ => {}
        }
    }

    fn step<T>(&mut self, rows: &[T], id: fn(&T) -> &str, forward: bool) {
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let index = match (self.index(rows, id), forward) {
            (Some(i), true) => (i + 1).min(last),
            (Some(i), false) => i.saturating_sub(1),
            (None, true) => 0,
            (None, false) => last,
        };
        *self = Self::Selected(id(&rows[index]).into());
    }
}

const PORT_DURATIONS: [u16; 5] = [15, 30, 60, 120, 300];
const DEFAULT_INPUT_LEASE: Duration = Duration::from_mins(1);
const DURATIONS: &[Duration] = &[
    Duration::from_secs(15),
    Duration::from_secs(30),
    DEFAULT_INPUT_LEASE,
    Duration::from_mins(2),
    Duration::from_mins(5),
    Duration::from_mins(10),
    Duration::from_mins(15),
    Duration::from_mins(30),
    Duration::from_hours(1),
    Duration::from_hours(2),
    MAX_INPUT_LEASE,
];

pub struct Model {
    pub scope: Scope,
    pub connection: Connection,
    pub sessions: Vec<Info>,
    pub bridges: Vec<BridgeInfo>,
    pub help: bool,
    pub ports: Ports,
    pub port_dialog: bool,
    port_duration_index: usize,
    pub return_to_session: bool,
    pub epoch: u64,
    pub check_number: u64,
    pub pending: Option<Pending>,
    pub busy: Option<Action>,
    pub outcome: Option<Outcome>,
    pub notice: Option<&'static str>,
    session: Selection,
    bridge: Selection,
    duration_index: usize,
    pub observed: Instant,
}

impl Model {
    pub fn new(scope: Scope, now: Instant) -> Self {
        Self {
            scope,
            connection: Connection::Loading,
            sessions: vec![],
            bridges: vec![],
            help: false,
            ports: Ports::new(),
            port_dialog: false,
            port_duration_index: 2,
            return_to_session: false,
            epoch: 0,
            check_number: 0,
            pending: None,
            busy: None,
            outcome: None,
            notice: None,
            session: Selection::Initial,
            bridge: Selection::Initial,
            duration_index: DURATIONS
                .iter()
                .position(|&d| d == DEFAULT_INPUT_LEASE)
                .expect("default input lease must be a preset"),
            observed: now,
        }
    }

    pub fn refresh(&mut self, mut sessions: Vec<Info>, bridges: Vec<BridgeInfo>, now: Instant) {
        match &self.scope {
            Scope::All => self.session.reconcile(&sessions, |s| &s.session_id),
            Scope::Attached { session_id } => {
                sessions.retain(|s| s.session_id == *session_id);
                self.session = Selection::Selected(session_id.clone());
            }
        }
        self.bridge.reconcile(&bridges, |b| &b.bridge_id);
        self.sessions = sessions;
        self.bridges = bridges;
        self.observed = now;
        // Do not let a past success override a later change by another owner.
        if self.busy.is_none() {
            self.notice = None;
        }
        self.connection = Connection::Online;
        if self.selected_port().is_none() {
            self.port_dialog = false;
        }
        self.validate(now);
        self.reconcile_action();
    }

    pub fn session_index(&self) -> Option<usize> {
        self.session.index(&self.sessions, |s| &s.session_id)
    }

    pub fn bridge_index(&self) -> Option<usize> {
        self.bridge.index(&self.bridges, |b| &b.bridge_id)
    }

    pub fn selected_session(&self) -> Option<&Info> {
        self.session_index().map(|i| &self.sessions[i])
    }

    pub fn step_session(&mut self, forward: bool) {
        if matches!(self.scope, Scope::All) {
            self.session
                .step(&self.sessions, |s| &s.session_id, forward);
        }
    }

    pub fn step_bridge(&mut self, forward: bool) {
        self.bridge.step(&self.bridges, |b| &b.bridge_id, forward);
    }

    pub fn duration(&self) -> u16 {
        DURATIONS[self.duration_index].as_secs() as u16
    }

    pub fn port_seconds(&self) -> u16 {
        PORT_DURATIONS[self.port_duration_index]
    }

    pub fn cycle_duration(&mut self, forward: bool) {
        let (index, len) = if self.port_dialog {
            (&mut self.port_duration_index, PORT_DURATIONS.len())
        } else {
            (&mut self.duration_index, DURATIONS.len())
        };
        *index = (*index + if forward { 1 } else { len - 1 }) % len;
    }

    pub fn seconds_left(&self, duration: Duration, now: Instant) -> u64 {
        let left = duration.saturating_sub(now.saturating_duration_since(self.observed));
        left.as_secs() + u64::from(left.subsec_nanos() != 0)
    }

    // Keep visible timers moving even while the next owner call is slow.
    pub fn next_countdown(&self, now: Instant) -> Option<Instant> {
        let sessions = self
            .sessions
            .iter()
            .filter(|s| s.input.holder.is_some())
            .map(|s| Duration::from_secs(s.input.remaining_secs));
        let selected = self.selected_session();
        let bridges = self
            .bridges
            .iter()
            .filter_map(|b| Some(Duration::from_millis(grant(b, selected?)?.remaining_ms?)));
        sessions
            .chain(bridges)
            .chain(
                self.selected_port()
                    .and_then(|p| Some(Duration::from_millis(p.control.as_ref()?.remaining_ms))),
            )
            .filter_map(|duration| {
                let seconds = self.seconds_left(duration, now).checked_sub(1)?;
                self.observed
                    .checked_add(duration - Duration::from_secs(seconds))
            })
            .min()
    }

    // List and Agents are separate observations. Do not infer revocation or
    // expiry from a mismatched pair or a local countdown reaching zero.
    pub fn updating(&self, session: &Info, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.observed);
        inconsistent(session, &self.bridges, elapsed)
            || self
                .ports
                .get(&session.session_id)
                .is_some_and(|p| port::inconsistent(session, p, &self.bridges, elapsed))
    }
}

pub fn inconsistent(session: &Info, bridges: &[BridgeInfo], elapsed: Duration) -> bool {
    let holder = session.input.holder.as_deref();
    let mut grants = bridges
        .iter()
        .filter_map(|b| grant(b, session).map(|g| (b.bridge_id.as_str(), g)))
        .peekable();
    if session.shared != grants.peek().is_some() {
        return true;
    }
    let mut leases = grants.filter_map(|(id, g)| Some((id, g.remaining_ms?)));
    match (holder, leases.next()) {
        (None, None) => false,
        (Some(id), Some((bridge, ms))) => {
            id != bridge
                || leases.next().is_some()
                || Duration::from_millis(ms) <= elapsed
                || Duration::from_secs(session.input.remaining_secs) <= elapsed
        }
        _ => true,
    }
}

pub fn grant<'a>(bridge: &'a BridgeInfo, session: &Info) -> Option<&'a GrantInfo> {
    bridge
        .grants
        .iter()
        .find(|g| g.session_id == session.session_id)
}
