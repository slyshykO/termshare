mod common;

use std::time::Duration;

use proptest::prelude::*;
use termshare_core::{
    Error,
    ids::Offset,
    lifecycle::Event,
    matcher::{DEFAULT_TIMEOUT, MAX_TIMEOUT, WaitPoll, WaitResult, WaitStatus},
    transcript::DEFAULT_LIMIT,
};

use common::running;

fn ready(status: WaitStatus, next: u64) -> WaitPoll {
    WaitPoll::Ready(WaitResult {
        status,
        next: Offset(next),
        incomplete: false,
    })
}

#[test]
fn registration_and_split_prompt_without_line_ending() {
    let (mut session, grant) = running(64);
    let mut wait = session
        .wait_for(grant, Offset(0), "boot> ", DEFAULT_TIMEOUT)
        .unwrap();
    session.append("booting...bo").unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    session.append("ot> more boot> ").unwrap();
    assert_eq!(wait.poll(&session), Ok(ready(WaitStatus::Matched, 16)));
    assert_eq!(
        session.read_for(grant, Offset(16), 32).unwrap().text,
        "more boot> "
    );
}

#[test]
fn deadline_preserves_the_longest_overlapping_utf8_prefix() {
    let (mut session, grant) = running(64);
    session.append("xx€a€a€").unwrap();
    let mut wait = session
        .wait_for(grant, Offset(0), "€a€b", DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    session.advance_to(wait.deadline()).unwrap();
    assert_eq!(wait.poll(&session), Ok(ready(WaitStatus::Timeout, 6)));
    session.append("b!").unwrap();
    let mut retry = session
        .wait_for(grant, Offset(6), "€a€b", Duration::ZERO)
        .unwrap();
    assert_eq!(retry.poll(&session), Ok(ready(WaitStatus::Matched, 14)));
}

#[test]
fn gap_cannot_join_a_prefix_to_unrelated_output() {
    let (mut session, grant) = running(4);
    session.append("ab").unwrap();
    let mut wait = session
        .wait_for(grant, Offset(0), "abcd", DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    session.append("Xcd--").unwrap();
    assert_eq!(wait.poll(&session), Ok(ready(WaitStatus::Gap, 3)));
    let mut restarted = session
        .wait_for(grant, Offset(3), "abcd", Duration::ZERO)
        .unwrap();
    assert_eq!(restarted.poll(&session), Ok(ready(WaitStatus::Timeout, 7)));
}

#[test]
fn delayed_poll_cannot_consume_output_after_its_deadline() {
    let (mut session, grant) = running(16);
    let mut wait = session
        .wait_for(grant, Offset(0), "boot", DEFAULT_TIMEOUT)
        .unwrap();
    session.append("bo").unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    session
        .advance_to(wait.deadline() + Duration::from_secs(1))
        .unwrap();
    session.append("ot").unwrap();
    assert_eq!(wait.poll(&session), Ok(ready(WaitStatus::Timeout, 0)));
    let mut retry = session
        .wait_for(grant, Offset(0), "boot", Duration::ZERO)
        .unwrap();
    assert_eq!(retry.poll(&session), Ok(ready(WaitStatus::Matched, 4)));
}

#[test]
fn only_unread_eviction_breaks_a_wait() {
    let (mut session, grant) = running(4);
    let mut fast = session
        .wait_for(grant, Offset(0), "abcdef", DEFAULT_TIMEOUT)
        .unwrap();
    let mut slow = session
        .wait_for(grant, Offset(0), "abcdef", DEFAULT_TIMEOUT)
        .unwrap();
    session.append("abc").unwrap();
    assert_eq!(fast.poll(&session), Ok(WaitPoll::Pending));
    session.append("def").unwrap();
    assert_eq!(slow.poll(&session), Ok(ready(WaitStatus::Gap, 2)));
    assert_eq!(fast.poll(&session), Ok(ready(WaitStatus::Matched, 6)));
}

#[test]
fn zero_timeout_covers_the_original_backlog_in_bounded_steps() {
    let (mut session, grant) = running(DEFAULT_LIMIT * 3);
    session.append(&"x".repeat(DEFAULT_LIMIT - 1)).unwrap();
    session.append("abc").unwrap();
    let mut hit = session
        .wait_for(grant, Offset(0), "abc", Duration::ZERO)
        .unwrap();
    let mut miss = session
        .wait_for(grant, Offset(0), "later", Duration::ZERO)
        .unwrap();
    assert_eq!(hit.poll(&session), Ok(WaitPoll::More));
    assert_eq!(miss.poll(&session), Ok(WaitPoll::More));
    session.append("later").unwrap();
    let end = DEFAULT_LIMIT as u64 + 2;
    assert_eq!(hit.poll(&session), Ok(ready(WaitStatus::Matched, end)));
    assert_eq!(miss.poll(&session), Ok(ready(WaitStatus::Timeout, end)));
}

#[test]
fn last_bytes_are_scanned_before_eof_and_wait_results_need_live_access() {
    let (mut session, grant) = running(16);
    let mut hit = session
        .wait_for(grant, Offset(0), "last", DEFAULT_TIMEOUT)
        .unwrap();
    let mut miss = session
        .wait_for(grant, Offset(0), "LAST", DEFAULT_TIMEOUT)
        .unwrap();
    session.append("last").unwrap();
    session.transition(Event::OutputEof).unwrap();
    assert_eq!(hit.poll(&session), Ok(ready(WaitStatus::Matched, 4)));
    assert_eq!(miss.poll(&session), Ok(ready(WaitStatus::Eof, 4)));
    session.revoke(grant.bridge());
    assert_eq!(hit.poll(&session), Err(Error::NotFound));
}

#[test]
fn wait_validates_byte_caps_and_cursor_at_registration() {
    let (mut session, grant) = running(32);
    session.append("€").unwrap();
    let wait =
        |from, literal: &str, timeout| session.wait_for(grant, Offset(from), literal, timeout);
    assert_eq!(
        wait(0, "", Duration::ZERO).err(),
        Some(Error::InvalidLiteral)
    );
    assert_eq!(
        wait(0, &"🦀".repeat(129), DEFAULT_TIMEOUT).err(),
        Some(Error::InvalidLiteral)
    );
    assert!(wait(0, &"🦀".repeat(128), MAX_TIMEOUT).is_ok());
    assert_eq!(
        wait(0, "x", MAX_TIMEOUT + Duration::from_millis(1)).err(),
        Some(Error::InvalidTimeout)
    );
    assert_eq!(wait(1, "x", DEFAULT_TIMEOUT).err(), Some(Error::BadCursor));
    assert_eq!(
        wait(4, "x", DEFAULT_TIMEOUT).err(),
        Some(Error::CursorAhead)
    );
}

proptest! {
    #[test]
    fn streaming_results_agree_with_string_search(
        chunks in prop::collection::vec("[ab€]{0,12}", 0..16),
        needle in "[ab€]{1,6}",
    ) {
        let (mut session, grant) = running(1024);
        let mut wait = session.wait_for(grant, Offset(0), &needle, DEFAULT_TIMEOUT).unwrap();
        let mut history = String::new();
        for chunk in chunks {
            session.append(&chunk).unwrap();
            history.push_str(&chunk);
            let expected = history.find(&needle).map_or(WaitPoll::Pending, |i| {
                ready(WaitStatus::Matched, (i + needle.len()) as u64)
            });
            prop_assert_eq!(wait.poll(&session), Ok(expected));
        }
    }
}
