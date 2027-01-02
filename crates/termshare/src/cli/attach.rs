//! Interactive owner client. Prefixes and UI state never enter the shared grid.
mod menu;

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use crossterm::event::{Event, KeyCode, KeyEventKind};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Instant, sleep_until, timeout, timeout_at},
};

use super::console::{self, Console};
use crate::{
    ipc::{client::Client, wire::*},
    terminal::keys::{Key, MAX_INPUT},
};

enum Wake {
    Server(Message),
    Terminal(Event),
    Resize,
    Resync,
    StopExpired,
}

enum Sent {
    Detach,
    Take,
    Other,
}

struct Exit {
    code: Option<i32>,
    incomplete: bool,
}

enum Message {
    Response(Sent, Outcome),
    Input(InputStatus),
    Screen(Change),
    Exit(Exit),
}

/// All three display modes share one ordered request stream. A cancelled
/// read leaves the frame decoder, request ID and absolute timeout intact.
struct Link<S> {
    stream: Connection<S>,
    local: Local,
    sequence: u64,
    outstanding: Option<(Sent, Instant)>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    async fn request(&mut self, operation: Action) -> Result<()> {
        ensure!(self.outstanding.is_none(), "attachment request in progress");
        self.sequence += 1;
        let kind = match operation {
            Action::Detach { .. } => Sent::Detach,
            Action::Take { .. } => Sent::Take,
            _ => Sent::Other,
        };
        timeout(
            CALL_TIMEOUT,
            send(
                &mut self.stream,
                &Request {
                    v: VERSION,
                    id: self.sequence.to_string(),
                    operation,
                },
            ),
        )
        .await??;
        self.outstanding = Some((kind, Instant::now() + CALL_TIMEOUT));
        Ok(())
    }

