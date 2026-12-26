//! One actor drains a bounded queue per session. A slow IPC reader never
//! holds the PTY or blocks the actor while it waits on the client.
use std::{
    sync::{Arc, Mutex, mpsc::SyncSender},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use termshare_core::{
    Session,
    ids::Offset,
    lifecycle::{ChildExit, DRAIN_GRACE, Event, STOP_GRACE, State},
    transcript::{Capture, DEFAULT_CAPACITY, MAX_LIMIT},
};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

use super::supervisor::{self, Output};
use crate::{
    ipc::wire::{Info, Launch, LogPage},
    terminal::projection::Projection,
};

pub struct Handle {
    pub id: String,
    pub name: String,
    pid: u32,
    cols: u16,
    rows: u16,
    serial: bool,
    state: Mutex<Session>,
    stop: SyncSender<()>,
    done: watch::Receiver<Option<Instant>>,
}

impl Handle {
    pub async fn start(launch: Launch) -> Result<Arc<Self>> {
        let (name, cols, rows, serial) =
            (launch.name.clone(), launch.cols, launch.rows, launch.serial);
        let workers = supervisor::start(launch).await?;
        let mut core = Session::new(DEFAULT_CAPACITY);
        core.transition(Event::Started)?;
        let (finished, done) = watch::channel(None);
        let handle = Arc::new(Self {
            id: core.id().0.to_string(),
            name,
            pid: workers.pid,
            cols,
            rows,
            serial,
            state: Mutex::new(core),
            stop: workers.stop,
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
        let start = Instant::now();
        let mut deadline = None;
        loop {
            let event = match deadline {
                Some(at) => match tokio::time::timeout_at(at, events.recv()).await {
                    Ok(event) => event,
                    Err(_) => {
                        self.state
                            .lock()
                            .unwrap()
                            .advance_to(start.elapsed())
                            .unwrap();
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
                Output::Eof => projection.finish(),
                _ => "",
            };
            let mut core = self.state.lock().unwrap();
            core.advance_to(start.elapsed()).unwrap();
            if matches!(
                core.state(),
                State::Failed(_) | State::Exited | State::Removed
            ) {
                continue;
            }
            if !text.is_empty() {
                core.append(text).unwrap();
            }
            match event {
                Output::Bytes(_) => {}
                Output::Eof => {
                    core.transition(Event::OutputEof).unwrap();
                    deadline = None;
                }
                Output::Failed => {
                    core.transition(Event::CleanupFailed).unwrap();
                    let _ = self.stop.try_send(());
                }
                Output::Exited(code) => {
                    core.transition(Event::ChildExited(ChildExit { code: Some(code) }))
                        .unwrap();
                    if core.state() == State::Draining {
                        deadline = Some(tokio::time::Instant::now() + DRAIN_GRACE);
                    }
                }
            }
        }
    }

    pub fn finished(&self) -> Option<Instant> {
        *self.done.borrow()
    }

    pub fn request_stop(&self) {
        let mut core = self.state.lock().unwrap();
        if core.child_exit().is_none() && matches!(core.state(), State::Running | State::Draining) {
            core.transition(Event::Stop).unwrap();
            let _ = self.stop.try_send(());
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
        let core = self.state.lock().unwrap();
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
            cols: self.cols,
            rows: self.rows,
            serial: self.serial,
            oldest: transcript.base().to_string(),
            end: transcript.end().to_string(),
            exit_code: core.child_exit().and_then(|exit| exit.code),
            incomplete: transcript.capture() == Capture::Incomplete,
            viewers: 0,
            shared: false,
            writer: None,
        }
    }

    pub fn page(&self, tail: Option<usize>, cursor: Option<String>) -> Result<LogPage> {
        ensure!(
            tail.is_none() || cursor.is_none(),
            "choose either tail or cursor"
        );
        let core = self.state.lock().unwrap();
        let transcript = core.transcript();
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
}
