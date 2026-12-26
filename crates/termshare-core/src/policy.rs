//! Per-session grants keyed by authenticated connection ID. Labels never
//! participate in authorization. The owner calls share, revoke and give_input.

use std::{collections::HashMap, ops::Range, time::Duration};

use crate::{
    Error, Session,
    ids::{BridgeId, LeaseId, Offset, SessionId},
    lifecycle::State,
    transcript::Page,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShareOptions {
    pub history: bool,
    pub screen: bool,
}

/// A snapshot of one grant generation. Revalidate it before dispatching a
/// previously prepared response. Re-sharing never revives an old snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grant {
    session: SessionId,
    bridge: BridgeId,
    generation: u64,
    pub(crate) floor: Offset,
    options: ShareOptions,
}

impl Grant {
    pub fn bridge(self) -> BridgeId {
        self.bridge
    }

    pub fn session(self) -> SessionId {
        self.session
    }

    pub fn screen_allowed(self) -> bool {
        self.options.screen
    }

    pub fn history_allowed(self) -> bool {
        self.options.history
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lease {
    pub id: LeaseId,
    pub holder: BridgeId,
    pub expires_at: Duration,
    pub allow_detached: bool,
}

#[derive(Default)]
pub(crate) struct Policy {
    grants: HashMap<BridgeId, Grant>,
    generation: u64,
    controller_attached: bool,
    lease: Option<Lease>,
}

impl Policy {
    pub(crate) fn expire(&mut self, now: Duration) {
        if self.lease.is_some_and(|lease| now >= lease.expires_at) {
            self.lease = None;
        }
    }

    fn release(&mut self, bridge: BridgeId) {
        if self.lease.is_some_and(|lease| lease.holder == bridge) {
            self.lease = None;
        }
    }
}

impl Session {
    pub fn is_shared(&self) -> bool {
        !self.policy.grants.is_empty()
    }

    pub fn share(&mut self, bridge: BridgeId, options: ShareOptions) -> Result<Grant, Error> {
        if matches!(self.state(), State::Starting | State::Removed) {
            return Err(Error::NotFound);
        }
        let policy = &mut self.policy;
        policy.generation = policy.generation.checked_add(1).ok_or(Error::Overflow)?;
        let grant = Grant {
            session: self.id,
            bridge,
            generation: policy.generation,
            floor: if options.history {
                self.transcript.base()
            } else {
                self.transcript.end()
            },
            options,
        };
        policy.release(bridge);
        policy.grants.insert(bridge, grant);
        Ok(grant)
    }

    /// Also used when the bridge disconnects. Dropping any client leaves the
    /// child, its transcript and every other bridge's grant intact.
    pub fn revoke(&mut self, bridge: BridgeId) {
        self.policy.release(bridge);
        self.policy.grants.remove(&bridge);
    }

    pub fn grant(&self, bridge: BridgeId) -> Result<Grant, Error> {
        self.policy
            .grants
            .get(&bridge)
            .copied()
            .ok_or(Error::NotFound)
    }

    pub fn authorize(&self, grant: Grant) -> Result<(), Error> {
        if self.grant(grant.bridge)? != grant {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    pub fn authorize_screen(&self, grant: Grant) -> Result<(), Error> {
        self.authorize(grant)?;
        if !grant.screen_allowed() {
            return Err(Error::ScreenDenied);
        }
        Ok(())
    }

    pub fn visible_range(&self, grant: Grant) -> Result<Range<Offset>, Error> {
        self.authorize(grant)?;
        Ok(grant.floor.max(self.transcript.base())..self.transcript.end())
    }

    pub fn read_for(&self, grant: Grant, requested: Offset, limit: usize) -> Result<Page, Error> {
        self.authorize(grant)?;
        self.transcript.read(grant.floor, requested, limit)
    }

    pub fn set_controller_attached(&mut self, attached: bool) {
        self.policy.controller_attached = attached;
        if !attached && self.policy.lease.is_some_and(|lease| !lease.allow_detached) {
            self.take_input();
        }
    }

    pub fn give_input(
        &mut self,
        grant: Grant,
        ttl: Duration,
        allow_detached: bool,
    ) -> Result<Lease, Error> {
        self.authorize(grant)?;
        if !(Duration::from_secs(1)..=Duration::from_secs(300)).contains(&ttl) {
            return Err(Error::InvalidLeaseDuration);
        }
        if self.state() != State::Running || !(self.policy.controller_attached || allow_detached) {
            return Err(Error::WriteDenied);
        }
        if self.policy.lease.is_some() {
            return Err(Error::Busy);
        }
        let lease = Lease {
            id: LeaseId::random(),
            holder: grant.bridge,
            expires_at: self.now.checked_add(ttl).ok_or(Error::Overflow)?,
            allow_detached,
        };
        self.policy.lease = Some(lease);
        Ok(lease)
    }

    /// Owner view of the current input holder.
    pub fn input_lease(&self) -> Option<Lease> {
        self.policy.lease
    }

    pub fn lease_for(&self, grant: Grant) -> Result<Option<Lease>, Error> {
        self.authorize(grant)?;
        Ok(self
            .input_lease()
            .filter(|lease| lease.holder == grant.bridge))
    }

    pub fn take_input(&mut self) -> Option<Lease> {
        self.policy.lease.take()
    }
}
