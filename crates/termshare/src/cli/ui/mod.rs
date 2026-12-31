//! Local manager input. The outer console remains the only event reader.
mod access;
mod model;
mod owner;
mod port;
mod view;

#[cfg(test)]
mod tests;

use std::{
    io::{self, IsTerminal},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::{StreamExt, stream::FuturesUnordered};
use ratatui::{Terminal, backend::CrosstermBackend};
use tokio::{
    sync::{mpsc, oneshot},
    time::sleep_until,
};

use super::console::{self, Console};
use crate::ipc::wire::InputStatus;
use access::{Action, Intent, Outcome};
use model::{Model, Scope};
use port::PortAction;
use view::{Focus, ViewState};

// The attachment owns its stream and validates the takeover reply.
pub(super) type TakeRequest = oneshot::Sender<Option<InputStatus>>;

pub(super) async fn run() -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "ui needs an interactive terminal"
    );
    let interrupt = console::interrupt()?;
    let mut console = Console::enter()?;
    tokio::select! {
        _ = interrupt => Ok(()),
        result = show(&mut console, Scope::All, None) => result,
    }
}

pub(super) async fn attached(
    console: &mut Console,
    session_id: String,
    take: mpsc::Sender<TakeRequest>,
) -> Result<()> {
    show(console, Scope::Attached { session_id }, Some(take)).await
}

