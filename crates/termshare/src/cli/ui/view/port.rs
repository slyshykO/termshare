//! A port dialog never renders a control ID or raw device metadata.
use super::*;
use crate::cli::ui::port::{DEVICE_ROWS, DEVICE_WIDTH, PortAction, device_text};
use termshare_serial_protocol::State;

pub(super) fn state(port: State) -> &'static str {
    match port {
        State::Closed => "closed",
        State::Open => "open",
        State::Closing => "closing",
        State::Opening => "opening",
        State::Disconnected => "disconnected",
        State::Unknown => "unknown",
    }
}

fn device(lines: &mut Vec<Line<'static>>, target: &str) {
    let text = device_text(target);
    if text.len() > DEVICE_WIDTH * DEVICE_ROWS {
        lines.push(
            "  Device   Path too long to confirm. Use the serial CLI."
                .yellow()
                .into(),
        );
        return;
    }
    for (index, chunk) in text.as_bytes().chunks(DEVICE_WIDTH).enumerate() {
        let label = if index == 0 {
            "  Device   "
        } else {
            "           "
        };
        lines.push(Line::from(vec![
            label.bold(),
            String::from_utf8(chunk.to_vec())
                .expect("escaped ASCII")
                .into(),
        ]));
    }
}

fn popup(frame: &mut Frame, title: &str, lines: Vec<Line<'static>>, color: Color) {
    let area = frame
        .area()
        .centered(Length(70), Length(lines.len() as u16 + 2));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(format!(" {title} ").bold())
                .border_style(color),
        ),
        area,
    );
}

pub(super) fn dialog(frame: &mut Frame, model: &Model, now: Instant) {
    let (Some(s), Some(p)) = (model.selected_session(), model.selected_port()) else {
        return;
    };
    let bridge = model.bridge_index().map(|i| &model.bridges[i]);
    let mut lines = vec![
        Line::from(format!(
            "  Session  {}  {}",
            clean(&s.session_id),
            clean(&s.state)
        )),
        Line::from(format!(
            "  Port     {}   {} baud   revision {}",
            state(p.state),
            p.settings.baud,
            p.revision
        ))
        .bold(),
    ];
    device(&mut lines, &p.target);
    let hardware = match &p.control {
        Some(c) => format!(
            "{}  {}s left",
            clean(&c.bridge_id),
            model.seconds_left(Duration::from_millis(c.remaining_ms), now)
        ),
        None => "Owner only".into(),
    };
    lines.push(Line::from(format!("  Control  {hardware}")).cyan());
    let selected = bridge.map_or_else(
        || "None".into(),
        |b| {
            let access = if p
                .control
                .as_ref()
                .is_some_and(|c| c.bridge_id == b.bridge_id)
            {
                "Control"
            } else if grant(b, s).is_some() {
                "Read-only"
            } else {
                "No access"
            };
            format!("{}  {access}", clean(&b.bridge_id))
        },
    );
    lines.push(Line::from(format!("  Bridge   {selected}")));
    if let Some(code) = p.last_error {
        lines.push(Line::from(format!("  Last port error   {code:?}")).yellow());
    }
    lines.push(Line::raw(""));
    let locked = if model.connection != Connection::Online {
        Some("Daemon offline · STALE")
    } else if model.busy.is_some() {
        Some("Waiting for daemon confirmation.")
    } else if model.updating(s, now) {
        Some("Updating access. Waiting for daemon confirmation.")
    } else {
        None
    };
    if let Some(reason) = locked {
        lines.push(Line::from(reason).centered().yellow().bold());
    } else {
        let (op, label) = if p.state == State::Open {
            (PortAction::Close, "c  Close port")
        } else {
            (PortAction::Open, "o  Open port")
        };
        lines.push(
            match op.check(s, p, bridge) {
                Ok(()) => Line::from(label).bold(),
                Err(reason) => Line::from(reason).yellow(),
            }
            .centered(),
        );
        let grant = PortAction::Grant(model.port_seconds());
        lines.push(
            if PortAction::Revoke.check(s, p, bridge).is_ok() {
                Line::from("r  Revoke hardware control").bold()
            } else if let Err(reason) = grant.check(s, p, bridge) {
                Line::from(reason).dark_gray()
            } else {
                Line::from(format!(
                    "g  Grant hardware control   [ ] {}s",
                    model.port_seconds()
                ))
                .bold()
            }
            .centered(),
        );
    }
    lines.push(
        Line::from("Opening or closing may reset the board (DTR/RTS).")
            .yellow()
            .centered(),
    );
    if let Some(message) = model.notice {
        lines.push(Line::from(message).yellow().centered());
    }
    lines.push(Line::from("←→ bridge    t take    Esc back    q close manager").centered());
    popup(frame, "Serial port", lines, Color::Cyan);
}

pub(super) fn confirm(frame: &mut Frame, pending: &Pending, action: PortAction, now: Instant) {
    let target = &pending.target;
    let port = target.port.as_ref().expect("verified device");
    let (title, consequence) = match action {
        PortAction::Open => (
            "Open port".into(),
            "Reacquire the device and start a fresh screen.",
        ),
        PortAction::Close => (
            "Close port".into(),
            "Release the port and end the keyboard turn. Output may be lost.",
        ),
        PortAction::Grant(seconds) => (
            format!("Grant hardware control for {seconds}s"),
            "Allow port open and close. Keyboard permissions stay separate.",
        ),
        PortAction::Revoke => (
            "Revoke hardware control".into(),
            "Reading and keyboard permissions stay unchanged.",
        ),
    };
    let mut lines = vec![
        Line::from(format!("  Session  {}", clean(&target.session_id))),
        Line::from(format!(
            "  Port     {} baud   revision {}",
            port.baud, port.revision
        )),
    ];
    device(&mut lines, &port.device);
    if let Some(b) = &target.bridge {
        lines.push(Line::from(format!("  Bridge   {}", clean(&b.id))));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(consequence).centered());
    if action != PortAction::Revoke {
        lines.push(
            Line::from("DTR/RTS changes may reset the board.")
                .centered()
                .yellow(),
        );
    }
    lines.push(Line::raw(""));
    let left = pending
        .deadline
        .saturating_duration_since(now)
        .as_millis()
        .div_ceil(1000);
    let prompt = if pending.check_id.is_some() {
        "Checking target…"
    } else {
        "y confirm"
    };
    lines.push(
        Line::from(format!("{prompt}   n cancel   t take now   {left}s left"))
            .centered()
            .bold(),
    );
    popup(frame, &title, lines, Color::Yellow);
}
