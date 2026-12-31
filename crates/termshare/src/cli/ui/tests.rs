use std::time::{Duration, Instant};

use crossterm::event::{KeyCode::*, KeyEvent};
use ratatui::{Terminal, backend::TestBackend};

use super::{model::Connection, *};
use crate::ipc::wire::{BridgeInfo, GrantInfo, Info, InputStatus};

fn session(n: u32) -> Info {
    Info {
        session_id: format!("100000{n:02}-aaaa-4000-8000-000000000001"),
        name: format!("board-{n}"),
        pid: 1234 + n,
        state: "running".into(),
        rows: 24,
        cols: 80,
        serial: true,
        oldest: "0".into(),
        end: "0".into(),
        exit_code: None,
        incomplete: false,
        viewers: 2,
        shared: false,
        writer: Some("human".into()),
        input: InputStatus::default(),
    }
}

fn bridge(n: u32) -> BridgeInfo {
    BridgeInfo {
        bridge_id: format!("200000{n:02}-bbbb-4000-8000-000000000002"),
        label: "codex".into(),
        age_secs: 12,
        grants: vec![],
    }
}

fn shared() -> (Info, BridgeInfo) {
    let mut s = session(1);
    let mut b = bridge(1);
    s.shared = true;
    s.writer = Some(b.bridge_id.clone());
    s.input.holder = s.writer.clone();
    s.input.remaining_secs = 15;
    b.grants.push(GrantInfo {
        session_id: s.session_id.clone(),
        name: s.name.clone(),
        history: true,
        screen: false,
        remaining_ms: Some(14_500),
    });
    (s, b)
}

struct Fixture {
    now: Instant,
    model: Model,
    view: ViewState,
    terminal: Terminal<TestBackend>,
}

impl Fixture {
    fn new(scope: Scope) -> Self {
        let now = Instant::now();
        Self {
            now,
            model: Model::new(scope, now),
            view: ViewState::default(),
            terminal: Terminal::new(TestBackend::new(96, 24)).unwrap(),
        }
    }

    fn refresh(&mut self, sessions: Vec<Info>, bridges: Vec<BridgeInfo>) {
        self.model.refresh(sessions, bridges, self.now);
    }

    fn event(&mut self, event: Event) -> Effect {
        update(&mut self.model, &mut self.view, &event, self.now, self.now)
    }

    fn press(&mut self, code: KeyCode) -> Effect {
        self.event(Event::Key(KeyEvent::from(code)))
    }

    fn draw(&mut self, width: u16, height: u16) -> String {
        self.terminal.backend_mut().resize(width, height);
        self.terminal
            .draw(|frame| view::render(frame, &self.model, &mut self.view, self.now))
            .unwrap();
        self.model.after_draw(self.view.small, self.now);
        let buffer = self.terminal.backend().buffer();
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                row.trim_end().to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn row<'a>(screen: &'a str, needle: &str) -> &'a str {
    screen
        .lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("missing {needle} in\n{screen}"))
}

#[test]
fn empty_and_offline_states_offer_only_local_guidance() {
    let mut f = Fixture::new(Scope::All);
    assert!(f.draw(72, 18).contains("Daemon connecting"));
    f.model.connection = Connection::Offline;
    let offline = f.draw(72, 18);
    assert!(offline.contains("Daemon offline"));
    assert!(offline.contains("termshare daemon start"));
    f.refresh(vec![], vec![]);
    f.press(Down);
    f.press(Left);
    let empty = f.draw(72, 18);
    assert!(empty.contains("termshare run --name NAME -- PROGRAM"));
    assert!(empty.contains("call list_sessions"));
    f.refresh(vec![], vec![bridge(1)]);
    let screen = f.draw(72, 18);
    assert!(screen.contains("codex"));
    assert!(!row(&screen, "codex").contains("None"));
    f.refresh(vec![session(1)], vec![bridge(1)]);
    assert_eq!(f.model.session_index(), Some(0));
    f.model.connection = Connection::Offline;
    let stale = f.draw(72, 18);
    assert!(stale.contains("STALE") && stale.contains("board-1"));
}

