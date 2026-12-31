mod common;

use std::time::Duration;

use termshare_core::{
    Error,
    ids::{BridgeId, Offset},
    lifecycle::State,
    matcher::{DEFAULT_TIMEOUT, WaitPoll},
    policy::{MAX_INPUT_LEASE, MIN_INPUT_LEASE, Payload, ShareOptions},
};

use common::running;

const TTL: Duration = Duration::from_mins(1);

#[test]
fn receipts_are_authorized_and_reserved_once_at_the_dispatch_cursor() {
    let (mut session, grant) = running(64);
    let id = session.give_input(grant, TTL, true).unwrap().id;
    let payload = Payload::Text(b"hello".to_vec());
    session.append("prompt>").unwrap();
    assert_eq!(
        session.check_write(grant, id, 0, &payload),
        Err(Error::SequenceConflict)
    );
    let receipt = session
        .reserve_write(grant, id, 1, payload.clone(), 5)
        .unwrap();
    assert_eq!(receipt.before, Offset(7));
    session.append("echo").unwrap();
    assert_eq!(
        session.check_write(grant, id, 1, &payload),
        Err(Error::InProgress)
    );
    assert_eq!(
        session.check_write(grant, id, 1, &Payload::Key(1)),
        Err(Error::SequenceConflict)
    );
    assert_eq!(
        session.check_write(grant, id, 2, &payload),
        Err(Error::WriterBusy)
    );
    session.finish_write(id, 1, true);
    assert_eq!(
        session.check_write(grant, id, 1, &payload),
        Ok(Some(receipt))
    );
    assert_eq!(
        session.check_write(grant, id, 3, &payload),
        Err(Error::SequenceConflict)
    );
    session
        .reserve_write(grant, id, 2, payload.clone(), 5)
        .unwrap();
    session.finish_write(id, 2, true);
    assert_eq!(
        session.check_write(grant, id, 1, &payload),
        Err(Error::SequenceConflict)
    );
    session.advance_to(TTL).unwrap();
    assert_eq!(
        session.check_write(grant, id, 2, &payload),
        Err(Error::LeaseExpired)
    );
    let next = session.give_input(grant, TTL, true).unwrap();
    assert_ne!(next.id, id);
    assert_eq!(
        session.check_write(grant, id, 2, &payload),
        Err(Error::LeaseExpired)
    );
    session
        .share(grant.bridge(), ShareOptions::default())
        .unwrap();
    assert_eq!(
        session.check_write(grant, next.id, 1, &payload),
        Err(Error::NotFound)
    );
}

#[test]
fn access_belongs_to_a_session_and_connection_and_history_is_opt_in() {
    let (mut session, first) = running(8);
    let second = BridgeId::random();
    assert_eq!(session.grant(second), Err(Error::NotFound));
    session.append("private").unwrap();
    let observer = session.share(second, ShareOptions::default()).unwrap();
    assert_eq!(
        session.visible_range(observer).unwrap(),
        Offset(7)..Offset(7)
    );
    assert_eq!(session.authorize_screen(observer), Err(Error::ScreenDenied));
    assert_eq!(
        session.read_for(observer, Offset(0), 8),
        Err(Error::BeforeGrant)
    );
    assert_eq!(
        session
            .wait_for(observer, Offset(0), "private", DEFAULT_TIMEOUT)
            .err(),
        Some(Error::BeforeGrant)
    );
    session.append("hello").unwrap();
    assert_eq!(
        session.read_for(first, Offset(0), 8).unwrap().text,
        "atehello"
    );
    assert_eq!(
        session.read_for(observer, Offset(7), 8).unwrap().text,
        "hello"
    );
    let screen = session
        .share(
            second,
            ShareOptions {
                history: true,
                screen: true,
            },
        )
        .unwrap();
    assert_eq!(session.authorize_screen(screen), Ok(()));
    assert_eq!(
        session.visible_range(screen).unwrap(),
        Offset(4)..Offset(12)
    );
    assert_eq!(
        session.read_for(screen, Offset(3), 4),
        Err(Error::BeforeGrant)
    );
    session.append("more").unwrap();
    assert_eq!(
        session.visible_range(screen).unwrap(),
        Offset(8)..Offset(16)
    );
    assert_eq!(session.read_for(screen, Offset(4), 8).unwrap().dropped, 4);
    assert_eq!(session.authorize(observer), Err(Error::NotFound));
    assert_eq!(session.authorize_screen(first), Err(Error::ScreenDenied));
    let (mut other, _) = running(8);
    other.share(second, ShareOptions::default()).unwrap();
    assert_eq!(other.read_for(screen, Offset(4), 8), Err(Error::NotFound));
}

#[test]
fn replacement_and_revocation_invalidate_waits_queued_responses_and_leases() {
    let (mut session, first) = running(32);
    let bridge = first.bridge();
    let mut wait = session
        .wait_for(first, Offset(0), "hello", DEFAULT_TIMEOUT)
        .unwrap();
    assert_eq!(wait.poll(&session), Ok(WaitPoll::Pending));
    session.give_input(first, TTL, true).unwrap();
    let changed = session.share(bridge, ShareOptions::default()).unwrap();
    assert_ne!(first, changed);
    assert!(session.input_lease().is_none());
    assert_eq!(wait.poll(&session), Err(Error::NotFound));
    session.append("hello").unwrap();
    let queued = session.read_for(changed, Offset(0), 8).unwrap();
    assert_eq!(queued.text, "hello");
    session.give_input(changed, TTL, true).unwrap();
    session.revoke(bridge);
    assert!(session.input_lease().is_none());
    assert_eq!(session.authorize(changed), Err(Error::NotFound));
    assert_eq!(session.grant(bridge), Err(Error::NotFound));
    let fresh = session.share(bridge, ShareOptions::default()).unwrap();
    assert_eq!(session.authorize(changed), Err(Error::NotFound));
    assert_eq!(
        session.read_for(fresh, Offset(0), 8),
        Err(Error::BeforeGrant)
    );
    assert_eq!(session.state(), State::Running);
}

