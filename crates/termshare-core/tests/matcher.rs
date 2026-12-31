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

#[test]
fn alternatives_finish_in_byte_order_then_input_order_across_pages() {
    let (mut session, grant) = running(DEFAULT_LIMIT * 2);
    session.append(&"a".repeat(DEFAULT_LIMIT - 1)).unwrap();
    session.append("€#more").unwrap();
    let mut any = session
        .wait_for_any(grant, Offset(0), &["more", "€#", "a€#"], Duration::ZERO)
        .unwrap();
    let mut one = session
        .wait_for_any(grant, Offset(0), &["a€#"], Duration::ZERO)
        .unwrap();
    let mut original = session
        .wait_for(grant, Offset(0), "a€#", Duration::ZERO)
        .unwrap();
    for expected in [
        WaitPoll::More,
        ready(WaitStatus::Matched, DEFAULT_LIMIT as u64 + 3),
    ] {
        for wait in [&mut any, &mut one, &mut original] {
            assert_eq!(wait.poll(&session), Ok(expected));
        }
    }
    assert_eq!(any.matched_index(), Some(1));
    assert_eq!(one.matched_index(), Some(0));
}

#[test]
fn alternative_timeout_preserves_earliest_restart_and_respects_eof() {
    let (mut session, grant) = running(32);
    let choices = ["a!", "aba#", "ba?"];
    session.append("zzababa").unwrap();
    let mut any = session
        .wait_for_any(grant, Offset(0), &choices, Duration::ZERO)
        .unwrap();
    assert_eq!(any.poll(&session), Ok(ready(WaitStatus::Timeout, 4)));
    assert_eq!(any.matched_index(), None);
    session.append("#").unwrap();
    session.transition(Event::OutputEof).unwrap();
    let mut resumed = session
        .wait_for_any(grant, Offset(4), &choices, DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(resumed.poll(&session), Ok(ready(WaitStatus::Matched, 8)));
    assert_eq!(resumed.matched_index(), Some(1));
    let mut last = session
        .wait_for_any(grant, Offset(8), &choices, DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(last.poll(&session), Ok(ready(WaitStatus::Eof, 8)));
}

#[test]
fn gaps_and_replaced_grants_invalidate_both_wait_modes() {
    let (mut session, grant) = running(4);
    let mut any = session
        .wait_for_any(grant, Offset(0), &["abc", "bc"], DEFAULT_TIMEOUT)
        .unwrap();
    let mut idle = session
        .wait_for_idle(grant, Offset(0), DEFAULT_TIMEOUT, MAX_TIMEOUT)
        .unwrap();
    session.append("ab").unwrap();
    for wait in [&mut any, &mut idle] {
        assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    }
    session.append("Xc---").unwrap();
    for wait in [&mut any, &mut idle] {
        assert_eq!(wait.poll(&session), Ok(ready(WaitStatus::Gap, 3)));
    }
    session.share(grant.bridge(), Default::default()).unwrap();
    for wait in [&mut any, &mut idle] {
        assert_eq!(wait.poll(&session), Err(Error::NotFound));
    }
}

#[test]
fn quiet_period_starts_at_registration_and_wins_a_deadline_tie() {
    let (mut session, grant) = running(16);
    let sec = Duration::from_secs;
    session.append("old").unwrap();
    session.advance_to(sec(20)).unwrap();
    let grant = session.share(grant.bridge(), Default::default()).unwrap();
    let mut idle = session
        .wait_for_idle(grant, Offset(3), sec(2), sec(2))
        .unwrap();
    assert_eq!(idle.deadline(), sec(22));
    session.advance_to(sec(21)).unwrap();
    session.append("").unwrap();
    assert_eq!(idle.poll(&session), Ok(WaitPoll::Pending));
    session.advance_to(sec(22)).unwrap();
    assert_eq!(idle.poll(&session), Ok(ready(WaitStatus::Idle, 3)));
    let mut poll = session
        .wait_for_idle(grant, Offset(3), sec(1), Duration::ZERO)
        .unwrap();
    assert_eq!(poll.poll(&session), Ok(ready(WaitStatus::Timeout, 3)));
    assert_eq!(
        session
            .wait_for_idle(grant, Offset(3), Duration::ZERO, sec(1))
            .err(),
        Some(Error::InvalidIdle)
    );
}

#[test]
fn bursts_postpone_idle_without_extending_the_overall_deadline() {
    let (mut session, grant) = running(32);
    let sec = Duration::from_secs;
    let mut short = session
        .wait_for_idle(grant, Offset(0), sec(2), sec(4))
        .unwrap();
    let mut long = session
        .wait_for_idle(grant, Offset(0), sec(2), sec(10))
        .unwrap();
    for t in 1..=3 {
        session.advance_to(sec(t)).unwrap();
        session.append("€").unwrap();
        for wait in [&mut short, &mut long] {
            assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
        }
        assert_eq!(long.deadline(), sec(t + 2));
    }
    assert_eq!(short.deadline(), sec(4));
    session.advance_to(sec(4)).unwrap();
    assert_eq!(short.poll(&session), Ok(ready(WaitStatus::Timeout, 9)));
    session.advance_to(sec(5)).unwrap();
    assert_eq!(long.poll(&session), Ok(ready(WaitStatus::Idle, 9)));
    let mut end = session
        .wait_for_idle(grant, Offset(0), sec(1), sec(3))
        .unwrap();
    session.transition(Event::OutputEof).unwrap();
    assert_eq!(end.poll(&session), Ok(ready(WaitStatus::Eof, 9)));
    session.revoke(grant.bridge());
    assert_eq!(end.poll(&session), Err(Error::NotFound));
}

#[test]
fn incomplete_capture_wakes_both_modes_before_their_deadlines() {
    let (mut session, grant) = running(32);
    let mut idle = session
        .wait_for_idle(grant, Offset(0), DEFAULT_TIMEOUT, MAX_TIMEOUT)
        .unwrap();
    let mut any = session
        .wait_for_any(grant, Offset(0), &["login:", "panic"], MAX_TIMEOUT)
        .unwrap();
    session.append("log").unwrap();
    for wait in [&mut any, &mut idle] {
        assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    }
    session.transition(Event::CleanupFailed).unwrap();
    for wait in [&mut any, &mut idle] {
        assert_eq!(
            wait.poll(&session),
            Ok(WaitPoll::Ready(WaitResult {
                status: WaitStatus::Eof,
                next: Offset(3),
                incomplete: true,
            }))
        );
    }
}

#[test]
fn stream_boundaries_interrupt_waits_but_keep_history() {
    let (mut session, grant) = running(64);
    session.append("bo").unwrap();
    let mut wait = session
        .wait_for(grant, Offset(0), "boot", DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    let mut idle = session
        .wait_for_idle(grant, Offset(2), Duration::from_secs(1), DEFAULT_TIMEOUT)
        .unwrap();
    session.stream_boundary().unwrap();
    session.append("ot").unwrap();
    for pending in [&mut wait, &mut idle] {
        assert_eq!(pending.poll(&session), Ok(ready(WaitStatus::Gap, 2)));
    }
    let mut historical = session
        .wait_for(grant, Offset(0), "boot", DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(historical.poll(&session), Ok(ready(WaitStatus::Gap, 2)));
    assert_eq!(session.read_for(grant, Offset(0), 64).unwrap().text, "boot");
    let mut fresh = session
        .wait_for(grant, Offset(2), "ot", DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(fresh.poll(&session), Ok(ready(WaitStatus::Matched, 4)));
}
