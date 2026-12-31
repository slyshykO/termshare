//! Platform-independent state for one PTY. The caller serializes events and
//! advances the monotonic clock before processing events or firing timers.
//!
//! ```
//! use termshare_core::{Session, ids::BridgeId, lifecycle::Event, transcript::DEFAULT_LIMIT};
//!
//! let mut session = Session::new(1024);
//! session.transition(Event::Started)?;
//! session.append("private history")?;
//! let grant = session.share(BridgeId::random(), Default::default())?;
//! let cursor = session.visible_range(grant)?.end;
//! session.append("boot> ")?;
//! let page = session.read_for(grant, cursor, DEFAULT_LIMIT)?;
//! session.authorize(grant)?;
//! assert_eq!(page.text, "boot> ");
//! # Ok::<(), termshare_core::Error>(())
//! ```

use std::time::Duration;

use thiserror::Error;

pub mod ids;
pub mod lifecycle;
pub mod matcher;
pub mod policy;
pub mod transcript;

use ids::SessionId;
use lifecycle::Lifecycle;
use policy::Policy;
use transcript::Transcript;

/// Owned by one session actor. Only the owner should access the full transcript.
/// For agent calls resolve a live grant and use the grant-checked methods.
pub struct Session {
    id: SessionId,
    now: Duration,
    last_output: Duration,
    stream: u64,
    stream_start: ids::Offset,
    lifecycle: Lifecycle,
    policy: Policy,
    transcript: Transcript,
}

impl Session {
    pub fn new(capacity: usize) -> Self {
        Self {
            id: SessionId::random(),
            now: Duration::ZERO,
            last_output: Duration::ZERO,
            stream: 0,
            stream_start: ids::Offset(0),
            lifecycle: Lifecycle::default(),
            policy: Policy::default(),
            transcript: Transcript::new(capacity),
        }
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    /// A new observation window, even when the previous one was empty.
    /// History and absolute read cursors are unchanged.
    pub fn stream_boundary(&mut self) -> Result<(), Error> {
        self.stream = self.stream.checked_add(1).ok_or(Error::Overflow)?;
        self.stream_start = self.transcript.end();
        Ok(())
    }

    pub fn stream_start(&self) -> ids::Offset {
        self.stream_start
    }

    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum Error {
    #[error("cursor precedes the grant")]
    BeforeGrant,
    #[error("cursor is beyond the transcript end")]
    CursorAhead,
    #[error("invalid transcript cursor")]
    BadCursor,
    #[error("page limit must be 4 to 16384 bytes")]
    InvalidLimit,
    #[error("counter or deadline would overflow")]
    Overflow,
    #[error("literal must be 1 to 512 UTF-8 bytes")]
    InvalidLiteral,
    #[error("provide 1 to 8 literals")]
    InvalidLiteralCount,
    #[error("idle interval must be 1 to 30000 milliseconds")]
    InvalidIdle,
    #[error("choose exactly one of literals or idle_ms")]
    InvalidCondition,
    #[error("timeout exceeds 30 seconds")]
    InvalidTimeout,
    #[error("session not found")]
    NotFound,
    #[error("screen sharing is disabled")]
    ScreenDenied,
    #[error("invalid session transition")]
    InvalidTransition,
    #[error("monotonic time cannot move backwards")]
    ClockReversed,
    #[error(
        "input requires a running session and an attached controller unless detached input is allowed"
    )]
    WriteDenied,
    #[error("serial control requires a live observation grant and an attached controller")]
    ControlDenied,
    #[error("serial control has expired")]
    ControlExpired,
    #[error("expected canonical UUIDs, a non-nil request ID and a decimal revision")]
    InvalidSerialRequest,
    #[error("the serial port is closed")]
    PortClosed,
    #[error("the serial port changed or is changing")]
    PortChanged,
    #[error("serial control must last between 1 and 300 seconds")]
    InvalidSerialDuration,
    #[error("another bridge holds input")]
    Busy,
    #[error("input lease must last between 1 second and 3 hours")]
    InvalidLeaseDuration,
    #[error("the input lease has ended or changed")]
    LeaseExpired,
    #[error("the session is no longer running")]
    SessionExited,
    #[error("the sequence or payload conflicts with the current lease")]
    SequenceConflict,
    #[error("this action is still being written")]
    InProgress,
    #[error(
        "text must be nonempty and contain no control characters, with at most 4096 UTF-8 bytes including the ending"
    )]
    InvalidInput,
    #[error("Windows serial sessions cannot reliably deliver LF. Use cr or none")]
    UnsupportedEnding,
    #[error("Ctrl+C interrupts Windows Plink instead of sending a serial byte")]
    UnsupportedKey,
    #[error(
        "input delivery is uncertain. Do not retry. Ask the owner to inspect the device and take input"
    )]
    OutcomeUnknown,
    #[error("the PTY writer is busy")]
    WriterBusy,
}