#[test]
fn lease_is_exclusive_private_and_expires_at_the_exact_deadline() {
    let (mut session, grant) = running(32);
    let other = session
        .share(BridgeId::random(), ShareOptions::default())
        .unwrap();
    assert_eq!(
        session.give_input(grant, TTL, false),
        Err(Error::WriteDenied)
    );
    session.set_controller_attached(true);
    let tick = Duration::from_millis(1);
    for ttl in [MIN_INPUT_LEASE - tick, MAX_INPUT_LEASE + tick] {
        assert_eq!(
            session.give_input(grant, ttl, false),
            Err(Error::InvalidLeaseDuration)
        );
    }
    let start = Duration::from_secs(1);
    session.advance_to(start).unwrap();
    let lease = session.give_input(grant, TTL, false).unwrap();
    assert_eq!(lease.expires_at, start + TTL);
    assert_eq!(session.lease_for(other), Ok(None));
    assert_eq!(session.give_input(other, TTL, false), Err(Error::Busy));
    session.advance_to(lease.expires_at - tick).unwrap();
    assert_eq!(session.lease_for(grant), Ok(Some(lease)));
    session.advance_to(lease.expires_at).unwrap();
    assert_eq!(session.lease_for(grant), Ok(None));
    let new = session.give_input(other, MAX_INPUT_LEASE, false).unwrap();
    assert_ne!(new.id, lease.id);
    assert_eq!(new.expires_at, lease.expires_at + MAX_INPUT_LEASE);
    assert_eq!(session.take_input(), Some(new));
    assert!(session.input_lease().is_none());
}

#[test]
fn detach_is_independent_of_child_lifetime_and_other_bridges() {
    let (mut session, grant) = running(16);
    let other = session
        .share(BridgeId::random(), ShareOptions::default())
        .unwrap();
    session.set_controller_attached(true);
    session.give_input(grant, MIN_INPUT_LEASE, false).unwrap();
    session.set_controller_attached(false);
    assert!(session.input_lease().is_none());
    let lease = session.give_input(grant, TTL, true).unwrap();
    session.set_controller_attached(true);
    session.set_controller_attached(false);
    session.revoke(other.bridge());
    assert_eq!(session.input_lease(), Some(lease));
    session.revoke(grant.bridge());
    assert!(session.input_lease().is_none());
    assert_eq!(session.state(), State::Running);
    assert_eq!(session.append("still running"), Ok(()));
}

#[test]
fn serial_authority_is_scoped_expiring_and_independent_of_typing() {
    use termshare_core::lifecycle::Event;
    let (mut session, grant) = running(64);
    assert_eq!(session.grant_serial(grant, TTL), Err(Error::ControlDenied));
    session.set_controller_attached(true);
    for ms in [999, 300_001] {
        assert_eq!(
            session.grant_serial(grant, Duration::from_millis(ms)),
            Err(Error::InvalidSerialDuration)
        );
    }
    let other = session
        .share(BridgeId::random(), Default::default())
        .unwrap();
    let keyboard = session.give_input(grant, TTL, false).unwrap();
    let turn = session
        .grant_serial(grant, Duration::from_secs(300))
        .unwrap();
    assert_eq!(session.grant_serial(other, TTL), Err(Error::Busy));
    assert_eq!(
        session.revoke_serial(other.bridge()),
        Err(Error::ControlDenied)
    );
    session.revoke_serial(grant.bridge()).unwrap();
    assert_eq!(session.input_lease(), Some(keyboard));
    let next = session.grant_serial(grant, Duration::from_secs(1)).unwrap();
    assert_ne!(turn.id, next.id);
    assert_eq!(
        session.authorize_serial(grant, turn.id),
        Err(Error::ControlDenied)
    );
    assert_eq!(
        session.authorize_serial(other, next.id),
        Err(Error::ControlDenied)
    );
    assert!(session.authorize_serial(grant, next.id).is_ok());
    session.take_input();
    session.give_input(other, TTL, false).unwrap();
    assert_eq!(session.authorize_serial(grant, next.id), Err(Error::Busy));
    session.take_input();
    session.advance_to(Duration::from_millis(999)).unwrap();
    assert_eq!(
        session.serial_control(),
        Some((next, Duration::from_millis(1)))
    );
    session.advance_to(Duration::from_secs(1)).unwrap();
    assert!(session.serial_control().is_none());
    session.grant_serial(grant, TTL).unwrap();
    session.revoke(other.bridge());
    assert!(session.serial_control().is_some());
    let replacement = session.share(grant.bridge(), Default::default()).unwrap();
    assert!(session.serial_control().is_none());
    assert_eq!(session.grant_serial(grant, TTL), Err(Error::NotFound));
    session.grant_serial(replacement, TTL).unwrap();
    session.set_controller_attached(false);
    assert!(session.serial_control().is_none());
    session.set_controller_attached(true);
    session.grant_serial(replacement, TTL).unwrap();
    session.revoke(grant.bridge());
    assert!(session.serial_control().is_none());
    let new = session
        .share(BridgeId::random(), Default::default())
        .unwrap();
    session.grant_serial(new, TTL).unwrap();
    session.transition(Event::Stop).unwrap();
    assert!(session.serial_control().is_none());
}