#[test]
fn selection_survives_reordering_but_never_follows_a_reused_alias_or_label() {
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1), session(2)], vec![bridge(1), bridge(2)]);
    f.press(Down);
    f.press(Right);
    f.refresh(vec![session(2), session(1)], vec![bridge(2), bridge(1)]);
    let screen = f.draw(96, 24);
    assert!(screen.contains(&session(2).session_id));
    assert!(screen.contains(&bridge(2).bridge_id));
    assert!(row(&screen, "20000002").contains("› codex"));
    assert!(row(&screen, "board-2").contains("› board-2"));

    let mut replacement = session(3);
    replacement.name = session(2).name;
    f.refresh(vec![replacement], vec![bridge(3)]);
    let screen = f.draw(96, 24);
    assert!(!screen.contains(&session(2).session_id));
    assert!(!screen.contains(&bridge(2).bridge_id));
    assert!(!screen.contains("›"));
    f.refresh(vec![], vec![]);
    f.refresh(vec![session(3)], vec![bridge(3)]);
    assert_eq!(f.model.session_index(), None);
    assert_eq!(f.model.bridge_index(), None);
    f.press(Up);
    assert!(f.draw(72, 18).contains("Bridge disconnected"));
    f.press(Left);
    assert_eq!(f.model.session_index(), Some(0));
    assert_eq!(f.model.bridge_index(), Some(0));
}

#[test]
fn pinned_scope_never_falls_back_to_another_session() {
    let mut f = Fixture::new(Scope::Attached {
        session_id: session(2).session_id,
    });
    assert_eq!(f.press(Char('t')), Effect::Take(session(2).session_id));
    f.refresh(vec![session(1), session(2)], vec![bridge(1), bridge(2)]);
    assert_eq!(f.press(Up), Effect::Ignore);
    assert_eq!(f.press(Down), Effect::Ignore);
    f.press(Right);
    let screen = f.draw(72, 18);
    assert!(screen.contains("Attached") && screen.contains("Pinned session"));
    assert!(screen.contains(&session(2).session_id) && !screen.contains("board-1"));
    assert!(screen.contains(&bridge(2).bridge_id));
    f.refresh(vec![session(1)], vec![]);
    assert!(f.model.selected_session().is_none());
    assert!(f.draw(72, 18).contains("attached session is unavailable"));
}

#[test]
fn both_tables_scroll_at_the_retention_limit_and_keep_full_ids_on_resize() {
    let mut f = Fixture::new(Scope::All);
    // Registry retains up to eight exited sessions alongside eight live ones.
    let sessions = (1..=16)
        .map(|n| {
            let mut s = session(n);
            if n <= 8 {
                s.state = "exited".into();
                s.writer = None;
            }
            s
        })
        .collect();
    f.refresh(sessions, (1..=20).map(bridge).collect());
    for _ in 0..20 {
        f.press(Down);
        f.press(Right);
    }
    for (w, h) in [(120, 36), (96, 24), (80, 24), (72, 18)] {
        let screen = f.draw(w, h);
        assert!(row(&screen, "board-16").contains("› board-16"));
        assert!(row(&screen, "20000020").contains("› codex"));
        assert!(screen.contains(&session(16).session_id));
        assert!(screen.contains(&bridge(20).bridge_id));
        assert!(screen.contains("PID 1250") && screen.contains("q / Esc close"));
        assert_eq!(screen.contains("Viewers"), w >= 96 && h >= 24);
    }
    for _ in 0..20 {
        f.press(Left);
        f.press(Up);
    }
    let screen = f.draw(72, 18);
    assert!(row(&screen, "board-1 ").contains("exited"));
    assert!(row(&screen, "20000001").contains("› codex"));
    assert!(screen.contains("> Sessions"));
}

