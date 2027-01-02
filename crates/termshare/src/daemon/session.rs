//! One actor drains a bounded queue per session. A slow IPC reader never
//! holds the PTY or blocks the actor while it waits on the client.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use termshare_core::{
    Session,
    ids::Offset,
    lifecycle::{ChildExit, DRAIN_GRACE, Event, STOP_GRACE, State},
    transcript::{Capture, DEFAULT_CAPACITY, MAX_LIMIT},
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use uuid::Uuid;

use super::supervisor::{self, Backend, Control, Output, Resize};
use crate::{
    ipc::wire::{Info, Launch, LogPage},
    terminal::{
        display::{Grid, Snapshot},
        projection::Projection,
    },
};
use input::{InputState, WriteAction};

pub(super) mod input;
#[cfg(test)]
mod load;
pub(super) mod managed;
mod observation;
mod timestamps;

struct Data {
    core: Session,
    timestamps: timestamps::OutputTimes,
    grid: Grid,
    controller: Option<Uuid>,
    viewers: usize,
    input: InputState,
    port: Option<managed::Port>,
}

pub struct Handle {
    pub id: String,
    pub name: String,
    pid: u32,
    serial: bool,
    plink: bool,
    start: Instant,
    state: Mutex<Data>,
    control: Backend,
    input: mpsc::WeakSender<WriteAction>,
    revision: watch::Sender<u64>,
    done: watch::Receiver<Option<Instant>>,
}

impl Handle {
    pub async fn start(launch: Launch) -> Result<Arc<Self>> {
        let (name, cols, rows, serial) =
            (launch.name.clone(), launch.cols, launch.rows, launch.serial);
        let plink = cfg!(windows)
            && serial
            && launch
                .program
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("plink.exe"));
        let workers = supervisor::start(launch).await?;
        Self::from_workers(workers, name, cols, rows, serial, plink)
    }

    pub(super) fn from_workers(
        workers: supervisor::Workers,
        name: String,
        cols: u16,
        rows: u16,
        serial: bool,
        plink: bool,
    ) -> Result<Arc<Self>> {
        let mut core = Session::new(DEFAULT_CAPACITY);
        core.transition(Event::Started)?;
        let (finished, done) = watch::channel(None);
        let handle = Arc::new(Self {
            id: core.id().0.to_string(),
            name,
            pid: workers.pid,
            serial,
            plink,
            start: Instant::now(),
            state: Mutex::new(Data {
                core,
                timestamps: timestamps::OutputTimes::default(),
                grid: Grid::new(cols, rows, serial),
                controller: None,
                viewers: 0,
                input: InputState::default(),
                port: matches!(workers.control, Backend::Managed(_)).then(managed::Port::new),
            }),
            control: workers.control,
            input: workers.input,
            revision: watch::Sender::new(0),
            done,
        });
        let actor = handle.clone();
        tokio::spawn(async move {
            actor.process(workers.events).await;
            finished.send_replace(Some(Instant::now()));
        });
        Ok(handle)
    }

    async fn process(&self, mut events: mpsc::Receiver<Output>) {
        let mut projection = Projection::default();
        let mut deadline = None;
        loop {
            let event = match deadline {
                Some(at) => match tokio::time::timeout_at(at, events.recv()).await {
                    Ok(event) => event,
                    Err(_) => {
                        let mut data = self.state.lock().unwrap();
                        data.core.advance_to(self.start.elapsed()).unwrap();
                        self.publish();
                        deadline = None;
                        continue;
                    }
                },
                None => events.recv().await,
            };
            // The final sender disappears only after all blocking workers
            // release their handles. A drain timeout alone cannot free a slot.
            let Some(event) = event else { break };
            let text = match &event {
                Output::Bytes(bytes) => projection.feed(bytes),
                Output::Eof | Output::Failed | Output::Port(_) => projection.finish(),
                _ => "",
            };
            let mut data = self.state.lock().unwrap();
            let Data {
                core,
                grid,
                timestamps,
                ..
            } = &mut *data;
            core.advance_to(self.start.elapsed()).unwrap();
            if matches!(
                core.state(),
                State::Failed(_) | State::Exited | State::Removed
            ) {
                self.publish();
                continue;
            }
            if !text.is_empty() {
                let start = core.transcript().end();
                core.append(text).unwrap();
                let unix_ms = std::time::UNIX_EPOCH
                    .elapsed()
                    .unwrap_or_default()
                    .as_millis() as u64;
                timestamps.record(start, core.transcript().base(), unix_ms);
            }
            match event {
                Output::Bytes(bytes) => {
                    let bytes = grid.feed(&bytes);
                    // A ConPTY startup query is never a managed device request.
                    if matches!(self.control, Backend::Pty(_))
                        && !bytes.is_empty()
                        && core.state() == State::Running
                        && let Some(input) = self.input.upgrade()
                    {
                        let _ = input.try_send(WriteAction::Reply(bytes));
                    }
                }
                Output::Port(update) => {
                    projection = Projection::default();
                    self.apply_port(&mut data, update);
                }
                Output::Resized(resize) => {
                    grid.resize(resize.cols, resize.rows);
                    let _ = resize.done.send(true);
                }
                Output::Eof => {
                    core.transition(Event::OutputEof).unwrap();
                    if let Some(port) = &mut data.port {
                        port.transition(termshare_serial_protocol::State::Closed, None);
                    }
                    deadline = None;
                }
                Output::Failed => {
                    core.transition(Event::CleanupFailed).unwrap();
                    if let Some(port) = &mut data.port {
                        port.transition(
                            termshare_serial_protocol::State::Unknown,
                            Some(termshare_serial_protocol::Code::OutcomeUnknown),
                        );
                    }
                    self.control.stop();
                }
                Output::Exited(code) => {
                    core.transition(Event::ChildExited(ChildExit { code: Some(code) }))
                        .unwrap();
                    if core.state() == State::Draining {
                        deadline = Some(tokio::time::Instant::now() + DRAIN_GRACE);
                    }
                }
            }
            self.publish();
        }
    }

    fn publish(&self) {
        self.revision.send_modify(|rev| *rev += 1);
    }

    pub fn finished(&self) -> Option<Instant> {
        *self.done.borrow()
    }

    pub fn request_stop(&self) {
        let core = &mut self.state.lock().unwrap().core;
        if core.child_exit().is_none() && matches!(core.state(), State::Running | State::Draining) {
            core.transition(Event::Stop).unwrap();
            self.control.stop();
            self.publish();
        }
    }

    pub async fn wait(&self) -> Result<()> {
        let mut done = self.done.clone();
        timeout(
            STOP_GRACE + DRAIN_GRACE + Duration::from_millis(500),
            done.wait_for(Option::is_some),
        )
        .await
        .context("cleanup still pending")?
        .context("session worker failed")?;
        Ok(())
    }

    pub fn info(&self) -> Info {
        self.describe(&self.current())
    }

    fn describe(&self, data: &Data) -> Info {
        let core = &data.core;
        let (cols, rows) = data.grid.size();
        let transcript = core.transcript();
        let state = match core.state() {
            State::Starting => "starting",
            State::Running => "running",
            State::Stopping => "stopping",
            State::Draining => "draining",
            State::Exited => "exited",
            State::Failed(_) => "failed",
            State::Removed => "removed",
        };
        Info {
            session_id: self.id.clone(),
            name: self.name.clone(),
            pid: self.pid,
            state: state.into(),
            cols,
            rows,
            serial: self.serial,
            oldest: transcript.base().to_string(),
            end: transcript.end().to_string(),
            exit_code: core.child_exit().and_then(|exit| exit.code),
            incomplete: transcript.capture() == Capture::Incomplete,
            viewers: data.viewers,
            shared: core.is_shared(),
            writer: core
                .input_lease()
                .map(|lease| lease.holder.0.to_string())
                .or_else(|| data.controller.map(|_| "human".into())),
            input: data.status(),
        }
    }

    pub fn page(&self, tail: Option<usize>, cursor: Option<String>) -> Result<LogPage> {
        ensure!(
            tail.is_none() || cursor.is_none(),
            "choose either tail or cursor"
        );
        let data = self.state.lock().unwrap();
        let transcript = data.core.transcript();
        let start = match cursor {
            Some(cursor) => cursor.parse()?,
            None => transcript.tail_start(tail.unwrap_or(100)),
        };
        let page = transcript.read(Offset(0), start, MAX_LIMIT)?;
        Ok(LogPage {
            session_id: self.id.clone(),
            text: page.text,
            start: page.start.to_string(),
            next: page.next.to_string(),
            end: page.end.to_string(),
            dropped: page.dropped.to_string(),
            has_more: page.has_more,
            eof: page.eof,
            incomplete: page.incomplete,
        })
    }
    pub fn attach(self: &Arc<Self>, view: bool) -> Result<Attachment> {
        let id = Uuid::new_v4();
        let mut data = self.state.lock().unwrap();
        if !view {
            ensure!(
                data.controller.is_none(),
                "busy: a controller is attached, use --view"
            );
            data.controller = Some(id);
            data.core.set_controller_attached(true);
        }
        data.viewers += 1;
        Ok(Attachment {
            session: self.clone(),
            id,
            view,
            changes: self.revision.subscribe(),
        })
    }
}

