//! Render only owner metadata. The PTY screen belongs to the attachment.
use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::{
        Constraint::{Fill, Length},
        Layout, Rect,
    },
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, HighlightSpacing, Paragraph, Row, Table, TableState},
};

mod port;
use super::super::lease_countdown;
use super::access::{Intent, Pending};
use super::model::{Connection, Model, Scope, grant};

#[derive(Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Sessions,
    Bridges,
}

#[derive(Default)]
pub struct ViewState {
    pub focus: Focus,
    pub small: bool,
    sessions: TableState,
    bridges: TableState,
}

// Keep control sequences and directional overrides out of every metadata field.
fn clean(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                ch
            }
        })
        .collect()
}

fn short(id: &str) -> String {
    clean(id).chars().take(8).collect()
}

fn panel(title: &str, active: bool, index: Option<usize>, count: usize) -> Block<'static> {
    let accent = if active { Color::Cyan } else { Color::Gray };
    let marker = if active { "> " } else { "" };
    let position = index.map_or_else(|| count.to_string(), |i| format!("{}/{count}", i + 1));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if active { Color::Cyan } else { Color::DarkGray })
        .title(format!(" {marker}{title}  {position} ").fg(accent).bold())
}

fn table(
    rows: Vec<Row<'static>>,
    header: Vec<&'static str>,
    widths: Vec<ratatui::layout::Constraint>,
) -> Table<'static> {
    Table::new(rows, widths)
        .header(Row::new(header).style(Style::new().bold()))
        .row_highlight_style(Style::new().cyan().bold())
        .highlight_symbol("› ")
        .highlight_spacing(HighlightSpacing::Always)
}

fn sessions(model: &Model, compact: bool, now: Instant) -> Table<'static> {
    let mut header = vec!["Alias", "Type", "State", "Writer", "Left"];
    let mut widths = vec![Fill(1), Length(6), Length(8), Length(10), Length(7)];
    let show_port = model.sessions.iter().any(|s| s.serial);
    if show_port {
        header.push("Port");
        widths.push(Length(12));
    }
    if !compact {
        header.push("Viewers");
        widths.push(Length(7));
    }
    let rows = model
        .sessions
        .iter()
        .map(|s| {
            let left = s.input.holder.as_ref().map_or_else(
                || "-".into(),
                |_| {
                    let secs = model.seconds_left(Duration::from_secs(s.input.remaining_secs), now);
                    lease_countdown(secs)
                },
            );
            let mut cells = vec![
                clean(&s.name),
                if s.serial { "Serial" } else { "PTY" }.into(),
                clean(&s.state),
                s.writer.as_deref().map_or_else(|| "none".into(), short),
                left,
            ];
            if show_port {
                cells.push(
                    match model.ports.get(&s.session_id) {
                        Some(p) => port::state(p.state),
                        None if s.serial => "unsupported",
                        None => "-",
                    }
                    .into(),
                );
            }
            if !compact {
                cells.push(s.viewers.to_string());
            }
            Row::new(cells)
        })
        .collect();
    table(rows, header, widths)
}

fn bridges(model: &Model, updating: bool, now: Instant) -> Table<'static> {
    let session = model.selected_session();
    let port = model.selected_port();
    let rows = model
        .bridges
        .iter()
        .map(|b| {
            let grant = session.and_then(|s| grant(b, s));
            let lease = grant.and_then(|g| g.remaining_ms);
            let access = if session.is_none() {
                "-"
            } else if updating
                && (grant.is_some()
                    || session.is_some_and(|s| s.input.holder.as_ref() == Some(&b.bridge_id)))
            {
                "Updating"
            } else if lease.is_some() {
                "Input"
            } else if grant.is_some() {
                "Observe"
            } else {
                "None"
            };
            let flag = |enabled| if enabled { "yes" } else { "no" };
            let mut cells = vec![
                clean(&b.label),
                short(&b.bridge_id),
                access.into(),
                grant.map_or("-", |g| flag(g.history)).into(),
                grant.map_or("-", |g| flag(g.screen)).into(),
                lease.map_or_else(
                    || "-".into(),
                    |ms| lease_countdown(model.seconds_left(Duration::from_millis(ms), now)),
                ),
            ];
            if let Some(port) = port {
                let hardware = if updating {
                    "Updating".into()
                } else if let Some(turn) =
                    port.control.as_ref().filter(|c| c.bridge_id == b.bridge_id)
                {
                    format!(
                        "{}s",
                        model.seconds_left(Duration::from_millis(turn.remaining_ms), now)
                    )
                } else if grant.is_some() {
                    "Read-only".into()
                } else {
                    "-".into()
                };
                cells.push(hardware);
            }
            Row::new(cells)
        })
        .collect();
    let mut header = vec!["Label", "Bridge ID", "Access", "History", "Screen", "Left"];
    let mut widths = vec![
        Fill(1),
        Length(9),
        Length(9),
        Length(7),
        Length(6),
        Length(7),
    ];
    if port.is_some() {
        header.push("Hardware");
        widths.push(Length(9));
    }
    table(rows, header, widths)
}

