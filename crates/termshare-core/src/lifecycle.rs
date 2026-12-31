//! Session transitions with separate child exit and output EOF events.

use std::time::Duration;

use crate::{Error, Session, transcript::Capture};

pub const STOP_GRACE: Duration = Duration::from_secs(2);
pub const DRAIN_GRACE: Duration = Duration::from_secs(2);
pub const RETENTION: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum State {
    #[default]
    Starting,
    Running,
    Stopping,
    /// Waiting for either the final output or the child's exit status.
    Draining,
    Exited,
    Failed(Failure),
    Removed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Startup,
    DrainTimeout,
    CleanupIncomplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Started,
    StartFailed,
    Stop,
    ChildExited(ChildExit),
    OutputEof,
    CleanupFailed,
    Remove,
}

/// Even a child without an exit code (e.g. killed by a signal) was reaped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChildExit {
    pub code: Option<i32>,
}

#[derive(Default)]
pub(crate) struct Lifecycle {
    state: State,
    since: Duration,
    exit: Option<ChildExit>,
}

impl Session {
    pub fn state(&self) -> State {
        self.lifecycle.state
    }

    pub fn child_exit(&self) -> Option<ChildExit> {
        self.lifecycle.exit
    }

    /// The supervisor must continue cleanup even after its normal grace period.
    pub fn termination_overdue(&self) -> bool {
        self.state() == State::Stopping && self.now - self.lifecycle.since >= STOP_GRACE
    }

    /// Supply elapsed monotonic time from a fixed origin. No wall clock or
    /// sleep is needed to exercise a deadline. Time advances before events.
    pub fn advance_to(&mut self, now: Duration) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::ClockReversed);
        }
        self.now = now;
        self.policy.expire(now);
        let elapsed = now - self.lifecycle.since;
        match self.state() {
            State::Draining if self.child_exit().is_some() && elapsed >= DRAIN_GRACE => {
                self.enter(State::Failed(Failure::DrainTimeout));
            }
            State::Exited if elapsed >= RETENTION => self.enter(State::Removed),
            _ => {}
        }
        Ok(())
    }

    pub fn transition(&mut self, event: Event) -> Result<(), Error> {
        use State::*;

        let next = match (self.state(), event) {
            (Starting, Event::Started) => Running,
            (Starting, Event::StartFailed) => Failed(Failure::Startup),
            (Running | Draining, Event::Stop) if self.child_exit().is_none() => Stopping,
            (Running | Stopping | Draining, Event::ChildExited(exit))
                if self.child_exit().is_none() =>
            {
                self.lifecycle.exit = Some(exit);
                if self.transcript.capture() == Capture::Open {
                    Draining
                } else {
                    Exited
                }
            }
            (Running | Stopping | Draining, Event::OutputEof)
                if self.transcript.capture() == Capture::Open =>
            {
                self.transcript.capture = Capture::Complete;
                if self.child_exit().is_some() {
                    Exited
                } else if self.state() == Stopping {
                    // EOF must not restart the termination grace period.
                    return Ok(());
                } else {
                    Draining
                }
            }
            (Running | Stopping | Draining, Event::CleanupFailed) => {
                Failed(Failure::CleanupIncomplete)
            }
            (Exited | Failed(_), Event::Remove) => Removed,
            _ => return Err(Error::InvalidTransition),
        };
        self.enter(next);
        Ok(())
    }

    fn enter(&mut self, state: State) {
        self.lifecycle.state = state;
        self.lifecycle.since = self.now;
        if state != State::Running {
            self.take_input();
            self.take_serial();
        }
        if matches!(state, State::Failed(_)) && self.transcript.capture() == Capture::Open {
            self.transcript.capture = Capture::Incomplete;
        }
        if state == State::Removed {
            self.policy = Default::default();
        }
    }

    /// Final output can still arrive after stop or child exit, up to EOF.
    pub fn append(&mut self, text: &str) -> Result<(), Error> {
        if !matches!(
            self.state(),
            State::Running | State::Stopping | State::Draining
        ) {
            return Err(Error::InvalidTransition);
        }
        self.transcript.append(text)?;
        if !text.is_empty() {
            self.last_output = self.now;
        }
        Ok(())
    }
}