/// Dropping the connection (including on errors) releases only its own rights.
pub struct Attachment {
    session: Arc<Handle>,
    pub id: Uuid,
    view: bool,
    pub changes: watch::Receiver<u64>,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut data = self.session.state.lock().unwrap();
        data.viewers -= 1;
        if data.controller == Some(self.id) {
            data.controller = None;
            data.core.set_controller_attached(false);
            self.session.publish();
        }
    }
}

impl Attachment {
    pub fn snapshot(&mut self) -> Snapshot {
        let data = self.session.state.lock().unwrap();
        let revision = *self.changes.borrow_and_update();
        let exit = matches!(data.core.state(), State::Exited | State::Failed(_)).then(|| {
            (
                data.core.child_exit().and_then(|e| e.code),
                data.core.transcript().capture() == Capture::Incomplete,
            )
        });
        Snapshot {
            screen: data.grid.screen().clone(),
            revision,
            end: data.core.transcript().end().to_string(),
            exit,
        }
    }

    pub async fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        ensure!(
            (2..=300).contains(&cols) && (2..=120).contains(&rows),
            "invalid viewport"
        );
        let (done, reply) = oneshot::channel();
        {
            let mut data = self.session.state.lock().unwrap();
            if self.view || data.grid.size() == (cols, rows) || data.core.state() != State::Running
            {
                return Ok(());
            }
            ensure!(data.controller == Some(self.id), "controller required");
            let Backend::Pty(control) = &self.session.control else {
                data.grid.resize(cols, rows);
                self.session.publish();
                return Ok(());
            };
            control
                .try_send(Control::Resize(Resize { cols, rows, done }))
                .map_err(|_| anyhow::anyhow!("resize unavailable"))?;
        }
        ensure!(
            timeout(Duration::from_secs(2), reply).await??,
            "PTY resize failed"
        );
        Ok(())
    }

    pub fn input_status(&self) -> crate::ipc::wire::InputStatus {
        self.session.current().status()
    }
}
