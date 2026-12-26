//! Incremental literal matching with private state for each wait.

use std::time::Duration;

use crate::{Error, Session, ids::Offset, policy::Grant, transcript::DEFAULT_LIMIT};

pub const MAX_LITERAL: usize = 512;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitStatus {
    Matched,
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

/// Private KMP state. No retained output is copied between polls.
pub struct Wait {
    grant: Grant,
    needle: Box<str>,
    prefix: Vec<usize>,
    matched: usize,
    position: Offset,
    deadline: Duration,
    observed_end: Offset,
    result: Option<WaitResult>,
}

impl Session {
    /// Call after subscribing to changes so that the first poll cannot miss
    /// output arriving during registration. Dropping the wait cancels it.
    pub fn wait_for(
        &self,
        grant: Grant,
        cursor: Offset,
        literal: &str,
        timeout: Duration,
    ) -> Result<Wait, Error> {
        self.authorize(grant)?;
        self.transcript.validate(grant.floor, cursor)?;
        if literal.is_empty() || literal.len() > MAX_LITERAL {
            return Err(Error::InvalidLiteral);
        }
        if timeout > MAX_TIMEOUT {
            return Err(Error::InvalidTimeout);
        }

        let bytes = literal.as_bytes();
        let mut prefix = vec![0; bytes.len()];
        for i in 1..bytes.len() {
            prefix[i] = advance(bytes, &prefix, prefix[i - 1], bytes[i]);
        }
        Ok(Wait {
            grant,
            needle: literal.into(),
            prefix,
            matched: 0,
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
    pub fn deadline(&self) -> Duration {
        self.deadline
    }

    /// Examine at most one page per call. Never carry partial matches across
    /// an unread gap, a different session or a change of authorization.
    pub fn poll(&mut self, session: &Session) -> Result<WaitPoll, Error> {
        if let Some(result) = self.result {
            session.authorize(self.grant)?;
            return Ok(WaitPoll::Ready(result));
        }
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
            self.matched = advance(self.needle.as_bytes(), &self.prefix, self.matched, byte);
            self.position.0 += 1;
            if self.matched == self.needle.len() {
                return Ok(self.finish(WaitStatus::Matched, self.position, page.incomplete));
            }
        }
        if self.position < self.observed_end {
            Ok(WaitPoll::More)
        } else if page.eof && self.position == page.end {
            Ok(self.finish(WaitStatus::Eof, self.position, page.incomplete))
        } else if expired {
            let restart = Offset(self.position.0 - self.matched as u64);
            Ok(self.finish(WaitStatus::Timeout, restart, page.incomplete))
        } else {
            Ok(WaitPoll::Pending)
        }
    }

    fn finish(&mut self, status: WaitStatus, next: Offset, incomplete: bool) -> WaitPoll {
        self.matched = 0;
        let result = WaitResult {
            status,
            next,
            incomplete,
        };
        self.result = Some(result);
        WaitPoll::Ready(result)
    }
}
