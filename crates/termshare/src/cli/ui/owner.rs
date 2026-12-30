//! One read-only exchange at a time. Each job owns its stream until both
//! replies arrive, so a timeout or a closed panel discards the stream too.
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::{
    task::JoinSet,
    time::{sleep_until, timeout},
};

use super::model::Scope;
use crate::ipc::{
    client::Client,
    wire::{BridgeInfo, Info, Owner},
};

const PERIOD: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(8);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Snapshot {
    pub sessions: Vec<Info>,
    pub bridges: Vec<BridgeInfo>,
    pub observed: Instant,
}

impl Snapshot {
    fn refresh_after(&self) -> Duration {
        // Ask again at lease expiry, without spinning on a reported zero.
        self.bridges
            .iter()
            .flat_map(|b| &b.grants)
            .filter_map(|g| g.remaining_ms)
            .filter(|&ms| ms > 0)
            .map(Duration::from_millis)
            .fold(PERIOD, Duration::min)
    }
}

async fn fetch(client: Option<Client>, scope: Scope) -> Result<(Client, Snapshot)> {
    let mut client = match client {
        Some(client) => client,
        None => Client::connect().await?,
    };
    let sessions = match scope {
        Scope::All => client.call(Owner::List {}).await?,
        Scope::Attached { session_id } => vec![client.call(Owner::Info { session_id }).await?],
    };
    let bridges = client.call(Owner::Agents {}).await?;
    Ok((
        client,
        Snapshot {
            sessions,
            bridges,
            observed: Instant::now(),
        },
    ))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct RequestId {
    epoch: u64,
    number: u64,
}

struct Reply {
    id: RequestId,
    result: Option<(Client, Snapshot)>,
}

pub struct Reader {
    client: Option<Client>,
    job: JoinSet<Reply>,
    id: RequestId,
    due: Instant,
    backoff: Duration,
}

impl Reader {
    pub fn new() -> Self {
        Self {
            client: None,
            job: JoinSet::new(),
            id: RequestId::default(),
            due: Instant::now(),
            backoff: PERIOD,
        }
    }

    // Safe to select against keyboard events. The job survives a cancelled
    // join_next, and we schedule only the next refresh, never missed ticks.
    pub async fn next(&mut self, scope: &Scope) -> Result<Option<Snapshot>> {
        loop {
            if self.job.is_empty() {
                sleep_until(self.due.into()).await;
                let client = self.client.take();
                if client.is_none() {
                    self.id.epoch += 1;
                }
                self.id.number += 1;
                let id = self.id;
                let scope = scope.clone();
                self.job.spawn(async move {
                    let result = timeout(REFRESH_TIMEOUT, fetch(client, scope)).await;
                    // Keep owner errors and credentials out of terminal output.
                    Reply {
                        id,
                        result: result.ok().and_then(Result::ok),
                    }
                });
            }
            let reply = self
                .job
                .join_next()
                .await
                .context("missing owner refresh")??;
            if reply.id != self.id {
                continue;
            }
            if let Some((client, snapshot)) = reply.result {
                self.client = Some(client);
                self.due = snapshot.observed + snapshot.refresh_after();
                self.backoff = PERIOD;
                return Ok(Some(snapshot));
            }
            self.due = Instant::now() + self.backoff;
            self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn interrupted_waits_keep_one_job_and_failures_back_off() {
        let mut reader = Reader::new();
        for delay in [1, 2, 4, 8, 8] {
            let (send, receive) = oneshot::channel();
            let id = reader.id;
            reader.job.spawn(async move {
                receive.await.unwrap();
                Reply { id, result: None }
            });
            // Simulate a keyboard event winning select while the read is pending.
            assert!(reader.next(&Scope::All).now_or_never().is_none());
            assert_eq!(reader.job.len(), 1);
            let start = Instant::now();
            send.send(()).unwrap();
            assert!(reader.next(&Scope::All).await.unwrap().is_none());
            let expected = Duration::from_secs(delay);
            assert!(reader.due >= start + expected);
            assert!(reader.due <= Instant::now() + expected);
            assert!(reader.job.is_empty());
        }
    }
}
