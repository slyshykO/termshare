//! Publication times for projected bytes. Recorded and read under the same
//! lock as the transcript. Wall clock adjustments never affect wait deadlines.
use std::collections::VecDeque;

use termshare_core::{ids::Offset, transcript::Page};

use crate::mcp::types::{MAX_PAGE_TIMESTAMPS, OutputTimestamp};

// Up to 256 KiB per session even for a slow stream of single-byte writes.
const MAX_TIMESTAMPS: usize = 16_384;

struct Stamp {
    start: Offset,
    unix_ms: u64,
}

#[derive(Default)]
pub(super) struct OutputTimes(VecDeque<Stamp>);

impl OutputTimes {
    /// Record one nonempty append, including a chunk larger than the ring.
    pub(super) fn record(&mut self, start: Offset, base: Offset, unix_ms: u64) {
        let times = &mut self.0;
        if start <= base {
            times.clear();
        } else {
            while times.get(1).is_some_and(|stamp| stamp.start <= base) {
                times.pop_front();
            }
            if let Some(first) = times.front_mut() {
                first.start = first.start.max(base);
            }
        }
        if times.back().is_some_and(|stamp| stamp.unix_ms == unix_ms) {
            return;
        }
        if times.len() == MAX_TIMESTAMPS {
            times.pop_front();
        }
        times.push_back(Stamp {
            start: start.max(base),
            unix_ms,
        });
    }

    /// Only inspect the range returned by a grant-checked read. A page may
    /// start inside a run, or before the oldest retained timing record.
    pub(super) fn for_page(&self, page: &mut Page) -> Vec<OutputTimestamp> {
        if page.text.is_empty() {
            return Vec::new();
        }
        let after = self.0.partition_point(|stamp| stamp.start <= page.start);
        let mut entries = vec![OutputTimestamp {
            start: page.start.to_string(),
            unix_ms: after.checked_sub(1).map(|i| self.0[i].unix_ms),
        }];
        for stamp in self.0.range(after..) {
            if stamp.start >= page.next {
                break;
            }
            if entries.len() == MAX_PAGE_TIMESTAMPS {
                // Every publication boundary is also a UTF-8 boundary. Resume
                // here so no time or text is skipped on a very dense page.
                page.text.truncate((stamp.start.0 - page.start.0) as usize);
                page.next = stamp.start;
                page.has_more = true;
                page.eof = false;
                break;
            }
            entries.push(OutputTimestamp {
                start: stamp.start.to_string(),
                unix_ms: Some(stamp.unix_ms),
            });
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termshare_core::{Error, Session, ids::BridgeId, lifecycle::Event, transcript::MAX_LIMIT};

    fn running(capacity: usize) -> Session {
        let mut session = Session::new(capacity);
        session.transition(Event::Started).unwrap();
        session
    }

    fn append(session: &mut Session, times: &mut OutputTimes, text: &str, ms: u64) {
        let start = session.transcript().end();
        session.append(text).unwrap();
        times.record(start, session.transcript().base(), ms);
    }

    #[test]
    fn timestamps_are_clipped_to_the_grant_cursor_and_utf8_page() {
        let mut session = running(64);
        let mut times = OutputTimes::default();
        append(&mut session, &mut times, "private", 500);
        let grant = session
            .share(BridgeId::random(), Default::default())
            .unwrap();
        let floor = session.transcript().end();
        let mut empty = session.read_for(grant, floor, 4).unwrap();
        assert!(times.for_page(&mut empty).is_empty());
        append(&mut session, &mut times, "abc", 500);
        append(&mut session, &mut times, "🦀!", 400);
        assert_eq!(times.0.len(), 2);
        assert_eq!(
            session.read_for(grant, Offset(0), 4),
            Err(Error::BeforeGrant)
        );
        let mut first = session.read_for(grant, floor, 4).unwrap();
        let stamps = times.for_page(&mut first);
        assert_eq!(first.text, "abc");
        assert_eq!(stamps.len(), 1);
        assert_eq!(stamps[0].start, floor.to_string());
        assert_eq!(stamps[0].unix_ms, Some(500));
        let mut middle = session.read_for(grant, Offset(9), 6).unwrap();
        let stamps = times.for_page(&mut middle);
        assert_eq!(middle.text, "c🦀!");
        assert_eq!(stamps.len(), 2);
        assert_eq!(stamps[0].start, "9");
        assert_eq!(stamps[1].start, "10");
        assert_eq!(stamps[1].unix_ms, Some(400));
    }

    #[test]
    fn eviction_preserves_only_the_retained_suffix_and_its_times() {
        let mut session = running(8);
        let mut times = OutputTimes::default();
        let grant = session
            .share(BridgeId::random(), Default::default())
            .unwrap();
        append(&mut session, &mut times, "🌍test", 10);
        append(&mut session, &mut times, "你", 20);
        let mut page = session.read_for(grant, Offset(0), 8).unwrap();
        let stamps = times.for_page(&mut page);
        assert_eq!(page.dropped, 4);
        assert_eq!(stamps[0].start, "4");
        assert_eq!(stamps[0].unix_ms, Some(10));
        assert_eq!(stamps[1].start, "8");
        append(&mut session, &mut times, "a long chunk 🦀Ж!", 30);
        let mut page = session.read_for(grant, Offset(0), 8).unwrap();
        let stamps = times.for_page(&mut page);
        assert_eq!(times.0.len(), 1);
        assert_eq!(stamps.len(), 1);
        assert_eq!(stamps[0].start, page.start.to_string());
        assert_eq!(stamps[0].unix_ms, Some(30));
    }

    #[test]
    fn bounded_times_age_out_without_evicting_text_or_skipping_dense_pages() {
        let mut session = running(64 * 1024);
        let mut times = OutputTimes::default();
        let grant = session
            .share(BridgeId::random(), Default::default())
            .unwrap();
        for ms in 0..MAX_TIMESTAMPS + 3 {
            append(&mut session, &mut times, "€", ms as u64);
        }
        session.transition(Event::OutputEof).unwrap();
        assert_eq!(times.0.len(), MAX_TIMESTAMPS);
        let mut cursor = Offset(0);
        loop {
            let mut page = session.read_for(grant, cursor, MAX_LIMIT).unwrap();
            let stamps = times.for_page(&mut page);
            assert_eq!(page.dropped, 0);
            assert_eq!(page.text.len() as u64, page.next.0 - cursor.0);
            assert_eq!(stamps[0].start, cursor.to_string());
            assert!(stamps.len() <= MAX_PAGE_TIMESTAMPS);
            if cursor == Offset(0) {
                assert_eq!(stamps[0].unix_ms, None);
                assert_eq!(stamps[1].start, "9");
                assert_eq!(stamps[1].unix_ms, Some(3));
            } else {
                assert_eq!(stamps[0].unix_ms, Some(cursor.0 / 3));
            }
            assert_eq!(page.eof, !page.has_more);
            if !page.has_more {
                assert_eq!(page.next, session.transcript().end());
                break;
            }
            assert!(page.next > cursor);
            cursor = page.next;
        }
    }
}
