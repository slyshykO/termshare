//! Incremental literal matching and idle detection with private state for each wait.

use std::time::Duration;

use crate::{Error, Session, ids::Offset, policy::Grant, transcript::DEFAULT_LIMIT};

pub const MAX_LITERALS: usize = 8;
pub const MAX_LITERAL: usize = 512;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitStatus {
    Matched,
    Idle,
    Timeout,
    Gap,
    Eof,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitResult {
    pub status: WaitStatus,
    pub next: Offset,
    pub incomplete: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitPoll {
    /// Another retained page is available. Poll again without waiting for I/O.
    More,
    /// Caught up. Wait for output, a policy change or the deadline.
    Pending,
    Ready(WaitResult),
}

/// Private KMP state per literal. Each byte is visited in stream order.
struct Pattern {
    needle: Box<str>,
    prefix: Vec<usize>,
    matched: usize,
}

impl Pattern {
    fn new(literal: &str) -> Self {
        let bytes = literal.as_bytes();
        let mut prefix = vec![0; bytes.len()];
        for i in 1..bytes.len() {
            prefix[i] = advance(bytes, &prefix, prefix[i - 1], bytes[i]);
        }
        Self {
            needle: literal.into(),
            prefix,
            matched: 0,
        }
    }
}

enum Mode {
    Text(Vec<Pattern>),
    Idle {
        interval: Duration,
        quiet_since: Duration,
    },
}

pub struct Wait {
    stream: u64,
    grant: Grant,
    mode: Mode,
    matched_index: Option<usize>,
    position: Offset,
    deadline: Duration,
    observed_end: Offset,
    result: Option<WaitResult>,
}

pub fn validate_literals(literals: &[impl AsRef<str>]) -> Result<(), Error> {
    if !(1..=MAX_LITERALS).contains(&literals.len()) {
        return Err(Error::InvalidLiteralCount);
    }
    if literals
        .iter()
        .any(|s| !(1..=MAX_LITERAL).contains(&s.as_ref().len()))
    {
        return Err(Error::InvalidLiteral);
    }
    Ok(())
}

pub fn validate_idle(interval: Duration) -> Result<(), Error> {
    if !(Duration::from_millis(1)..=MAX_TIMEOUT).contains(&interval) {
        return Err(Error::InvalidIdle);
    }
    Ok(())
}

impl Session {
    /// Subscribe to changes before registering. Dropping a wait cancels it.
    pub fn wait_for(
        &self,
        grant: Grant,
        cursor: Offset,
        literal: &str,
        timeout: Duration,
    ) -> Result<Wait, Error> {
        self.wait_for_any(grant, cursor, &[literal], timeout)
    }

    /// Select the first literal to finish, breaking ties in input order.
    /// After a match, retrieve its zero-based index with [Wait::matched_index].
    pub fn wait_for_any(
        &self,
        grant: Grant,
        cursor: Offset,
        literals: &[impl AsRef<str>],
        timeout: Duration,
    ) -> Result<Wait, Error> {
        self.wait(grant, cursor, timeout, || {
            validate_literals(literals)?;
            let patterns = literals.iter().map(|s| Pattern::new(s.as_ref())).collect();
            Ok(Mode::Text(patterns))
        })
    }

    /// Measure silence from registration or the latest visible output.
    /// Registration always starts a fresh quiet period, even for old cursors.
    pub fn wait_for_idle(
        &self,
        grant: Grant,
        cursor: Offset,
        interval: Duration,
        timeout: Duration,
    ) -> Result<Wait, Error> {
        self.wait(grant, cursor, timeout, || {
            validate_idle(interval)?;
            Ok(Mode::Idle {
                interval,
                quiet_since: self.now,
            })
        })
    }

    fn wait(
        &self,
        grant: Grant,
        cursor: Offset,
        timeout: Duration,
        make_mode: impl FnOnce() -> Result<Mode, Error>,
    ) -> Result<Wait, Error> {
        self.authorize(grant)?;
        self.transcript.validate(grant.floor, cursor)?;
        let mode = make_mode()?;
        if timeout > MAX_TIMEOUT {
            return Err(Error::InvalidTimeout);
        }
        Ok(Wait {
            stream: self.stream,
            grant,
            mode,
            matched_index: None,
            position: cursor,
            deadline: self.now.checked_add(timeout).ok_or(Error::Overflow)?,
            observed_end: self.transcript.end(),
            result: None,
        })
    }
}

/// Longest suffix that is also a prefix, after consuming one more byte.
fn advance(needle: &[u8], prefix: &[usize], mut matched: usize, byte: u8) -> usize {
    while matched > 0 && needle[matched] != byte {
        matched = prefix[matched - 1];
    }
    matched + usize::from(needle[matched] == byte)
}

impl Wait {
    /// A combined wait must observe the same stream as its write, even
    /// when a close raced registration at exactly the receipt offset.
    pub fn in_stream(mut self, stream: u64) -> Self {
        self.stream = stream;
        self
    }

    pub fn matched_index(&self) -> Option<usize> {
        self.matched_index
    }

    /// Recompute the wakeup after each poll because new output postpones idle.
    pub fn deadline(&self) -> Duration {
        match self.mode {
            Mode::Text(_) => self.deadline,
            Mode::Idle {
                interval,
                quiet_since,
            } => self.deadline.min(quiet_since.saturating_add(interval)),
        }
    }

    /// Examine at most one page per call. Never carry partial matches across
    /// an unread gap, a different session or a change of authorization.
    pub fn poll(&mut self, session: &Session) -> Result<WaitPoll, Error> {
        if let Some(result) = self.result {
            session.authorize(self.grant)?;
            return Ok(WaitPoll::Ready(result));
        }
        if self.stream != session.stream || self.position < session.stream_start {
            session.authorize(self.grant)?;
            return Ok(self.finish(
                WaitStatus::Gap,
                session.stream_start.max(session.transcript.base()),
                session.transcript.capture() == crate::transcript::Capture::Incomplete,
            ));
        }
        let Mode::Text(patterns) = &mut self.mode else {
            return self.poll_idle(session);
        };
        let page = session.read_for(self.grant, self.position, DEFAULT_LIMIT)?;
        if page.dropped > 0 {
            return Ok(self.finish(WaitStatus::Gap, page.start, page.incomplete));
        }

        // After expiry finish only the backlog observed at registration or
        // by a prior poll. A late wakeup must not match post-deadline output.
        let expired = session.now >= self.deadline;
        if !expired {
            self.observed_end = page.end;
        }
        for byte in page.text.bytes() {
            if self.position == self.observed_end {
                break;
            }
            self.position.0 += 1;
            for (index, pattern) in patterns.iter_mut().enumerate() {
                pattern.matched = advance(
                    pattern.needle.as_bytes(),
                    &pattern.prefix,
                    pattern.matched,
                    byte,
                );
                if pattern.matched == pattern.needle.len() {
                    self.matched_index = Some(index);
                    return Ok(self.finish(WaitStatus::Matched, self.position, page.incomplete));
                }
            }
        }
        if self.position < self.observed_end {
            Ok(WaitPoll::More)
        } else if page.eof && self.position == page.end {
            Ok(self.finish(WaitStatus::Eof, self.position, page.incomplete))
        } else if expired {
            let longest = patterns.iter().map(|p| p.matched).max().unwrap_or(0);
            let restart = Offset(self.position.0 - longest as u64);
            Ok(self.finish(WaitStatus::Timeout, restart, page.incomplete))
        } else {
            Ok(WaitPoll::Pending)
        }
    }

    fn poll_idle(&mut self, session: &Session) -> Result<WaitPoll, Error> {
        use crate::transcript::Capture;
        session.authorize(self.grant)?;
        let transcript = session.transcript();
        let incomplete = transcript.capture() == Capture::Incomplete;
        if self.position < transcript.base() {
            return Ok(self.finish(WaitStatus::Gap, transcript.base(), incomplete));
        }
        // Only the visible end matters for silence. No pages need copying.
        let Mode::Idle {
            interval,
            quiet_since,
        } = &mut self.mode
        else {
            unreachable!()
        };
        if transcript.end() != self.position {
            if session.last_output > self.deadline {
                return Ok(self.finish(WaitStatus::Timeout, self.position, incomplete));
            }
            *quiet_since = (*quiet_since).max(session.last_output);
            self.position = transcript.end();
        }
        let idle_at = quiet_since.saturating_add(*interval);
        let status = if transcript.capture() != Capture::Open {
            WaitStatus::Eof
        } else if idle_at <= self.deadline && session.now >= idle_at {
            WaitStatus::Idle
        } else if session.now >= self.deadline {
            WaitStatus::Timeout
        } else {
            return Ok(WaitPoll::Pending);
        };
        Ok(self.finish(status, self.position, incomplete))
    }

    fn finish(&mut self, status: WaitStatus, next: Offset, incomplete: bool) -> WaitPoll {
        let result = WaitResult {
            status,
            next,
            incomplete,
        };
        self.result = Some(result);
        WaitPoll::Ready(result)
    }
}
