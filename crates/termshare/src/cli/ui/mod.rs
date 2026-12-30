//! Local manager input. The outer console remains the only event reader.
mod model;
mod owner;
mod view;

#[cfg(test)]
mod tests;

use std::{
    io::{self, IsTerminal},
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Terminal,
    backend::{Backend, CrosstermBackend},
};
use tokio::time::sleep_until;

use super::console::{self, Console};
use model::{Connection, Model, Scope};
use view::{Focus, ViewState};

pub(super) async fn run() -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "ui needs an interactive terminal"
    );
    let interrupt = console::interrupt()?;
    let mut console = Console::enter()?;
    tokio::select! {
        _ = interrupt => Ok(()),
        result = show(&mut console, Scope::All) => result,
    }
}

async fn show(console: &mut Console, scope: Scope) -> Result<()> {
    // Terminal::clear queries the cursor, competing with Console.events.
    // Clear the physical display before creating the fresh frame buffers.
    let mut backend = CrosstermBackend::new(io::stdout());
    backend.clear()?;
    let mut terminal = Terminal::new(backend)?;
    let mut reader = owner::Reader::new();
    let mut model = Model::new(scope, Instant::now());
    let mut view = ViewState::default();
    let mut redraw = true;
    let mut countdown = None;
    loop {
        if redraw {
            let now = Instant::now();
            terminal.draw(|frame| view::render(frame, &model, &mut view, now))?;
            countdown = model.next_countdown(now);
        }
        redraw = tokio::select! {
            event = console.events.recv() => {
                let (_, event) = event.context("terminal input stopped")?;
                match update(&mut model, &mut view, &event?) {
                    Effect::Close => return Ok(()),
                    Effect::Ignore => false,
                    Effect::Redraw => true,
                }
            }
            result = reader.next(&model.scope) => {
                match result? {
                    Some(snapshot) => model.refresh(snapshot.sessions, snapshot.bridges, snapshot.observed),
                    None => model.connection = Connection::Offline,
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
}

fn update(model: &mut Model, view: &mut ViewState, event: &Event) -> Effect {
    use KeyCode::*;
    let Event::Key(key) = event else {
        return if matches!(event, Event::Resize(..)) {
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

    match key.code {
        Char('q') => return Effect::Close,
        Esc if view.small || !model.help => return Effect::Close,
        _ if view.small => return Effect::Ignore,
        Esc | Char('?') => model.help = !model.help,
        _ if model.help => return Effect::Ignore,
        Up | Down if matches!(model.scope, Scope::All) => {
            view.focus = Focus::Sessions;
            model.step_session(key.code == Down);
        }
        Left | Right => {
            view.focus = Focus::Bridges;
            model.step_bridge(key.code == Right);
        }
        Char('[' | ']') => model.cycle_duration(key.code == Char(']')),
        _ => return Effect::Ignore,
    }
    Effect::Redraw
}
