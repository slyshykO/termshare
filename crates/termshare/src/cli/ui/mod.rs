//! Local manager input. The outer console remains the only event reader.
mod model;
mod view;

#[cfg(test)]
mod tests;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use model::{Model, Scope};
use view::{Focus, ViewState};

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