#[test]
fn grants_follow_the_session_id_and_expiry_requires_a_new_observation() {
    let mut f = Fixture::new(Scope::All);
    let (s, b) = shared();
    f.refresh(vec![s, session(2)], vec![b, bridge(2)]);
    let screen = f.draw(72, 18);
    let first = row(&screen, "20000001");
    assert!(first.contains("15s") && first.contains("Serial"));
    let granted = row(&screen, "› codex");
    assert!(granted.contains("Input") && granted.contains("yes") && granted.contains("no"));
    assert!(row(&screen, "20000002").contains("None"));
    f.press(Down);
    assert!(row(&f.draw(72, 18), "› codex").contains("None"));
    f.press(Up);
    f.now += Duration::from_millis(14_499);
    assert!(row(&f.draw(72, 18), "› codex").contains("1s"));
    f.now += Duration::from_millis(501);
    let screen = f.draw(72, 18);
    assert!(row(&screen, "› codex").contains("Updating"));
    assert!(row(&screen, "board-1").contains("0s"));
    assert!(screen.contains("Waiting for daemon confirmation"));
    let (s, mut b) = shared();
    b.grants[0].remaining_ms = None;
    f.refresh(vec![s], vec![b]);
    assert!(f.draw(96, 24).contains("Updating access"));
    let (mut s, mut b) = shared();
    s.input = InputStatus::default();
    s.writer = Some("human".into());
    b.grants[0].remaining_ms = None;
    f.refresh(vec![s], vec![b]);
    let screen = f.draw(96, 24);
    assert!(row(&screen, "› codex").contains("Observe"));
    assert!(!screen.contains("Updating"));
    f.model.sessions[0].shared = false;
    assert!(row(&f.draw(72, 18), "› codex").contains("Updating"));
}

#[test]
fn countdown_redraws_follow_fractional_leases_even_when_offline() {
    let mut f = Fixture::new(Scope::All);
    assert_eq!(f.model.next_countdown(f.now), None);
    let (s, b) = shared();
    f.refresh(vec![s], vec![b]);
    f.model.connection = Connection::Offline;
    let due = |ms| f.now + Duration::from_millis(ms);
    assert_eq!(f.model.next_countdown(f.now), Some(due(500)));
    assert_eq!(f.model.next_countdown(due(500)), Some(due(1000)));
    assert_eq!(f.model.next_countdown(due(14_500)), Some(due(15_000)));
    assert_eq!(f.model.next_countdown(due(15_000)), None);
}

#[test]
fn a_short_table_leaves_room_for_the_longer_one() {
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1)], (1..=6).map(bridge).collect());
    let screen = f.draw(72, 18);
    assert_eq!(screen.matches("codex").count(), 6);
    f.refresh((1..=6).map(session).collect(), vec![bridge(1)]);
    let screen = f.draw(72, 18);
    assert_eq!(screen.matches("board-").count(), 6);
}

#[test]
fn help_is_modal_and_resize_never_leaves_old_content_on_screen() {
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1), session(2)], vec![bridge(1)]);
    f.draw(96, 24);
    assert_eq!(
        f.event(Event::Key(KeyEvent::new(Char('?'), KeyModifiers::SHIFT))),
        Effect::Redraw
    );
    let help = f.draw(72, 18);
    assert!(help.contains("Manager help") && help.contains("Take input now"));
    assert_eq!(f.press(Down), Effect::Ignore);
    assert_eq!(f.model.session_index(), Some(0));
    assert_eq!(f.event(Event::Resize(60, 15)), Effect::Redraw);
    let small = f.draw(60, 15);
    assert!(small.contains("Resize to at least 72x18") && small.contains("q / Esc close"));
    assert!(!small.contains("Manager help") && !small.contains("board-1"));
    assert_eq!(f.press(Right), Effect::Ignore);
    assert_eq!(f.press(Esc), Effect::Close);
    assert!(f.draw(96, 24).contains("Manager help"));
    assert_eq!(f.press(Esc), Effect::Redraw);
    assert!(!f.draw(96, 24).contains("Manager help"));
    assert_eq!(f.press(Esc), Effect::Close);
    f.press(Char('?'));
    assert_eq!(f.press(Char('q')), Effect::Close);
}

