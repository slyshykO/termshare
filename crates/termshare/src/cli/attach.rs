//! Interactive owner client. Prefixes and UI state never enter the shared grid.
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use crossterm::event::{Event, KeyCode};
use tokio::time::{Instant, sleep_until, timeout};

use super::console::{self, Console};
use crate::{
    ipc::{client::Client, wire::*},
    terminal::keys::{Key, MAX_INPUT},
};

enum Wake {
    Server(Incoming),
    Terminal(Event),
    Resize,
    Resync,
}

enum Sent {
    Detach,
    Take,
    Other,
}

pub async fn run(mut client: Client, session: String, view: bool, prefix: char) -> Result<()> {
    let (cols, rows) = console::size()?;
    let attached: Attached = client
        .call(Owner::Attach {
            session_id: session,
            view,
            cols,
            rows,
        })
        .await?;
    let mut local = Local {
        id: attached.attachment_id,
        view,
        prefix,
        pending: false,
        notice: "",
        input: InputStatus::default(),
    };
    let mut stream = client.into_stream();
    let mut frames = Frames::default();
    let mut size = (cols, rows);
    let mut resize = None;
    let mut resync = false;
    let mut outstanding = None;
    let mut sequence = 0u64;
    let mut deadline = Instant::now();
    // Install signal handlers synchronously *before* changing the terminal.
    let interrupt = interrupt()?;
    tokio::pin!(interrupt);
    let mut accept_from = std::time::Instant::now();
    let mut console = Console::enter()?;
    Console::draw("", size, &local.status())?;
    loop {
        // Keep receiving display updates while a single ordered input or
        // resize request is in flight. Never retry a write on disconnect.
        let wake = tokio::select! {
            _ = &mut interrupt => return Ok(()),
            _ = sleep_until(deadline), if outstanding.is_some() => bail!("attachment request timed out"),
            _ = sleep_until(resize.unwrap_or_else(Instant::now)),
                if resize.is_some() && outstanding.is_none() => Wake::Resize,
            _ = std::future::ready(()),
                if resync && resize.is_none() && outstanding.is_none() => Wake::Resync,
            message = receive(&mut stream) => Wake::Server(message?),
            event = console.events.recv(), if outstanding.is_none() && !resync => {
                let (captured,event) = event.context("terminal input stopped")?;
                let event = event?;
                if captured < accept_from && matches!(event, Event::Key(_) | Event::Paste(_)) {
                    continue;
                }
                Wake::Terminal(event)
            },
        };
        let action = match wake {
            Wake::Resize => {
                resize = None;
                resync = false;
                frames = Frames::default();
                Action::Resize {
                    attachment_id: local.id.clone(),
                    cols: size.0,
                    rows: size.1,
                }
            }
            Wake::Resync => {
                resync = false;
                Action::Resync {
                    attachment_id: local.id.clone(),
                }
            }
            Wake::Server(Incoming::Response(reply)) => {
                let (id, kind) = outstanding.take().context("unexpected attachment reply")?;
                ensure!(
                    reply.v == VERSION && reply.id == id,
                    "unexpected attachment reply"
                );
                let response = match reply.result {
                    Outcome::Ok(value) => value,
                    Outcome::Error { code, message } => {
                        if code == "input_blocked" {
                            local.notice = "Input ignored during handoff.";
                            Console::draw("", size, &local.status())?;
                            continue;
                        }
                        bail!("{message}");
                    }
                };
                match kind {
                    Sent::Detach => return Ok(()),
                    Sent::Take => {
                        // Apply the handoff before inviting the user to type,
                        // even if the next display frame hasn't arrived.
                        if local.input.holder.is_some() {
                            accept_from = std::time::Instant::now();
                        }
                        local.input = serde_json::from_value(response)?;
                        local.notice = "Input reclaimed. Check for partially typed input.";
                        Console::draw("", size, &local.status())?;
                    }
                    Sent::Other => (),
                }
                continue;
            }
            Wake::Server(Incoming::Display(event)) => {
                ensure!(
                    event.v == VERSION && event.attachment_id == local.id,
                    "unexpected display event"
                );
                match event.change {
                    Change::Input(status) => {
                        if status.holder != local.input.holder {
                            local.notice = if status.holder.is_none() {
                                // Do not replay typing buffered during an agent turn.
                                accept_from = std::time::Instant::now();
                                local.pending = false;
                                "Input reclaimed. Check for partially typed input."
                            } else {
                                ""
                            };
                        }
                        local.input = status;
                        Console::draw("", size, &local.status())?;
                    }
                    Change::Exit {
                        exit_code,
                        incomplete,
                    } => {
                        drop(console);
                        ensure!(!incomplete, "session ended with incomplete capture");
                        if let Some(code) = exit_code {
                            eprintln!("termshare: child exited with code {code}");
                        }
                        return Ok(());
                    }
                    change if resize.is_none() && !resync => match frames.accept(change, size) {
                        Ok(Some(data)) => Console::draw(&data, size, &local.status())?,
                        Ok(None) => (),
                        Err(_) => {
                            frames = Frames::default();
                            resync = true;
                        }
                    },
                    _ => (),
                }
                continue;
            }
            Wake::Terminal(Event::Resize(w, h)) => {
                let new_size = console::viewport(w, h)?;
                if size != new_size {
                    size = new_size;
                    resize = Some(Instant::now() + Duration::from_millis(40));
                }
                continue;
            }
            Wake::Terminal(event) => {
                let old = (local.pending, local.notice);
                let action = local.event(event);
                if old != (local.pending, local.notice) {
                    Console::draw("", size, &local.status())?;
                }
                let Some(action) = action else { continue };
                action
            }
        };
        sequence += 1;
        let id = sequence.to_string();
        let kind = match action {
            Action::Detach { .. } => Sent::Detach,
            Action::Take { .. } => Sent::Take,
            _ => Sent::Other,
        };
        timeout(
            CALL_TIMEOUT,
            send(
                &mut stream,
                &Request {
                    v: VERSION,
                    id: id.clone(),
                    operation: action,
                },
            ),
        )
        .await??;
        deadline = Instant::now() + CALL_TIMEOUT;
        outstanding = Some((id, kind));
    }
}