fn status(model: &Model, updating: bool) -> Span<'static> {
    let session = model.selected_session();
    if session.is_some_and(|s| s.input.uncertain) {
        return "Uncertain write. Inspect the device first. t acknowledges the write."
            .yellow()
            .bold();
    }
    if session.is_some_and(|s| s.input.in_flight) {
        return "Write in flight. Dispatched input may still reach the device.".yellow();
    }
    if let Some(message) = model.notice {
        return message.yellow().bold();
    }
    if model.connection == Connection::Offline {
        return "Cannot reach daemon. Check termshare daemon status.".yellow();
    }
    if updating {
        return "Updating access. Waiting for daemon confirmation.".yellow();
    }
    if session.is_none() && !model.sessions.is_empty() {
        return "Session disappeared. Use Up/Down to select a session.".yellow();
    }
    if model.bridge_index().is_none() && !model.bridges.is_empty() {
        return "Bridge disconnected. Use Left/Right to select a bridge.".yellow();
    }
    if model.bridges.is_empty() || session.is_none() {
        return Span::default();
    }
    "Check the full bridge ID from list_sessions. Labels can repeat.".into()
}

fn details(model: &Model, updating: bool) -> Paragraph<'static> {
    let session = model.selected_session().map_or_else(
        || "-".into(),
        |s| format!("{}   PID {}", clean(&s.session_id), s.pid),
    );
    let bridge = model
        .bridge_index()
        .map_or_else(|| "-".into(), |i| clean(&model.bridges[i].bridge_id));
    Paragraph::new(vec![
        Line::from(vec![" Session  ".bold(), session.into()]),
        Line::from(vec![" Bridge   ".bold(), bridge.into()]),
        Line::from(vec![" ".into(), status(model, updating)]),
    ])
}

fn help(frame: &mut Frame, pinned: bool) {
    let area = frame.area().centered(Length(68), Length(18));
    let lines = vec![
        Line::raw(""),
        if pinned {
            "  Session pinned to this attachment"
        } else {
            "  Up / Down       Select a session"
        }
        .into(),
        "  Left / Right    Select a live MCP bridge".into(),
        "  s               Share future output only".into(),
        "  [ / ]           Cycle turn duration from 15s to 3h".into(),
        if pinned {
            "  g               Give at a clean prompt and return to session"
        } else {
            "  g               Give input at a clean prompt"
        }
        .into(),
        "  t               Take input now and reclaim hardware control".into(),
        "  r               Revoke all access for this bridge".into(),
        "  p               Manage a serial port and hardware grants".into(),
        "  y / n           Confirm or cancel within 10 seconds".into(),
        "  ? / Esc         Dismiss help".into(),
        "  q               Close the manager".into(),
        Line::raw(""),
        "  Compare the full bridge ID with list_sessions.".into(),
        "  Observe allows reading. Input also allows typing.".into(),
        "  A zero timer awaits confirmation from the daemon.".into(),
    ];
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(" Manager help ")
                .border_style(Color::Cyan),
        ),
        area,
    );
}

// Divide the data rows evenly, handing spare space to the longer table.
fn session_height(rows: u16, sessions: usize, bridges: usize) -> u16 {
    let available = rows - 6; // Two pairs of borders and two column headers.
    let demand = |n: usize| n.clamp(1, available as usize) as u16;
    let upper = demand(sessions);
    let lower = demand(bridges);
    let half = available / 2;
    3 + if upper <= half && lower > half {
        upper.max(available.saturating_sub(lower))
    } else if lower <= half && upper > half {
        upper.min(available - lower)
    } else {
        half
    }
}

pub fn too_small(width: u16, height: u16) -> bool {
    width < 72 || height < 18
}