#[test]
fn only_navigation_repeats_and_unprompted_confirmation_is_inert() {
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1), session(2)], vec![bridge(1)]);
    let key = |code, kind| Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
    assert_eq!(f.event(key(Down, KeyEventKind::Release)), Effect::Ignore);
    assert_eq!(f.model.session_index(), Some(0));
    assert_eq!(f.event(key(Down, KeyEventKind::Repeat)), Effect::Redraw);
    assert_eq!(f.model.session_index(), Some(1));
    for code in [Char(']'), Char('?'), Char('q'), Esc] {
        assert_eq!(f.event(key(code, KeyEventKind::Repeat)), Effect::Ignore);
    }
    assert_eq!(f.event(Event::Paste("q?]".into())), Effect::Ignore);
    assert_eq!(
        f.event(Event::Key(KeyEvent::new(Char('q'), KeyModifiers::CONTROL))),
        Effect::Ignore
    );
    for code in [Char('s'), Char('g'), Char('r'), Char('t'), Char('y'), Enter] {
        assert_eq!(f.event(key(code, KeyEventKind::Repeat)), Effect::Ignore);
    }
    assert_eq!(f.model.duration(), 60);
    for seconds in [120, 300, 600, 900, 1800, 3600, 7200, 10_800, 15, 30, 60] {
        f.press(Char(']'));
        assert_eq!(f.model.duration(), seconds);
    }
    for seconds in [30, 15, 10_800] {
        f.press(Char('['));
        assert_eq!(f.model.duration(), seconds);
    }
    assert!(f.draw(72, 18).contains("[ ] 3h"));
}

#[test]
fn three_hour_countdown_fits_both_compact_tables() {
    let mut f = Fixture::new(Scope::All);
    let (mut s, mut b) = shared();
    s.input.remaining_secs = 10_800;
    b.grants[0].remaining_ms = Some(10_800_000);
    f.refresh(vec![s], vec![b]);
    for expected in ["3:00:00", "2:59:59"] {
        let screen = f.draw(72, 18);
        assert!(row(&screen, "board-1").contains(expected));
        assert!(row(&screen, "› codex").contains(expected));
        f.now += Duration::from_secs(1);
    }
}

#[test]
fn long_untrusted_metadata_stays_in_its_cells_and_warnings_remain_visible() {
    let mut f = Fixture::new(Scope::All);
    let (mut s, mut b) = shared();
    s.name = format!("UART\x1b[2J\r\n{}", "x".repeat(48));
    s.state = "run\u{9b}ning".into();
    s.input.in_flight = true;
    b.label = format!("codex\u{202e}\t{}", "y".repeat(48));
    f.refresh(vec![s], vec![b]);
    let screen = f.draw(72, 18);
    assert!(screen.contains("UART�[2J��") && screen.contains("codex��"));
    assert!(row(&screen, "UART").contains("15s"));
    assert!(row(&screen, "codex").contains("Input"));
    assert!(screen.contains("Write in flight"));
    assert!(
        !screen
            .chars()
            .any(|ch| (ch.is_control() && ch != '\n') || ch == '\u{202e}')
    );
    f.model.sessions[0].input.uncertain = true;
    assert!(f.draw(72, 18).contains("Uncertain write"));
}

fn observing() -> (Info, BridgeInfo) {
    let (mut s, mut b) = shared();
    s.writer = Some("human".into());
    s.input = InputStatus::default();
    b.grants[0].remaining_ms = None;
    (s, b)
}

impl Fixture {
    fn give_dialog() -> Self {
        let mut f = Self::new(Scope::All);
        let (s, b) = observing();
        f.refresh(vec![s], vec![b, bridge(2)]);
        f.press(Char('g'));
        let dialog = f.draw(72, 18);
        assert!(dialog.contains("Give input for 60s"));
        assert!(dialog.contains("clean prompt") && dialog.contains("10s left"));
        assert!(dialog.contains("board-1") && dialog.contains("codex"));
        assert!(dialog.contains(&session(1).session_id) && dialog.contains(&bridge(1).bridge_id));
        f.now += Duration::from_millis(1);
        f
    }
}

