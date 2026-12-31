//! Per-session grants keyed by authenticated connection ID. Labels never
//! participate in authorization. The owner calls share, revoke and give_input.

use std::{collections::HashMap, ops::Range, time::Duration};

use crate::{
    Error, Session,
    ids::{BridgeId, LeaseId, Offset, SessionId},
    lifecycle::State,
    transcript::Page,
};

/// Inclusive limits for a single owner-authorized keyboard turn.
pub const MIN_INPUT_LEASE: Duration = Duration::from_secs(1);
pub const MAX_INPUT_LEASE: Duration = Duration::from_hours(3);

pub fn valid_input_lease_duration(ttl: Duration) -> bool {
    (MIN_INPUT_LEASE..=MAX_INPUT_LEASE).contains(&ttl)
}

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
    pub next_seq: u32,
}

/// A separate hardware turn, scoped to one session and observation grant.
/// The daemon only issues it after pinning the managed device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SerialControl {
    pub id: uuid::Uuid,
    pub grant: Grant,
    pub expires_at: Duration,
}

pub fn valid_serial_duration(ttl: Duration) -> bool {
    (Duration::from_secs(1)..=Duration::from_secs(300)).contains(&ttl)
}

/// Identity is the logical action, independent of the current cursor mode.
/// A named Space is distinct from a text request containing a single space.
#[derive(Clone, Eq, PartialEq)]
pub enum Payload {
    Text(Vec<u8>),
    Key(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Receipt {
    pub seq: u32,
    pub written_bytes: usize,
    pub before: Offset,
    pub stream: u64,
}

struct LastWrite {
    payload: Payload,
    receipt: Receipt,
    complete: bool,
}

#[derive(Default)]
pub(crate) struct Policy {
    grants: HashMap<BridgeId, Grant>,
    generation: u64,
    controller_attached: bool,
    lease: Option<Lease>,
    serial: Option<SerialControl>,
    expired_serial: Option<SerialControl>,
    last: Option<LastWrite>,
}

impl Policy {
    fn take(&mut self) -> Option<Lease> {
        self.last = None;
        self.lease.take()
    }

    pub(crate) fn expire(&mut self, now: Duration) {
        if self.serial.is_some_and(|turn| now >= turn.expires_at) {
            self.expired_serial = self.serial.take();
        }
        if self.lease.is_some_and(|lease| now >= lease.expires_at) {
            self.take();
        }
    }

    fn release(&mut self, bridge: BridgeId) {
        if self.serial.is_some_and(|turn| turn.grant.bridge == bridge) {
            self.serial = None;
        }
        if self.lease.is_some_and(|lease| lease.holder == bridge) {
            self.take();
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
        if !attached {
            self.take_serial();
        }
        if !attached && self.policy.lease.is_some_and(|lease| !lease.allow_detached) {
            self.take_input();
        }
    }

    pub fn grant_serial(&mut self, grant: Grant, ttl: Duration) -> Result<SerialControl, Error> {
        self.authorize(grant)?;
        if !valid_serial_duration(ttl) {
            return Err(Error::InvalidSerialDuration);
        }
        if self.state() != State::Running || !self.policy.controller_attached {
            return Err(Error::ControlDenied);
        }
        if self.policy.serial.is_some() {
            return Err(Error::Busy);
        }
        let turn = SerialControl {
            id: uuid::Uuid::new_v4(),
            grant,
            expires_at: self.now.checked_add(ttl).ok_or(Error::Overflow)?,
        };
        self.policy.expired_serial = None;
        self.policy.serial = Some(turn);
        Ok(turn)
    }

    pub fn serial_control(&self) -> Option<(SerialControl, Duration)> {
        self.policy
            .serial
            .map(|turn| (turn, turn.expires_at.saturating_sub(self.now)))
    }

    /// Revalidate the exact connection and observation generation at the
    /// dispatch point. An unrelated keyboard holder cannot be displaced.
    pub fn authorize_serial(&self, grant: Grant, control_id: uuid::Uuid) -> Result<(), Error> {
        self.authorize(grant)?;
        if self
            .policy
            .expired_serial
            .is_some_and(|turn| turn.grant == grant && turn.id == control_id)
        {
            return Err(Error::ControlExpired);
        }
        let turn = self.policy.serial.ok_or(Error::ControlDenied)?;
        if turn.id != control_id
            || turn.grant != grant
            || self.now >= turn.expires_at
            || !self.policy.controller_attached
            || self.state() != State::Running
        {
            return Err(Error::ControlDenied);
        }
        if self
            .input_lease()
            .is_some_and(|lease| lease.holder != grant.bridge)
        {
            return Err(Error::Busy);
        }
        Ok(())
    }

    pub fn take_serial(&mut self) -> Option<SerialControl> {
        self.policy.serial.take()
    }

    pub fn revoke_serial(&mut self, bridge: BridgeId) -> Result<(), Error> {
        if self
            .policy
            .serial
            .is_none_or(|turn| turn.grant.bridge != bridge)
        {
            return Err(Error::ControlDenied);
        }
        self.take_serial();
        Ok(())
    }

    pub fn give_input(
        &mut self,
        grant: Grant,
        ttl: Duration,
        allow_detached: bool,
    ) -> Result<Lease, Error> {
        self.authorize(grant)?;
        if !valid_input_lease_duration(ttl) {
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
            next_seq: 1,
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
        self.policy.take()
    }

    pub fn remaining(&self, lease: Lease) -> Duration {
        lease.expires_at.saturating_sub(self.now)
    }

    /// Check authority before even looking at the cached request. The caller
    /// checks once at admission and again under the lock at writer dispatch.
    pub fn check_write(
        &self,
        grant: Grant,
        id: LeaseId,
        seq: u32,
        payload: &Payload,
    ) -> Result<Option<Receipt>, Error> {
        self.authorize(grant)?;
        if self.state() != State::Running {
            return Err(Error::SessionExited);
        }
        let lease = self.input_lease().ok_or(Error::LeaseExpired)?;
        if grant.bridge != lease.holder {
            return Err(Error::WriteDenied);
        }
        if lease.id != id || self.now >= lease.expires_at {
            return Err(Error::LeaseExpired);
        }
        if let Some(last) = &self.policy.last {
            if last.receipt.seq == seq {
                if last.payload != *payload {
                    return Err(Error::SequenceConflict);
                }
                return if last.complete {
                    Ok(Some(last.receipt))
                } else {
                    Err(Error::InProgress)
                };
            }
            if !last.complete && seq == lease.next_seq {
                return Err(Error::WriterBusy);
            }
        }
        if seq != lease.next_seq {
            return Err(Error::SequenceConflict);
        }
        Ok(None)
    }

    /// Reserve exactly one sequence and capture the cursor before releasing
    /// the session lock. Only the single session writer may call this method.
    pub fn reserve_write(
        &mut self,
        grant: Grant,
        id: LeaseId,
        seq: u32,
        payload: Payload,
        len: usize,
    ) -> Result<Receipt, Error> {
        if self.check_write(grant, id, seq, &payload)?.is_some() {
            return Err(Error::SequenceConflict);
        }
        if !(1..=4096).contains(&len) {
            return Err(Error::InvalidInput);
        }
        let receipt = Receipt {
            seq,
            written_bytes: len,
            before: self.transcript.end(),
            stream: self.stream,
        };
        self.policy.last = Some(LastWrite {
            payload,
            receipt,
            complete: false,
        });
        // The last representable sequence can finish, but never wrap.
        self.policy.lease.as_mut().unwrap().next_seq = seq.saturating_add(1);
        Ok(receipt)
    }

    pub fn finish_write(&mut self, id: LeaseId, seq: u32, success: bool) {
        if self.input_lease().is_none_or(|lease| lease.id != id) {
            return;
        }
        if let Some(last) = &mut self.policy.last
            && last.receipt.seq == seq
            && !last.complete
        {
            last.complete = true;
            if !success || seq == u32::MAX {
                self.take_input();
            }
        }
    }
}