#[cfg(unix)]
fn interrupt() -> Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = hup.recv() => (),
            _ = term.recv() => (),
            _ = int.recv() => (),
        }
    })
}

#[cfg(windows)]
fn interrupt() -> Result<impl Future<Output = ()>> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
    let mut brk = ctrl_break()?;
    let mut close = ctrl_close()?;
    let mut int = ctrl_c()?;
    Ok(async move {
        tokio::select! {
            _ = brk.recv() => (),
            _ = close.recv() => (),
            _ = int.recv() => (),
        }
    })
}

struct Local {
    id: String,
    view: bool,
    prefix: char,
    pending: bool,
    notice: &'static str,
    input: InputStatus,
}

impl Local {
    fn status(&self) -> String {
        let role = if let Some(holder) = &self.input.holder {
            format!(
                "AGENT {} {}s",
                holder.chars().take(8).collect::<String>(),
                self.input.remaining_secs
            )
        } else if self.view {
            "VIEW ONLY".into()
        } else {
            "CONTROL".into()
        };
        let prefix = self.prefix;
        if self.pending {
            format!(" {role} | Ctrl+{prefix} ...  d detach  t take  ? help  Esc cancel")
        } else if self.input.uncertain {
            format!(" {role} | Write outcome unknown. Inspect device, then take input.")
        } else if self.input.in_flight && self.input.holder.is_none() {
            format!(" {role} | A dispatched write may still finish. Check input.")
        } else if self.input.holder.is_some() && !self.view {
            format!(
                " {role} | {}Ctrl+{prefix} t take  Ctrl+{prefix} d detach",
                self.notice
            )
        } else if !self.notice.is_empty() {
            format!(" {role} | {}", self.notice)
        } else {
            format!(" {role} | Ctrl+{prefix} d detach  Ctrl+{prefix} ? help")
        }
    }

