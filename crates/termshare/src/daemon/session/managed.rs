//! Port lifetime is independent of session lifetime. Reserve changes under the
//! session lock, then let the worker finish even if the caller disappears.
use super::{Backend, Data, Grid, Handle, State, supervisor};
use anyhow::{Result, ensure};
use std::sync::Arc;
use termshare_serial_protocol::{Code, Identity, Settings, State as PortState};
use tokio::sync::oneshot;

use supervisor::managed::{Change, Update};

pub(super) struct Port {
    pub state: PortState,
    pub identity: Option<Identity>,
    pub error: Option<Code>,
}

impl Port {
    pub fn new() -> Self {
        Self {
            state: PortState::Closed,
            identity: None,
            error: None,
        }
    }
}

impl Data {
    pub(super) fn accepts_input(&self) -> bool {
        self.port
            .as_ref()
            .is_none_or(|port| port.state == PortState::Open && !self.input.uncertain)
    }

    pub(super) fn apply_port(&mut self, update: Update) {
        let port = self.port.as_mut().expect("managed worker");
        // A disconnect can overtake an already reserved close. Keep the
        // fence up until the helper also confirms that explicit operation.
        if update.done.is_some() || port.state != PortState::Closing {
            port.state = update.state;
        }
        port.error = update.error;
        if let Some(identity) = update.identity {
            port.identity = Some(identity);
            let (cols, rows) = self.grid.size();
            self.grid = Grid::new(cols, rows, true);
        }
        if update.done.is_none() || update.error.is_none() {
            self.core
                .stream_boundary()
                .expect("stream counter exhausted");
        }
        self.fence_input();
        if let Some(done) = update.done {
            let _ = done.send(update.error.map_or(Ok(()), Err));
        }
    }
}

impl Handle {
    // The owner IPC for these internal entry points is introduced in S3.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn start_managed(
        name: String,
        target: String,
        settings: Settings,
    ) -> Result<Arc<Self>> {
        ensure!(
            termshare_core::ids::is_valid_name(&name),
            "invalid session name"
        );
        let workers = supervisor::managed::start(target, settings).await?;
        Self::from_workers(workers, name, 100, 30, true, false)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn set_port(&self, open: bool) -> Result<()> {
        let Backend::Managed(link) = &self.control else {
            anyhow::bail!("not a managed serial session");
        };
        let (done, reply) = oneshot::channel();
        {
            let mut data = self.current();
            ensure!(
                data.core.state() == State::Running,
                "session no longer running"
            );
            let port = data.port.as_mut().expect("managed worker");
            let next = match (port.state, open) {
                (PortState::Open, true) | (PortState::Closed, false) => return Ok(()),
                (PortState::Closed | PortState::Disconnected, true) => PortState::Opening,
                (PortState::Open | PortState::Disconnected, false) => PortState::Closing,
                _ => anyhow::bail!("port busy or state unknown"),
            };
            let permit = link
                .changes
                .try_reserve()
                .map_err(|_| anyhow::anyhow!("port unavailable"))?;
            port.state = next;
            data.fence_input();
            self.publish();
            permit.send(Change { open, done });
        }
        reply
            .await
            .map_err(|_| anyhow::anyhow!("port outcome unknown"))?
            .map_err(|code| anyhow::anyhow!("serial helper: {code:?}"))
    }
}

#[cfg(test)]
mod tests;