#[test]
fn confirmation_requires_one_fresh_plain_press_after_drawing() {
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1)], vec![bridge(1), bridge(2)]);
    f.press(Right);
    f.press(Char('s'));
    f.press(Char('y'));
    assert!(f.model.pending.as_ref().unwrap().check_id.is_none());
    let captured = f.now;
    f.now += Duration::from_secs(1);
    let dialog = f.draw(72, 18);
    assert!(dialog.contains("echoed input") && dialog.contains(&bridge(2).bridge_id));
    f.now += Duration::from_millis(5);
    update(
        &mut f.model,
        &mut f.view,
        &Event::Key(KeyEvent::from(Char('y'))),
        captured,
        f.now,
    );
    f.event(Event::Paste("y".into()));
    f.event(Event::Key(KeyEvent::new(Char('y'), KeyModifiers::CONTROL)));
    for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
        f.event(Event::Key(KeyEvent::new_with_kind(
            Char('y'),
            KeyModifiers::NONE,
            kind,
        )));
    }
    f.press(Enter);
    assert!(f.model.pending.as_ref().unwrap().check_id.is_none());
    f.press(Char('y'));
    f.press(Char('y'));
    assert!(f.model.pending.as_ref().unwrap().check_id.is_some());
    let action = f
        .model
        .verified(&session(1), &[bridge(2), bridge(1)], None, 0, f.now)
        .unwrap();
    assert!(
        matches!(action, Action::Confirmed(Intent::Share, ref t, _) if t.bridge.as_ref().unwrap().id == bridge(2).bridge_id)
    );
    assert!(
        f.model
            .verified(&session(1), &[bridge(2)], None, 0, f.now)
            .is_none()
    );
    f.model.begin(action);
    assert_eq!(f.press(Char('y')), Effect::Ignore);
    f.model.completed(Outcome::Unknown);
    assert!(f.draw(72, 18).contains("Outcome unknown"));
    f.model.offline();
    f.press(Char('s'));
    assert!(f.model.pending.is_none());
    f.refresh(vec![session(1)], vec![bridge(1), bridge(2)]);
    assert!(f.draw(72, 18).contains("No automatic retry"));
    assert!(f.model.busy.is_none() && f.model.pending.is_none());
    assert_eq!(f.press(Char('y')), Effect::Ignore);
}

#[test]
fn a_new_bridge_or_changed_access_invalidates_the_displayed_decision() {
    let mut f = Fixture::give_dialog();
    let (s, mut b) = observing();
    b.bridge_id = bridge(3).bridge_id;
    f.refresh(vec![s], vec![b]);
    assert!(f.model.pending.is_none() && f.model.bridge_index().is_none());
    assert_eq!(f.press(Char('y')), Effect::Ignore);
    for change in 0..9 {
        let mut f = Fixture::give_dialog();
        f.press(Char('y'));
        let (mut s, mut b) = observing();
        let mut epoch = 0;
        match change {
            0 => s.writer = None,
            1 => s.input.generation += 1,
            2 => b.grants[0].screen = true,
            3 => b.grants[0].history = false,
            4 => epoch += 1,
            5 => s.session_id = session(2).session_id,
            6 => b.bridge_id = bridge(2).bridge_id,
            7 => s.input.in_flight = true,
            _ => s.input.uncertain = true,
        }
        assert!(f.model.verified(&s, &[b], None, epoch, f.now).is_none());
        assert!(f.model.pending.is_none());
    }
}

#[test]
fn cancellation_timeout_disconnect_and_shrink_also_stop_a_pending_check() {
    for cause in 0..7 {
        let mut f = Fixture::give_dialog();
        f.press(Char('y'));
        match cause {
            0 => {
                f.press(Esc);
            }
            1 => {
                f.press(Char('n'));
            }
            2 => {
                f.press(Right);
            }
            3 => {
                f.model.offline();
            }
            4 => {
                f.draw(60, 15);
                f.draw(96, 24);
            }
            5 => {
                f.now += Duration::from_secs(10);
            }
            _ => {
                f.event(Event::Resize(71, 18));
            }
        }
        let (s, b) = observing();
        assert!(f.model.verified(&s, &[b], None, 0, f.now).is_none());
        assert!(f.model.pending.is_none());
        assert_eq!(f.press(Char('y')), Effect::Ignore);
    }
    let mut f = Fixture::give_dialog();
    f.now += Duration::from_secs(10);
    f.press(Char('y'));
    assert!(f.draw(72, 18).contains("Confirmation expired"));
}

#[test]
fn handoff_requires_a_controller_a_grant_and_an_idle_running_session() {
    let mut f = Fixture::new(Scope::All);
    for case in 0..6 {
        let (mut s, mut b) = observing();
        match case {
            0 => s.writer = None,
            1 => s.input.in_flight = true,
            2 => s.input.uncertain = true,
            3 => s.state = "exited".into(),
            4 => (s, b) = shared(),
            _ => {
                s.shared = false;
                b.grants.clear();
            }
        }
        f.refresh(vec![s], vec![b]);
        f.press(Char('g'));
        assert!(f.model.pending.is_none());
    }
    let (s, b) = observing();
    f.refresh(vec![s], vec![b]);
    f.press(Char('s'));
    assert!(f.model.pending.is_none());
    f.press(Char('g'));
    f.draw(72, 18);
    f.now += Duration::from_millis(1);
    f.press(Char('y'));
    let (s, _) = observing();
    assert!(f.model.verified(&s, &[], None, 0, f.now).is_none());
}