fn preset_label(seconds: u16) -> String {
    if seconds.is_multiple_of(3600) {
        format!("{}h", seconds / 3600)
    } else if seconds > 60 && seconds.is_multiple_of(60) {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

fn confirmation(frame: &mut Frame, pending: &Pending, now: Instant) {
    let target = &pending.target;
    let (title, warning, consequence) = match pending.intent {
        Intent::Share => (
            "Share future output".to_owned(),
            "New output can include echoed input and secrets.",
            "No prior history, screen access or keyboard control.",
        ),
        Intent::Give(seconds) => (
            format!("Give input for {}", preset_label(seconds)),
            "The bridge can run arbitrary commands for the full turn.",
            "Confirm only after checking the device is at a clean prompt.",
        ),
        Intent::Revoke => (
            "Revoke access".to_owned(),
            "This bridge loses read, keyboard and hardware access.",
            "Revoking cannot undo input already sent to the device.",
        ),
        Intent::Port(action) => return port::confirm(frame, pending, action, now),
    };
    let bridge = target.bridge.as_ref().expect("verified bridge");
    let left = pending
        .deadline
        .saturating_duration_since(now)
        .as_millis()
        .div_ceil(1000);
    let keys = if pending.check_id.is_some() {
        format!("Checking target…   n cancel   t take now   {left}s left")
    } else {
        format!("y confirm   n cancel   t take now   {left}s left")
    };
    let area = frame.area().centered(Length(70), Length(13));
    let lines = vec![
        Line::raw(""),
        Line::from(vec!["  Session  ".bold(), clean(&target.alias).into()]),
        Line::from(format!("           {}", clean(&target.session_id))),
        Line::from(vec!["  Bridge   ".bold(), clean(&bridge.label).into()]),
        Line::from(format!("           {}", clean(&bridge.id))),
        Line::raw(""),
        Line::from(warning).centered(),
        Line::from(consequence).centered().yellow(),
        Line::raw(""),
        Line::from(keys).centered().bold(),
    ];
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(format!(" {title} ").bold())
                .border_style(Color::Yellow),
        ),
        area,
    );
}

pub fn render(frame: &mut Frame, model: &Model, view: &mut ViewState, now: Instant) {
    let area = frame.area();
    view.small = too_small(area.width, area.height);
    if view.small {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw("Resize to at least 72x18"),
                Line::raw("q / Esc close"),
                Line::raw(model.selected_session().map_or_else(String::new, |s| {
                    format!("t take input for {}", clean(&s.session_id))
                })),
                Line::from(status(model, false)),
            ]),
            area,
        );
        return;
    }

    let pinned = matches!(model.scope, Scope::Attached { .. });
    let compact = area.width < 96 || area.height < 24;
    let upper = session_height(area.height - 5, model.sessions.len(), model.bridges.len());
    let [header, top, bottom, info, footer] =
        Layout::vertical([Length(1), Length(upper), Fill(1), Length(3), Length(1)]).areas(area);
    let mode = if pinned { "Attached" } else { "Standalone" };
    let connection = match model.connection {
        Connection::Loading => "Daemon connecting ".yellow(),
        Connection::Online => "Daemon online ".green(),
        Connection::Offline => "Daemon offline · STALE ".yellow().bold(),
    };
    frame.render_widget(
        Line::from(vec![
            " Termshare  ".cyan().bold(),
            mode.into(),
            "  /  Session manager".into(),
        ]),
        header,
    );
    frame.render_widget(Line::from(connection).right_aligned(), header);

    let session = model.session_index();
    let bridge = model.bridge_index();
    view.sessions.select(session);
    view.bridges.select(bridge);
    let focus = !pinned && view.focus == Focus::Sessions;
    let top_panel = panel(
        if pinned { "Pinned session" } else { "Sessions" },
        focus,
        session,
        model.sessions.len(),
    );
    let bottom_panel = panel("MCP bridges", !focus, bridge, model.bridges.len());
    let updating = model
        .selected_session()
        .is_some_and(|s| model.updating(s, now));
    if model.sessions.is_empty() {
        let message = match model.connection {
            Connection::Loading => "Connecting to the daemon...",
            Connection::Offline => "Start the daemon with termshare daemon start.",
            Connection::Online if pinned => "The attached session is unavailable.",
            Connection::Online => {
                "No sessions. Start one with termshare run --name NAME -- PROGRAM."
            }
        };
        empty(frame, top, top_panel, message);
    } else {
        frame.render_stateful_widget(
            sessions(model, compact, now).block(top_panel),
            top,
            &mut view.sessions,
        );
    }
    if model.bridges.is_empty() {
        let message = if model.connection == Connection::Online {
            "No live bridges. Ask the MCP client to call list_sessions."
        } else {
            "Waiting for bridge data."
        };
        empty(frame, bottom, bottom_panel, message);
    } else {
        frame.render_stateful_widget(
            bridges(model, updating, now).block(bottom_panel),
            bottom,
            &mut view.bridges,
        );
    }
    frame.render_widget(details(model, updating), info);
    frame.render_widget(
        Line::from(vec![
            if pinned { " ←→  " } else { "↑↓←→ " }.into(),
            "s share ".into(),
            format!("g give [ ] {} ", preset_label(model.duration())).cyan(),
            "t take r revoke ".into(),
            "p port ? help q / Esc close".bold(),
        ]),
        footer,
    );
    if let Some(p) = &model.pending {
        confirmation(frame, p, now);
    } else if model.port_dialog {
        port::dialog(frame, model, now);
    } else if model.help {
        help(frame, pinned);
    }
}

fn empty(frame: &mut Frame, area: Rect, block: Block, message: &'static str) {
    let line = block.inner(area).centered_vertically(Length(1));
    frame.render_widget(block, area);
    frame.render_widget(Line::raw(message).centered(), line);
}
