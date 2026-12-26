mod common;

use std::time::Duration;

use termshare_core::{
    Error, Session,
    ids::{BridgeId, Offset},
    lifecycle::{ChildExit, DRAIN_GRACE, Event, Failure, RETENTION, STOP_GRACE, State},
    matcher::{DEFAULT_TIMEOUT, WaitPoll, WaitResult, WaitStatus},
    transcript::Capture,
};

use common::running;

const SUCCESS: ChildExit = ChildExit { code: Some(0) };
const TICK: Duration = Duration::from_millis(1);

#[test]
fn exit_before_eof_preserves_the_final_suffix_until_retention_expires() {
    let (mut session, grant) = running(16);
    session.append("head").unwrap();
    session.transition(Event::ChildExited(SUCCESS)).unwrap();
    assert_eq!(session.state(), State::Draining);
    assert_eq!(session.child_exit(), Some(SUCCESS));
    assert!(!session.read_for(grant, Offset(0), 4).unwrap().eof);
    session.advance_to(TICK).unwrap();
    session.append("tail").unwrap();
    session.transition(Event::OutputEof).unwrap();
    assert_eq!(session.state(), State::Exited);
    assert_eq!(session.append("late"), Err(Error::InvalidTransition));
    let first = session.read_for(grant, Offset(0), 4).unwrap();
    assert!(!first.eof && first.has_more);
    let last = session.read_for(grant, first.next, 4).unwrap();
    assert_eq!(last.text, "tail");
    assert!(last.eof && !last.incomplete);
    session.advance_to(RETENTION).unwrap();
    assert_eq!(session.state(), State::Exited);
    session.advance_to(RETENTION + TICK).unwrap();
    assert_eq!(session.state(), State::Removed);
    assert_eq!(session.read_for(grant, Offset(0), 8), Err(Error::NotFound));
    assert_eq!(
        session.transition(Event::Started),
        Err(Error::InvalidTransition)
    );
}

#[test]
fn eof_before_exit_waits_for_reaping_even_when_there_is_no_exit_code() {
    let (mut session, grant) = running(8);
    session.transition(Event::OutputEof).unwrap();
    assert_eq!(session.append("late"), Err(Error::InvalidTransition));
    session.advance_to(RETENTION).unwrap();
    assert_eq!(session.state(), State::Draining);
    assert_eq!(session.child_exit(), None);
    assert!(session.read_for(grant, Offset(0), 4).unwrap().eof);
    session.transition(Event::Stop).unwrap();
    let killed = ChildExit { code: None };
    session.transition(Event::ChildExited(killed)).unwrap();
    assert_eq!(session.state(), State::Exited);
    assert_eq!(session.child_exit(), Some(killed));
    session.transition(Event::Remove).unwrap();
    assert_eq!(session.state(), State::Removed);
}

#[test]
fn drain_timeout_marks_incomplete_without_changing_exit_status() {
    let (mut session, grant) = running(16);
    session.append("partial").unwrap();
    let mut wait = session
        .wait_for(grant, Offset(0), "complete", DEFAULT_TIMEOUT)
        .unwrap();
    session.transition(Event::ChildExited(SUCCESS)).unwrap();
    session.advance_to(DRAIN_GRACE - TICK).unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    session.advance_to(DRAIN_GRACE).unwrap();
    assert_eq!(session.state(), State::Failed(Failure::DrainTimeout));
    assert_eq!(session.child_exit(), Some(SUCCESS));
    let page = session.read_for(grant, Offset(0), 8).unwrap();
    assert_eq!(page.text, "partial");
    assert!(page.eof && page.incomplete);
    assert_eq!(
        wait.poll(&session),
        Ok(WaitPoll::Ready(WaitResult {
            status: WaitStatus::Eof,
            next: Offset(7),
            incomplete: true,
        }))
    );
}

#[test]
fn stop_deadline_survives_eof_and_does_not_invent_an_exit() {
    let (mut session, grant) = running(8);
    session.give_input(grant, DEFAULT_TIMEOUT, true).unwrap();
    session.transition(Event::Stop).unwrap();
    assert_eq!(session.state(), State::Stopping);
    assert!(session.input_lease().is_none());
    assert_eq!(
        session.give_input(grant, DEFAULT_TIMEOUT, true),
        Err(Error::WriteDenied)
    );
    session.append("final").unwrap();
    session.advance_to(STOP_GRACE - TICK).unwrap();
    session.transition(Event::OutputEof).unwrap();
    assert!(!session.termination_overdue());
    session.advance_to(STOP_GRACE).unwrap();
    assert!(session.termination_overdue());
    assert_eq!(session.child_exit(), None);
    session.transition(Event::CleanupFailed).unwrap();
    assert_eq!(session.state(), State::Failed(Failure::CleanupIncomplete));
    assert_eq!(session.transcript().capture(), Capture::Complete);
}

#[test]
fn invalid_events_and_clock_reversal_have_no_side_effects() {
    let mut session = Session::new(8);
    assert_eq!(session.state(), State::Starting);
    assert_eq!(
        session.share(BridgeId::random(), Default::default()),
        Err(Error::NotFound)
    );
    assert_eq!(session.append("early"), Err(Error::InvalidTransition));
    session.transition(Event::StartFailed).unwrap();
    assert_eq!(session.state(), State::Failed(Failure::Startup));
    assert_eq!(
        session.transition(Event::Started),
        Err(Error::InvalidTransition)
    );

    let (mut session, _) = running(8);
    assert_eq!(
        session.transition(Event::Remove),
        Err(Error::InvalidTransition)
    );
    session.transition(Event::ChildExited(SUCCESS)).unwrap();
    session.advance_to(TICK).unwrap();
    assert_eq!(
        session.advance_to(Duration::ZERO),
        Err(Error::ClockReversed)
    );
    assert_eq!(
        session.transition(Event::ChildExited(ChildExit { code: Some(1) })),
        Err(Error::InvalidTransition)
    );
    assert_eq!(session.child_exit(), Some(SUCCESS));
    assert_eq!(session.state(), State::Draining);
}
