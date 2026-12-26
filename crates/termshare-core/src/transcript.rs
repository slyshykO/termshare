//! Bounded UTF-8 history with absolute byte offsets and independent range reads.

use std::collections::VecDeque;

use crate::{Error, ids::Offset};

pub const DEFAULT_CAPACITY: usize = 4 * 1024 * 1024;
pub const DEFAULT_LIMIT: usize = 4096;
pub const MAX_LIMIT: usize = 16_384;

#[derive(Debug, Eq, PartialEq)]
pub struct Page {
    pub text: String,
    pub start: Offset,
    pub next: Offset,
    pub end: Offset,
    pub dropped: u64,
    pub has_more: bool,
    pub eof: bool,
    pub incomplete: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Capture {
    #[default]
    Open,
    Complete,
    Incomplete,
}

/// One ring shared by all readers. No read modifies the ring or stores a cursor.
pub struct Transcript {
    bytes: VecDeque<u8>,
    capacity: usize,
    end: Offset,
    pub(crate) capture: Capture,
}

impl Transcript {
    pub fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::with_capacity(capacity),
            capacity,
            end: Offset(0),
            capture: Capture::Open,
        }
    }

    pub fn base(&self) -> Offset {
        Offset(self.end.0 - self.bytes.len() as u64)
    }

    pub fn end(&self) -> Offset {
        self.end
    }

    pub fn capture(&self) -> Capture {
        self.capture
    }

    /// Append projected text. A single oversized chunk never enters the ring in full.
    pub fn append(&mut self, text: &str) -> Result<(), Error> {
        if self.capture != Capture::Open {
            return Err(Error::InvalidTransition);
        }
        let end = self
            .end
            .0
            .checked_add(text.len() as u64)
            .ok_or(Error::Overflow)?;
        if text.len() >= self.capacity {
            self.bytes.clear();
            let start = text.ceil_char_boundary(text.len() - self.capacity);
            self.bytes.extend(&text.as_bytes()[start..]);
        } else {
            let excess = self.bytes.len().saturating_sub(self.capacity - text.len());
            self.bytes.drain(..excess);
            while self.continuation(0) {
                self.bytes.pop_front();
            }
            self.bytes.extend(text.as_bytes());
        }
        self.end = Offset(end);
        Ok(())
    }

    // Only whole UTF-8 scalars enter or leave the ring. At an arbitrary byte
    // index, the two high bits therefore suffice to detect a split scalar.
    fn continuation(&self, index: usize) -> bool {
        self.bytes.get(index).is_some_and(|b| b & 0xc0 == 0x80)
    }

    pub(crate) fn validate(&self, floor: Offset, requested: Offset) -> Result<usize, Error> {
        if requested < floor {
            return Err(Error::BeforeGrant);
        }
        if requested > self.end {
            return Err(Error::CursorAhead);
        }
        let index = requested.0.saturating_sub(self.base().0) as usize;
        if self.continuation(index) {
            return Err(Error::BadCursor);
        }
        Ok(index)
    }

    /// Read one page. Pass zero for owner reads. Agent reads go through
    /// Session::read_for, which supplies the floor of a live grant.
    pub fn read(&self, floor: Offset, requested: Offset, limit: usize) -> Result<Page, Error> {
        if !(4..=MAX_LIMIT).contains(&limit) {
            return Err(Error::InvalidLimit);
        }
        let first = self.validate(floor, requested)?;
        // Work in ring-relative indices so a page near u64::MAX cannot wrap.
        let mut last = first + limit.min(self.bytes.len() - first);
        while self.continuation(last) {
            last -= 1;
        }
        let bytes = self.bytes.range(first..last).copied().collect();
        let start = self.base().0 + first as u64;
        let next = Offset(self.base().0 + last as u64);
        Ok(Page {
            text: String::from_utf8(bytes).expect("range starts and ends on scalar boundaries"),
            start: Offset(start),
            next,
            end: self.end,
            dropped: start - requested.0,
            has_more: next < self.end,
            eof: self.capture != Capture::Open && next == self.end,
            incomplete: self.capture == Capture::Incomplete,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_counter_limit_rejects_append_without_mutation() {
        let mut ring = Transcript::new(8);
        let start = Offset(u64::MAX - 5);
        ring.end = start;
        ring.append("a🦀").unwrap();
        assert_eq!(ring.append("!"), Err(Error::Overflow));
        let page = ring.read(start, start, 4096).unwrap();
        assert_eq!(page.text, "a🦀");
        assert_eq!(page.next, Offset(u64::MAX));
    }
}