    async fn next(&mut self) -> Result<Message> {
        let read = receive(&mut self.stream);
        let message = match &self.outstanding {
            Some((_, deadline)) => timeout_at(*deadline, read)
                .await
                .context("attachment request timed out")??,
            None => read.await?,
        };
        Ok(match message {
            Incoming::Response(reply) => {
                let (kind, _) = self
                    .outstanding
                    .take()
                    .context("unexpected attachment reply")?;
                ensure!(
                    reply.v == VERSION && reply.id == self.sequence.to_string(),
                    "unexpected attachment reply"
                );
                Message::Response(kind, reply.result)
            }
            Incoming::Display(event) => {
                ensure!(
                    event.v == VERSION && event.attachment_id == self.local.id,
                    "unexpected display event"
                );
                match event.change {
                    Change::Input(status) => Message::Input(status),
                    Change::Exit {
                        exit_code,
                        incomplete,
                    } => Message::Exit(Exit {
                        code: exit_code,
                        incomplete,
                    }),
                    change => Message::Screen(change),
                }
            }
        })
    }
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
    let mut link = Link {
        stream: client.into_stream(),
        sequence: 0,
        outstanding: None,
        local: Local {
            id: attached.attachment_id,
            view,
            prefix,
            prompt: Prompt::Idle,
            notice: "",
            input: InputStatus::default(),
        },
    };
    let interrupt = console::interrupt()?;
    let accept_from = std::time::Instant::now();
    let mut console = Console::enter()?;
    let exit = tokio::select! {
        _ = interrupt => None,
        result = link.drive(&mut console, attached.session_id, (cols, rows), accept_from) => result?,
    };
    drop(console);
    if let Some(exit) = exit {
        ensure!(!exit.incomplete, "session ended with incomplete capture");
        if let Some(code) = exit.code {
            eprintln!("termshare: child exited with code {code}");
        }
    }
    Ok(())
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    async fn drive(
        &mut self,
        console: &mut Console,
        session_id: String,
        mut size: (u16, u16),
        mut accept_from: std::time::Instant,
    ) -> Result<Option<Exit>> {
        let mut frames = Frames::default();
        let mut resize = None;
        let mut resync = false;
        // The daemon sends input status before its first screen. Advertising
        // CONTROL with a default generation can lose the first managed keys.
        let mut initialized = false;
        loop {
            let ready = initialized && self.outstanding.is_none();
            let deadline = match self.local.prompt {
                Prompt::ConfirmStop(until) => Some(until),
                _ => None,
            };
            let wake = tokio::select! {
                _ = sleep_until(deadline.unwrap_or_else(Instant::now)),
                    if deadline.is_some() => Wake::StopExpired,
                _ = sleep_until(resize.unwrap_or_else(Instant::now)),
                    if resize.is_some() && ready => Wake::Resize,
                _ = std::future::ready(()),
                    if resync && resize.is_none() && ready => Wake::Resync,
                message = self.next() => Wake::Server(message?),
                event = console.events.recv(), if ready && !resync => {
                    let (captured,event) = event.context("terminal input stopped")?;
                    let event = event?;
                    if captured < accept_from && matches!(event, Event::Key(_) | Event::Paste(_)) {
                        continue;
                    }
                    Wake::Terminal(event)
                },
            };
            let local = &mut self.local;
            let action = match wake {
                Wake::StopExpired => {
                    local.cancel_stop();
                    Console::draw("", size, &local.status())?;
                    continue;
                }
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
                Wake::Server(Message::Response(kind, result)) => {
                    let response = match result {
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
                        Sent::Detach => return Ok(None),
                        Sent::Take => {
                            if local.take_reply(response)? {
                                accept_from = std::time::Instant::now();
                            }
                            Console::draw("", size, &local.status())?;
                        }
                        Sent::Other => (),
                    }
                    continue;
                }
                Wake::Server(Message::Input(status)) => {
                    initialized = true;
                    if local.update_input(status) {
                        // Do not replay typing buffered during an agent turn.
                        accept_from = std::time::Instant::now();
                    }
                    Console::draw("", size, &local.status())?;
                    continue;
                }
                Wake::Server(Message::Exit(exit)) => return Ok(Some(exit)),
                Wake::Server(Message::Screen(change)) => {
                    // Older peers can start with a snapshot and no input event.
                    initialized = true;
                    if resize.is_none() && !resync {
                        match frames.accept(change, size) {
                            Ok(Some(data)) => Console::draw(&data, size, &local.status())?,
                            Ok(None) => (),
                            Err(_) => {
                                frames = Frames::default();
                                resync = true;
                            }
                        }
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
                Wake::Terminal(event) if local.opens_manager(&event) => {
                    local.prompt = Prompt::Idle;
                    local.notice = "";
                    frames = Frames::default();
                    if let Some(exit) = self.menu(console, session_id.clone()).await? {
                        return Ok(Some(exit));
                    }
                    if let Some(exit) = timeout(
                        CALL_TIMEOUT,
                        self.restore(console, &mut frames, &mut size, resize.take().is_some()),
                    )
                    .await
                    .context("timed out restoring attachment")??
                    {
                        return Ok(Some(exit));
                    }
                    accept_from = std::time::Instant::now();
                    continue;
                }
                Wake::Terminal(event) => {
                    let old = (local.prompt, local.notice);
                    let action = local.event(event);
                    if old != (local.prompt, local.notice) {
                        Console::draw("", size, &local.status())?;
                        if matches!(local.prompt, Prompt::ConfirmStop(_)) {
                            // Discard confirmation keys queued before the prompt was visible.
                            accept_from = std::time::Instant::now();
                        }
                    }
                    if local.prompt == Prompt::Stopping {
                        // Use the ordinary owner RPC on a separate connection, with the
                        // UUID returned by attach rather than the original session alias.
                        super::control::stop(session_id.clone())
                            .await
                            .with_context(|| {
                                format!("stop not confirmed, check 'termshare info {session_id}'")
                            })?;
                        return Ok(None);
                    }
                    let Some(action) = action else { continue };
                    action
                }
            };
            self.request(action).await?;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prompt {
    Idle,
    Prefix,
    ConfirmStop(Instant),
    Stopping,
}

struct Local {
    id: String,
    view: bool,
    prefix: char,
    prompt: Prompt,
    notice: &'static str,
    input: InputStatus,
}

impl Local {
    fn cancel_stop(&mut self) {
        self.prompt = Prompt::Idle;
        self.notice = "Stop cancelled.";
    }

    fn opens_manager(&self, event: &Event) -> bool {
        let Event::Key(key) = event else { return false };
        self.prompt == Prompt::Prefix
            && !self.view
            && key.code == KeyCode::Char('m')
            && key.kind == KeyEventKind::Press
            && key.modifiers.is_empty()
    }

    fn take_reply(&mut self, value: serde_json::Value) -> Result<bool> {
        let reclaimed = self.update_input(serde_json::from_value(value)?);
        if self.input.holder.is_none() {
            self.notice = "Input reclaimed. Check for partially typed input.";
        }
        Ok(reclaimed)
    }

    fn update_input(&mut self, status: InputStatus) -> bool {
        let generation_changed = self.input.generation != status.generation;
        let reclaimed = self.input.holder.is_some() && status.holder.is_none();
        if status.holder != self.input.holder {
            self.notice = if reclaimed {
                if self.prompt == Prompt::Prefix {
                    self.prompt = Prompt::Idle;
                }
                "Input reclaimed. Check for partially typed input."
            } else {
                ""
            };
        }
        self.input = status;
        // Discard keys captured before a managed port reopened, even
        // when no keyboard turn was active at the transition.
        reclaimed || generation_changed
    }

    fn status(&self) -> String {
        let role = if let Some(holder) = &self.input.holder {
            format!(
                "AGENT {} {}",
                holder.chars().take(8).collect::<String>(),
                super::lease_countdown(self.input.remaining_secs)
            )
        } else if self.view {
            "VIEW ONLY".into()
        } else {
            "CONTROL".into()
        };
        let prefix = self.prefix;
        if matches!(self.prompt, Prompt::ConfirmStop(_)) {
            " Stop session for everyone? y confirm (10s)  Esc cancel".into()
        } else if self.prompt == Prompt::Stopping {
            " Stopping session...".into()
        } else if self.prompt == Prompt::Prefix {
            let controls = if self.view {
                ""
            } else {
                "m manager t take x stop "
            };
            format!(" {role} | Ctrl+{prefix} {controls}d detach ? help Esc cancel")
        } else if self.input.uncertain {
            format!(" {role} | Write outcome unknown. Inspect device, then take input.")
        } else if self.input.in_flight && self.input.holder.is_none() {
            format!(" {role} | A dispatched write may still finish. Check input.")
        } else if self.input.holder.is_some() && !self.view {
            let spacer = if self.notice.is_empty() { "" } else { " " };
            format!(
                " {role} | {}{spacer}Ctrl+{prefix} t take  Ctrl+{prefix} d detach",
                self.notice
            )
        } else if !self.notice.is_empty() {
            format!(" {role} | {}", self.notice)
        } else if self.view {
            format!(" {role} | Ctrl+{prefix} d detach  Ctrl+{prefix} ? help")
        } else {
            format!(" {role} | Ctrl+{prefix} d detach  Ctrl+{prefix} x stop  Ctrl+{prefix} ? help")
        }
    }

    fn event(&mut self, event: Event) -> Option<Action> {
        if let Prompt::ConfirmStop(until) = self.prompt {
            match event {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if key.code == KeyCode::Char('y')
                        && key.modifiers.is_empty()
                        && Instant::now() < until
                    {
                        self.prompt = Prompt::Stopping;
                        return None;
                    }
                }
                Event::Paste(_) => (),
                _ => return None,
            }
            self.cancel_stop();
            return None;
        }
        let attachment_id = self.id.clone();
        if let Event::Paste(text) = event {
            self.prompt = Prompt::Idle;
            if self.view {
                return None;
            }
            if self.input.holder.is_some() {
                self.notice = "Paste ignored.";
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
        if self.prompt == Prompt::Prefix {
            self.prompt = Prompt::Idle;
            if !prefix {
                match key.code {
                    KeyCode::Char('d') => return Some(Action::Detach { attachment_id }),
                    KeyCode::Char('x')
                        if !self.view
                            && event.kind == KeyEventKind::Press
                            && event.modifiers.is_empty() =>
                    {
                        self.prompt = Prompt::ConfirmStop(Instant::now() + Duration::from_secs(10));
                    }
                    KeyCode::Char('t') if !self.view => {
                        return Some(Action::Take { attachment_id });
                    }
                    KeyCode::Char('?') => {
                        self.notice = if self.view {
                            "d detach | Esc cancel"
                        } else {
                            "m manager  d detach  x stop  t take  repeat prefix to send it  Esc cancel"
                        }
                    }
                    KeyCode::Esc => (),
                    _ => self.notice = "Unknown prefix command",
                }
                return None;
            }
        } else if prefix {
            self.prompt = Prompt::Prefix;
            return None;
        }
        if self.view {
            self.notice = "Read-only. Use the prefix then d to detach.";
            return None;
        }
        if self.input.holder.is_some() {
            self.notice = "Key ignored.";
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

    fn controller() -> Local {
        Local {
            id: "one".into(),
            view: false,
            prefix: ']',
            prompt: Prompt::Idle,
            notice: "",
            input: InputStatus::default(),
        }
    }

    #[test]
    fn stop_requires_a_controller_and_a_fresh_plain_confirmation() {
        let mut local = controller();
        let key =
            |ch, mods, kind| Event::Key(KeyEvent::new_with_kind(KeyCode::Char(ch), mods, kind));
        let press = |ch| key(ch, KeyModifiers::NONE, KeyEventKind::Press);
        let prefix = || key(']', KeyModifiers::CONTROL, KeyEventKind::Press);
        let prompt = |local: &mut Local| {
            assert!(local.event(prefix()).is_none());
            assert!(local.event(press('x')).is_none());
            assert!(matches!(local.prompt, Prompt::ConfirmStop(_)));
        };
        local.view = true;
        local.event(prefix());
        assert!(!local.status().contains("x stop"));
        assert!(local.event(press('x')).is_none());
        assert!(local.prompt == Prompt::Idle);
        local.view = false;
        for event in [
            key('x', KeyModifiers::CONTROL, KeyEventKind::Press),
            key('x', KeyModifiers::NONE, KeyEventKind::Repeat),
        ] {
            local.event(prefix());
            assert!(local.event(event).is_none());
            assert!(local.prompt == Prompt::Idle);
        }
        for cancel in [
            press('n'),
            key('y', KeyModifiers::ALT, KeyEventKind::Press),
            Event::Paste("y".into()),
        ] {
            prompt(&mut local);
            assert!(local.event(cancel).is_none());
            assert!(local.prompt == Prompt::Idle);
        }
        local.prompt = Prompt::ConfirmStop(Instant::now());
        assert!(local.event(press('y')).is_none());
        assert!(local.prompt == Prompt::Idle);
        local.input.holder = Some("agent".into());
        prompt(&mut local);
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert!(local.event(key('y', KeyModifiers::NONE, kind)).is_none());
            assert!(matches!(local.prompt, Prompt::ConfirmStop(_)));
        }
        assert!(local.event(press('y')).is_none());
        assert!(local.prompt == Prompt::Stopping);
    }

    #[test]
    fn prefix_stays_local_outside_of_paste() {
        let mut local = controller();
        let prefix = Event::Key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::CONTROL));
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let menu = key(KeyCode::Char('m'));
        assert!(!local.opens_manager(&menu));
        assert!(matches!(
            local.event(menu.clone()),
            Some(Action::Key { .. })
        ));
        assert!(local.event(prefix.clone()).is_none() && local.prompt == Prompt::Prefix);
        assert!(local.opens_manager(&menu));
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            assert!(!local.opens_manager(&Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('m'),
                KeyModifiers::NONE,
                kind
            ))));
        }
        assert!(!local.opens_manager(&Event::Key(KeyEvent::new(
            KeyCode::Char('m'),
            KeyModifiers::ALT
        ))));
        assert!(!local.opens_manager(&Event::Paste("m".into())));
        assert!(local.event(key(KeyCode::Esc)).is_none() && local.prompt == Prompt::Idle);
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
        assert!(!local.opens_manager(&menu));
        assert!(!local.status().contains("manager"));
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
