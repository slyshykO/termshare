use termshare_core::{Session, ids::BridgeId, lifecycle::Event, policy::Grant};

/// All test sessions start at monotonic time zero. Only advance_to moves time.
pub fn running(capacity: usize) -> (Session, Grant) {
    let mut session = Session::new(capacity);
    session.transition(Event::Started).unwrap();
    let grant = session
        .share(BridgeId::random(), Default::default())
        .unwrap();
    (session, grant)
}