#[test]
fn takeover_interrupts_checks_and_never_reports_success_from_a_keypress() {
    let mut f = Fixture::give_dialog();
    f.press(Char('y'));
    let id = session(1).session_id;
    assert_eq!(f.press(Char('t')), Effect::Take(id.clone()));
    assert!(f.model.pending.is_none());
    f.model.begin(Action::Take(id.clone()));
    assert_eq!(f.press(Char('t')), Effect::Ignore);
    f.model.completed(Outcome::Accepted);
    assert!(!f.draw(72, 18).contains("Human control confirmed"));
    let (s, b) = shared();
    f.refresh(vec![s], vec![b, bridge(2)]);
    assert!(f.draw(72, 18).contains("Bridge still holds input"));
    f.press(Right);
    f.draw(60, 15);
    assert_eq!(f.press(Char('t')), Effect::Take(id));
}

#[test]
fn only_a_confirmed_observed_handoff_closes_the_pinned_manager() {
    for (outcome, leased, close) in [
        (Outcome::Accepted, true, true),
        (Outcome::Accepted, false, false),
        (Outcome::Unknown, true, false),
        (Outcome::Rejected, true, false),
    ] {
        let mut f = Fixture::give_dialog();
        f.model.scope = Scope::Attached {
            session_id: session(1).session_id,
        };
        f.press(Char('y'));
        let (s, b) = observing();
        let action = f.model.verified(&s, &[b], None, 0, f.now).unwrap();
        f.model.begin(action);
        f.model.completed(outcome);
        assert!(!f.model.return_to_session);
        let (s, b) = if leased { shared() } else { observing() };
        f.refresh(vec![s], vec![b]);
        assert_eq!(f.model.return_to_session, close);
    }
}

fn port_status(state: termshare_serial_protocol::State) -> crate::ipc::wire::SerialStatus {
    let s = session(1);
    let target = "/dev/ttyUSB0".to_owned();
    crate::ipc::wire::SerialStatus {
        session_id: s.session_id,
        pid: s.pid,
        name: s.name,
        session_state: s.state,
        managed_serial: true,
        controller_attached: true,
        identity: Some(termshare_serial_protocol::Identity {
            endpoint: target.clone(),
            usb: None,
        }),
        target,
        settings: Default::default(),
        state,
        revision: 42,
        stream_start: "0".into(),
        changed: false,
        uncertain_write: false,
        last_error: None,
        control: None,
    }
}

impl Fixture {
    fn port(&mut self, p: crate::ipc::wire::SerialStatus) {
        self.model.ports.insert(p.session_id.clone(), p);
    }
}

#[test]
fn port_dialog_requires_confirmed_managed_state_and_a_fresh_revision() {
    use termshare_serial_protocol::State::*;
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1)], vec![]);
    f.press(Char('p'));
    assert!(f.draw(72, 18).contains("unsupported"));
    assert!(!f.model.port_dialog);
    f.port(port_status(Closed));
    let screen = f.draw(72, 18);
    let selected = row(&screen, "board-1");
    assert!(selected.contains("running") && selected.contains("closed"));
    f.press(Char('p'));
    f.press(Char('c'));
    assert!(f.model.pending.is_none());
    f.press(Char('o'));
    for (w, h) in [(120, 36), (96, 24), (80, 24), (72, 18)] {
        let screen = f.draw(w, h);
        for text in [
            "Open port",
            &session(1).session_id,
            "115200 baud",
            "/dev/ttyUSB0",
            "revision 42",
            "reset the board",
            "y confirm",
        ] {
            assert!(screen.contains(text), "{screen}");
        }
    }
    f.press(Char('y'));
    assert!(f.model.pending.as_ref().unwrap().check_id.is_none());
    f.now += Duration::from_millis(1);
    f.press(Char('y'));
    let mut changed = port_status(Closed);
    changed.revision += 2;
    assert!(
        f.model
            .verified(&session(1), &[], Some(&changed), 0, f.now)
            .is_none()
    );
    assert!(f.model.pending.is_none());
    f.press(Char('o'));
    f.draw(72, 18);
    f.event(Event::Resize(60, 15));
    assert!(f.model.pending.is_none());
    f.draw(72, 18);
    f.press(Char('o'));
    f.model.offline();
    f.press(Char('o'));
    let stale = f.draw(72, 18);
    assert!(stale.contains("STALE") && !stale.contains("Open port"));
    assert!(f.model.pending.is_none());
}