async fn show(
    console: &mut Console,
    scope: Scope,
    take: Option<mpsc::Sender<TakeRequest>>,
) -> Result<()> {
    // Terminal::clear queries the cursor, competing with Console.events.
    // Clear the physical display before creating the fresh frame buffers.
    Console::reset_display()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut reader = owner::Reader::new();
    let mut model = Model::new(scope, Instant::now());
    let mut view = ViewState::default();
    // At most one verified operation and one independent takeover can
    // overlap. Neither waits for a slow background refresh.
    let mut writes = FuturesUnordered::new();
    let mut prior = None;
    let mut redraw = true;
    let mut countdown = None;
    loop {
        if redraw {
            let now = Instant::now();
            model.validate(now);
            terminal.draw(|frame| view::render(frame, &model, &mut view, now))?;
            model.after_draw(view.small, Instant::now());
            countdown = model.next_countdown(now);
            if let Some(p) = &model.pending {
                let tick = p.deadline.min(now + Duration::from_secs(1));
                countdown = Some(countdown.map_or(tick, |at| at.min(tick)));
            }
        }
        let check = model.pending.as_ref().filter(|p| p.check_id.is_some());
        redraw = tokio::select! {
            biased;
            Some(outcome) = writes.next(), if !writes.is_empty() => {
                if writes.is_empty() {
                    // A takeover racing an already dispatched grant must
                    // reconcile both replies before inspecting the holder.
                    let result = match (prior.take(), outcome) {
                        (None, result) => result,
                        (Some(Outcome::Accepted), Outcome::Accepted) => Outcome::Accepted,
                        (Some(Outcome::UnresolvedWrite), _) | (_, Outcome::UnresolvedWrite) => Outcome::UnresolvedWrite,
                        _ => Outcome::Unknown,
                    };
                    model.completed(result);
                    reader.restart();
                } else {
                    prior = Some(outcome);
                }
                true
            }
            event = console.events.recv() => {
                let (captured, event) = event.context("terminal input stopped")?;
                match update(&mut model, &mut view, &event?, captured, Instant::now()) {
                    Effect::Close => return Ok(()),
                    Effect::Ignore => false,
                    Effect::Redraw => true,
                    Effect::Take(id) => {
                        let action = Action::Take(id);
                        reader.restart();
                        writes.push(owner::submit(None, action.clone(), take.as_ref()));
                        model.begin(action);
                        true
                    }
                }
            }
            result = reader.next(&model.scope, check), if writes.is_empty() => {
                match result? {
                    Some(snapshot) if snapshot.check.is_some() => {
                        // An earlier dialog may have been cancelled during the read.
                        if check.is_some_and(|p| p.check_id == snapshot.check) {
                            let size = terminal.size()?;
                            if view::too_small(size.width, size.height) {
                                model.cancel("Terminal too small. No change sent.");
                            } else if let [session] = snapshot.sessions.as_slice() {
                                let action = model.verified(
                                    session, &snapshot.bridges, snapshot.ports.get(&session.session_id), reader.epoch(), Instant::now()
                                );
                                if let Some(action) = action {
                                    writes.push(owner::submit(reader.take_client(), action.clone(), None));
                                    model.begin(action);
                                }
                            } else {
                                model.cancel("Session unavailable. No change sent.");
                            }
                        }
                        if writes.is_empty() { reader.refresh_now(); }
                    }
                    Some(snapshot) => {
                        model.epoch = reader.epoch();
                        model.ports = snapshot.ports;
                        model.refresh(snapshot.sessions, snapshot.bridges, snapshot.observed);
                        if model.return_to_session {
                            return Ok(());
                        }
                    }
                    None => model.offline(),
                }
                true
            }
            _ = sleep_until(countdown.unwrap_or_else(Instant::now).into()), if countdown.is_some() => true,
        };
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Ignore,
    Redraw,
    Close,
    Take(String),
}

fn update(
    model: &mut Model,
    view: &mut ViewState,
    event: &Event,
    captured: Instant,
    now: Instant,
) -> Effect {
    use KeyCode::*;
    let Event::Key(key) = event else {
        return if let Event::Resize(w, h) = event {
            if view::too_small(*w, *h) {
                model.cancel("Terminal too small. No change sent.");
            }
            Effect::Redraw
        } else {
            Effect::Ignore
        };
    };
    if key.kind == KeyEventKind::Release
        || (key.kind == KeyEventKind::Repeat && !matches!(key.code, Up | Down | Left | Right))
        || !(key.modifiers.is_empty()
            || (key.code == Char('?') && key.modifiers == KeyModifiers::SHIFT))
    {
        return Effect::Ignore;
    }

    let had_dialog = model.pending.is_some();
    model.validate(now);
    if key.code == Char('t') {
        model.help = false;
        model.cancel("Cancelled.");
        if matches!(model.busy, Some(Action::Take(_))) && model.outcome.is_none() {
            return Effect::Ignore;
        }
        // Attached.session_id is authoritative even if the first owner
        // refresh is still pending or the management endpoint is offline.
        if let Scope::Attached { session_id } = &model.scope {
            return Effect::Take(session_id.clone());
        }
        if let Some(s) = model.selected_session() {
            return Effect::Take(s.session_id.clone());
        }
        model.notice = Some("Select a session before taking input.");
        return Effect::Redraw;
    }
    if had_dialog && model.pending.is_none() && key.code != Char('q') {
        return Effect::Redraw;
    }
    if model.pending.is_some() {
        match key.code {
            Char('y') => model.confirm(captured, now),
            Char('n') | Esc => model.cancel("Cancelled. No change sent."),
            Char('q') => return Effect::Close,
            Up | Down | Left | Right => model.cancel("Selection changed. No change sent."),
            _ => return Effect::Ignore,
        }
        if model.pending.is_some() || !matches!(key.code, Up | Down | Left | Right) {
            return Effect::Redraw;
        }
    }
    match key.code {
        Char('q') => return Effect::Close,
        Esc if view.small || (!model.help && !model.port_dialog) => return Effect::Close,
        Esc | Char('p') if model.port_dialog => model.port_dialog = false,
        _ if view.small => return Effect::Ignore,
        _ if model.port_dialog => {
            if model.busy.is_some() {
                return Effect::Ignore;
            }
            match key.code {
                Char('o') => model.propose(Intent::Port(PortAction::Open), now),
                Char('c') => model.propose(Intent::Port(PortAction::Close), now),
                Char('g') => {
                    model.propose(Intent::Port(PortAction::Grant(model.port_seconds())), now)
                }
                Char('r') => model.propose(Intent::Port(PortAction::Revoke), now),
                Left | Right => {
                    model.notice = None;
                    model.step_bridge(key.code == Right);
                }
                Char('[' | ']') => model.cycle_duration(key.code == Char(']')),
                _ => return Effect::Ignore,
            }
        }
        Esc | Char('?') => model.help = !model.help,
        _ if model.help => return Effect::Ignore,
        _ if model.busy.is_some() => return Effect::Ignore,
        Char('p') => {
            if model.selected_port().is_some() {
                model.port_dialog = true;
                model.notice = None;
            } else {
                model.notice = Some("Port controls unsupported for this session or daemon.");
            }
        }
        Char('s') => model.propose(Intent::Share, now),
        Char('g') => model.propose(Intent::Give(model.duration()), now),
        Char('r') => model.propose(Intent::Revoke, now),
        Up | Down if matches!(model.scope, Scope::All) => {
            model.notice = None;
            view.focus = Focus::Sessions;
            model.step_session(key.code == Down);
        }
        Left | Right => {
            model.notice = None;
            view.focus = Focus::Bridges;
            model.step_bridge(key.code == Right);
        }
        Char('[' | ']') => model.cycle_duration(key.code == Char(']')),
        _ => return Effect::Ignore,
    }
    Effect::Redraw
}
