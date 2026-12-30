//! Cover the PTY locally while keeping the same controller alive.
use anyhow::{Context, Result, bail};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
};

use super::{Exit, Frames, Link, Message, Sent};
use crate::{
    cli::{
        console::{self, Console},
        ui,
    },
    ipc::wire::{Action, Outcome},
};

enum Redraw {
    Paint(String),
    Exit(Exit),
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    pub(super) async fn menu(
        &mut self,
        console: &mut Console,
        session_id: String,
    ) -> Result<Option<Exit>> {
        let (tx, mut requests) = mpsc::channel(1);
        let menu = ui::attached(console, session_id, tx);
        tokio::pin!(menu);
        let mut takeover = None;
        let mut closed = false;
        while !closed || takeover.is_some() || !requests.is_empty() {
            tokio::select! {
                result = &mut menu, if !closed => {
                    result?;
                    closed = true;
                }
                Some(reply) = requests.recv(), if takeover.is_none() => {
                    self.request(Action::Take {attachment_id: self.local.id.clone()}).await?;
                    takeover = Some(reply);
                }
                message = self.next() => match message? {
                    Message::Exit(exit) => return Ok(Some(exit)),
                    Message::Screen(_) => (),
                    Message::Input(status) => { self.local.update_input(status); }
                    Message::Response(Sent::Take, result) => {
                        let reply = takeover.take().context("unexpected takeover reply")?;
                        let status = match result {
                            Outcome::Ok(value) => {
                                self.local.take_reply(value)?;
                                Some(self.local.input.clone())
                            }
                            Outcome::Error { .. } => None,
                        };
                        let _ = reply.send(status);
                    }
                    Message::Response(..) => bail!("unexpected menu reply"),
                }
            }
        }
        Ok(None)
    }

    // The menu future (including its Ratatui terminal) has been dropped.
    // Keep draining the only event queue until the fresh paint is complete.
    pub(super) async fn restore(
        &mut self,
        console: &mut Console,
        frames: &mut Frames,
        size: &mut (u16, u16),
        pending: bool,
    ) -> Result<Option<Exit>> {
        Console::reset_display()?;
        let mut target = console::size()?;
        let mut resize = pending || target != *size;
        Console::draw("", target, " Restoring session...")?;
        loop {
            let data = {
                let redraw = self.redraw(frames, target, resize);
                tokio::pin!(redraw);
                loop {
                    tokio::select! {
                        result = &mut redraw => match result? {
                            Redraw::Paint(data) => break data,
                            Redraw::Exit(exit) => return Ok(Some(exit)),
                        },
                        event = console.events.recv() => {
                            let (_, event) = event.context("terminal input stopped")?;
                            event?;
                        }
                    }
                }
            };
            // Remeasure even if the resize event was queued behind typing.
            *size = target;
            target = console::size()?;
            if target == *size {
                Console::draw(&data, *size, &self.local.status())?;
                return Ok(None);
            }
            // A further physical resize raced the snapshot.
            resize = true;
        }
    }

    async fn redraw(
        &mut self,
        frames: &mut Frames,
        size: (u16, u16),
        resize: bool,
    ) -> Result<Redraw> {
        let attachment_id = self.local.id.clone();
        self.request(if resize {
            Action::Resize {
                attachment_id,
                cols: size.0,
                rows: size.1,
            }
        } else {
            Action::Resync { attachment_id }
        })
        .await?;
        *frames = Frames::default();
        loop {
            match self.next().await? {
                Message::Exit(exit) => return Ok(Redraw::Exit(exit)),
                Message::Input(status) => {
                    self.local.update_input(status);
                }
                Message::Response(_, Outcome::Error { message, .. }) => {
                    bail!("cannot restore attachment: {message}")
                }
                Message::Response(Sent::Other, Outcome::Ok(value)) if value.is_null() => (),
                Message::Response(..) => bail!("unexpected restore reply"),
                Message::Screen(_) if self.outstanding.is_some() => (),
                Message::Screen(change) => {
                    if let Some(data) = frames
                        .accept(change, size)
                        .context("invalid restore snapshot")?
                    {
                        return Ok(Redraw::Paint(data));
                    }
                }
            }
        }
    }
}