    fn event(&mut self, event: Event) -> Option<Action> {
        let attachment_id = self.id.clone();
        if let Event::Paste(text) = event {
            self.pending = false;
            if self.view {
                return None;
            }
            if self.input.holder.is_some() {
                self.notice = "Paste ignored. ";
                return None;
            }
            if text.len() + 12 > MAX_INPUT {
                self.notice = "Paste too large (64 KiB including delimiters)";
                return None;
            }
            return Some(Action::Paste {
                attachment_id,
                generation: self.input.generation,
                text,
            });
        }
        let Event::Key(event) = event else {
            return None;
        };
        let key = Key::from_event(event)?;
        let prefix = key.control() == Some(self.prefix as u8 & 31);
        self.notice = "";
        if self.pending {
            self.pending = false;
            if !prefix {
                match key.code {
                    KeyCode::Char('d') => return Some(Action::Detach { attachment_id }),
                    KeyCode::Char('t') if !self.view => {
                        return Some(Action::Take { attachment_id });
                    }
                    KeyCode::Char('?') => {
                        self.notice = "d detach | t take | repeat prefix to send it | Esc cancel"
                    }
                    KeyCode::Esc => (),
                    _ => self.notice = "Unknown prefix command",
                }
                return None;
            }
        } else if prefix {
            self.pending = true;
            return None;
        }
        if self.view {
            self.notice = "Read-only. Use the prefix then d to detach.";
            return None;
        }
        if self.input.holder.is_some() {
            self.notice = "Key ignored. ";
            return None;
        }
        Some(Action::Key {
            attachment_id,
            generation: self.input.generation,
            key,
        })
    }
}

/// Apply all parts together or discard them and request a full redraw.
#[derive(Default)]
struct Frames {
    revision: Option<String>,
    partial: Option<Part>,
}

impl Frames {
    fn accept(&mut self, change: Change, (cols, rows): (u16, u16)) -> Result<Option<String>> {
        let part = match change {
            Change::Snapshot(part) if part.base.is_none() => part,
            Change::Diff(part) if self.revision.is_some() && part.base == self.revision => part,
            _ => bail!("missing diff base"),
        };
        ensure!(
            part.cols <= cols
                && part.rows <= rows
                && part.parts <= 64
                && part.part > 0
                && part.part <= part.parts,
            "invalid screen part"
        );
        let frame = if let Some(mut pending) = self.partial.take() {
            ensure!(
                part.revision == pending.revision
                    && part.base == pending.base
                    && part.parts == pending.parts
                    && part.part == pending.part + 1
                    && part.rows == pending.rows
                    && part.cols == pending.cols,
                "screen parts out of order"
            );
            pending.data.push_str(&part.data);
            pending.part = part.part;
            pending
        } else {
            ensure!(part.part == 1, "missing first part");
            part
        };
        ensure!(frame.data.len() <= 8 * 1024 * 1024, "oversized display");
        if frame.part < frame.parts {
            self.partial = Some(frame);
            return Ok(None);
        }
        self.revision = Some(frame.revision);
        Ok(Some(frame.data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers};

    #[test]
    fn prefix_stays_local_outside_of_paste() {
        let mut local = Local {
            id: "one".into(),
            view: false,
            prefix: ']',
            pending: false,
            notice: "",
            input: InputStatus::default(),
        };
        let prefix = Event::Key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::CONTROL));
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(local.event(prefix.clone()).is_none() && local.pending);
        assert!(local.event(key(KeyCode::Esc)).is_none() && !local.pending);
        local.event(prefix.clone());
        assert!(matches!(
            local.event(prefix.clone()),
            Some(Action::Key { .. })
        ));
        assert!(matches!(
            local.event(Event::Paste("\x1dd".into())),
            Some(Action::Paste { .. })
        ));
        local.view = true;
        assert!(local.event(key(KeyCode::Char('a'))).is_none());
        local.event(prefix);
        assert!(matches!(
            local.event(key(KeyCode::Char('d'))),
            Some(Action::Detach { .. })
        ));
    }

    #[test]
    fn never_paint_an_incomplete_or_unbased_update() {
        let mut frames = Frames::default();
        let part = |part| Part {
            part,
            parts: 2,
            base: None,
            revision: "5".into(),
            end: "9".into(),
            cols: 40,
            rows: 24,
            data: format!("part{part}"),
        };
        let size = (40, 24);
        assert!(
            frames
                .accept(Change::Snapshot(part(1)), size)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            frames
                .accept(Change::Snapshot(part(2)), size)
                .unwrap()
                .unwrap(),
            "part1part2"
        );
        assert!(
            frames
                .accept(
                    Change::Diff(Part {
                        base: Some("2".into()),
                        ..part(1)
                    }),
                    size
                )
                .is_err()
        );
    }
}