#[test]
fn port_changes_require_complete_targets_and_idle_input() {
    use termshare_serial_protocol::State::*;
    let mut f = Fixture::new(Scope::All);
    f.refresh(vec![session(1)], vec![]);
    f.port(port_status(Open));
    f.press(Char('p'));
    for state in [Opening, Closing, Unknown] {
        f.port(port_status(state));
        f.press(Char('c'));
        f.press(Char('o'));
        assert!(f.model.pending.is_none());
    }
    for case in 0..4 {
        let mut port = port_status(Open);
        let mut s = session(1);
        match case {
            0 => s.input.in_flight = true,
            1 => {
                s.input.uncertain = true;
                port.uncertain_write = true;
            }
            2 => port.target = "x".repeat(223),
            _ => port.managed_serial = false,
        }
        f.port(port);
        f.refresh(vec![s], vec![]);
        f.press(Char('c'));
        assert!(f.model.pending.is_none());
    }
    let mut port = port_status(Disconnected);
    port.target = format!("{}\x1b[2J\nEND", "a".repeat(180));
    f.port(port);
    f.refresh(vec![session(1)], vec![]);
    f.press(Char('o'));
    let screen = f.draw(72, 18);
    assert!(
        !screen.contains('\x1b') && screen.contains("END") && screen.contains("y confirm"),
        "{screen}"
    );
}

#[test]
fn hardware_permission_is_independent_and_replacement_or_expiry_invalidates_revoke() {
    use termshare_serial_protocol::State::Closed;
    let mut f = Fixture::new(Scope::All);
    let (s, b) = observing();
    f.refresh(vec![s], vec![b, bridge(2)]);
    let mut port = port_status(Closed);
    port.controller_attached = false;
    f.port(port);
    f.press(Char('g'));
    assert!(f.model.pending.is_none());
    f.press(Char('p'));
    f.press(Char('g'));
    assert!(f.model.pending.is_none());
    f.port(port_status(Closed));
    for seconds in [120, 300, 15, 30, 60] {
        f.press(Char(']'));
        assert_eq!(f.model.port_seconds(), seconds);
        assert_eq!(f.model.duration(), 60);
    }
    f.press(Char('g'));
    let popup = f.draw(72, 18);
    assert!(
        popup.contains("Grant hardware control for 60s") && popup.contains(&bridge(1).bridge_id)
    );
    f.press(Right);
    f.press(Char('g'));
    assert!(f.model.pending.is_none());
    f.press(Left);
    let holder = |id: &str| {
        let mut p = port_status(Closed);
        p.control = Some(crate::ipc::wire::SerialGrant {
            bridge_id: bridge(1).bridge_id,
            control_id: id.into(),
            remaining_ms: 1500,
        });
        p
    };
    f.port(holder("secret-id"));
    assert_eq!(
        f.model.next_countdown(f.now),
        Some(f.now + Duration::from_millis(500))
    );
    let screen = f.draw(72, 18);
    assert!(screen.contains("2s left") && !screen.contains("secret-id"));
    f.press(Char('r'));
    f.draw(72, 18);
    f.now += Duration::from_millis(10);
    f.press(Char('y'));
    let (s, b) = observing();
    assert!(
        f.model
            .verified(&s, &[b], Some(&holder("replacement")), 0, f.now)
            .is_none()
    );
    f.press(Char('r'));
    f.draw(72, 18);
    f.now += Duration::from_secs(2);
    f.press(Char('y'));
    assert!(f.model.pending.is_none());
    assert!(f.draw(72, 18).contains("Updating access"));
}
