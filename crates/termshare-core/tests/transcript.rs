mod common;

use std::{thread, time::Duration};

use proptest::prelude::*;
use termshare_core::{
    Error,
    ids::Offset,
    matcher::{WaitPoll, WaitResult, WaitStatus},
    transcript::{MAX_LIMIT, Transcript},
};

use common::running;

#[test]
fn ten_bytes_two_concurrent_readers_and_a_wait_on_the_same_grant() {
    let (mut session, grant) = running(10);
    session.append("abcdefghij").unwrap();
    thread::scope(|scope| {
        let a = scope.spawn(|| {
            let mut cursor = Offset(0);
            for (text, next) in [("abcd", 4), ("efgh", 8), ("ij", 10)] {
                let page = session.read_for(grant, cursor, 4).unwrap();
                assert_eq!(page.text, text);
                assert_eq!(page.start, cursor);
                assert_eq!(page.next, Offset(next));
                assert_eq!(page.end, Offset(10));
                assert_eq!(page.has_more, next < 10);
                assert!(!page.eof);
                cursor = page.next;
            }
        });
        let b = scope.spawn(|| session.read_for(grant, Offset(0), 10).unwrap());
        let mut wait = session
            .wait_for(grant, Offset(0), "defg", Duration::ZERO)
            .unwrap();
        assert_eq!(
            wait.poll(&session),
            Ok(WaitPoll::Ready(WaitResult {
                status: WaitStatus::Matched,
                next: Offset(7),
                incomplete: false,
            }))
        );
        a.join().unwrap();
        assert_eq!(b.join().unwrap().text, "abcdefghij");
    });
    assert_eq!(
        session.read_for(grant, Offset(0), 10).unwrap().text,
        "abcdefghij"
    );
}

#[test]
fn strict_cursor_encoding_preserves_large_values() {
    for number in [0, 1, (1 << 53) + 1, u64::MAX] {
        let encoded = Offset(number).to_string();
        assert_eq!(encoded.parse(), Ok(Offset(number)));
    }
    for invalid in [
        "",
        "01",
        " 1",
        "1 ",
        "+1",
        "-0",
        "1e9",
        "18446744073709551616",
    ] {
        assert_eq!(invalid.parse::<Offset>(), Err(Error::BadCursor));
    }
}

#[test]
fn scalar_boundaries_limits_and_empty_live_read() {
    let mut ring = Transcript::new(8);
    ring.append("A€B").unwrap();
    let read = |from, limit| ring.read(Offset(0), Offset(from), limit);
    let first = read(0, 4).unwrap();
    assert_eq!(first.text, "A€");
    assert_eq!(first.next, Offset(4));
    assert_eq!(read(4, MAX_LIMIT).unwrap().text, "B");
    let empty = read(5, 4).unwrap();
    assert_eq!(empty.text, "");
    assert_eq!(empty.start, empty.next);
    assert!(!empty.has_more && !empty.eof && !empty.incomplete);
    assert_eq!(read(2, 4), Err(Error::BadCursor));
    assert_eq!(read(3, 4), Err(Error::BadCursor));
    assert_eq!(read(6, 4), Err(Error::CursorAhead));
    for size in [0, 3, MAX_LIMIT + 1, usize::MAX] {
        assert_eq!(read(0, size), Err(Error::InvalidLimit));
    }
}

#[test]
fn eviction_floor_and_dropped_count_are_independent() {
    let mut ring = Transcript::new(80);
    ring.append(&"x".repeat(220)).unwrap();
    let page = ring.read(Offset(100), Offset(120), 4).unwrap();
    assert_eq!(page.start, Offset(140));
    assert_eq!(page.next, Offset(144));
    assert_eq!(page.end, Offset(220));
    assert_eq!(page.dropped, 20);
    assert_eq!(
        ring.read(Offset(100), Offset(80), 4),
        Err(Error::BeforeGrant)
    );
}

#[test]
fn eviction_rounds_up_and_page_end_rounds_down_even_across_wrap() {
    let mut ring = Transcript::new(8);
    ring.append("🌍test").unwrap();
    ring.append("你").unwrap();
    let page = ring.read(Offset(0), Offset(0), 6).unwrap();
    assert_eq!(page.dropped, 4);
    assert_eq!(page.text, "test");
    assert_eq!(ring.read(Offset(0), page.next, 4).unwrap().text, "你");
    ring.append("longer than capacity🦀Ж\r\n!").unwrap();
    let suffix = ring.read(Offset(0), Offset(0), 8).unwrap();
    assert_eq!(suffix.text, "Ж\r\n!");
    assert_eq!(suffix.next, ring.end());
    assert_eq!(suffix.dropped, ring.end().0 - 5);
}

proptest! {
    #[test]
    fn arbitrary_chunk_histories_match_an_unbounded_reference(
        capacity in 0..96usize,
        chunks in prop::collection::vec("[a-zА-Яі你🌍\r\n]{0,20}", 0..32),
        limits in (4..40usize, 4..40usize),
    ) {
        let mut ring = Transcript::new(capacity);
        let mut full = String::new();
        for chunk in chunks {
            ring.append(&chunk).unwrap();
            full.push_str(&chunk);
            let mut base = full.len().saturating_sub(capacity);
            while !full.is_char_boundary(base) {
                base += 1;
            }
            prop_assert_eq!(ring.base(), Offset(base as u64));
            prop_assert_eq!(ring.end(), Offset(full.len() as u64));
            for limit in [limits.0, limits.1] {
                let mut cursor = Offset(0);
                let mut reconstructed = String::new();
                loop {
                    let page = ring.read(Offset(0), cursor, limit).unwrap();
                    prop_assert_eq!(page.dropped, if cursor.0 == 0 { base as u64 } else { 0 });
                    prop_assert!(page.text.len() <= limit);
                    prop_assert_eq!(page.next.0 - page.start.0, page.text.len() as u64);
                    reconstructed.push_str(&page.text);
                    if !page.has_more {
                        prop_assert_eq!(page.next, ring.end());
                        break;
                    }
                    prop_assert!(page.next > cursor);
                    cursor = page.next;
                }
                prop_assert_eq!(reconstructed, &full[base..]);
            }
        }
    }
}
