//! One snapshot exchange at a time. Each job owns its stream until both
//! replies arrive, so a timeout or a closed panel discards the stream too.
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{sleep_until, timeout},
};

use super::{
    access::{Action, Intent, Outcome, Pending},
    model::Scope,
    port::Ports,
};
use crate::ipc::{
    client::{Client, Rejected},
    wire::{BridgeInfo, Info, InputStatus, Owner, SerialStatus},
};

const PERIOD: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(8);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Snapshot {
    pub sessions: Vec<Info>,
    pub ports: Ports,
    pub bridges: Vec<BridgeInfo>,
    pub observed: Instant,
    pub check: Option<u64>,
}

impl Snapshot {
    fn refresh_after(&self) -> Duration {
        // Ask again at lease expiry, without spinning on a reported zero.
        self.bridges
            .iter()
            .flat_map(|b| &b.grants)
            .filter_map(|g| g.remaining_ms)
            .chain(
                self.ports
                    .values()
                    .filter_map(|p| Some(p.control.as_ref()?.remaining_ms)),
            )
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
    let sessions: Vec<Info> = match scope {
        Scope::All => client.call(Owner::List {}).await?,
        Scope::Attached { session_id } => vec![client.call(Owner::Info { session_id }).await?],
    };
    let mut ports = Ports::new();
    if sessions.iter().any(|s| s.serial)
        && client.call::<serde_json::Value>(Owner::Ping {}).await?["serial_control_v1"] == true
    {
        for s in sessions.iter().filter(|s| s.serial) {
            let op = Owner::SerialStatus {
                session_id: s.session_id.clone(),
            };
            match client.call::<SerialStatus>(op).await {
                Ok(port) if port.managed_serial => {
                    ports.insert(s.session_id.clone(), port);
                }
                Ok(_) => {}
                Err(e)
                    if e.downcast_ref::<Rejected>()
                        .is_some_and(|r| r.code == "not_managed_serial") => {}
                Err(e) => return Err(e),
            }
        }
    }
    let bridges = client.call(Owner::Agents {}).await?;
    Ok((
        client,
        Snapshot {
            sessions,
            ports,
            bridges,
            observed: Instant::now(),
            check: None,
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

    pub fn epoch(&self) -> u64 {
        self.id.epoch
    }

    pub fn take_client(&mut self) -> Option<Client> {
        self.client.take()
    }

    pub fn refresh_now(&mut self) {
        self.due = Instant::now();
    }

    pub fn restart(&mut self) {
        // Never accept a snapshot started before a mutation, or reuse a
        // stream with a pending reply. Dropping JoinSet aborts its job.
        self.job = JoinSet::new();
        self.client = None;
        self.due = Instant::now();
        self.backoff = PERIOD;
    }

    // Safe to select against keyboard events. The job survives a cancelled
    // join_next, and we schedule only the next refresh, never missed ticks.
    pub async fn next(
        &mut self,
        scope: &Scope,
        check: Option<&Pending>,
    ) -> Result<Option<Snapshot>> {
        loop {
            if self.job.is_empty() {
                if check.is_none() {
                    sleep_until(self.due.into()).await;
                }
                let client = self.client.take();
                if client.is_none() {
                    self.id.epoch += 1;
                }
                self.id.number += 1;
                let id = self.id;
                let scope = match check {
                    Some(p) => Scope::Attached {
                        session_id: p.target.session_id.clone(),
                    },
                    None => scope.clone(),
                };
                let check = check.and_then(|p| p.check_id);
                self.job.spawn(async move {
                    let result = timeout(REFRESH_TIMEOUT, fetch(client, scope))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|(client, mut snapshot)| {
                            snapshot.check = check;
                            (client, snapshot)
                        });
                    // Keep owner errors and credentials out of terminal output.
                    Reply { id, result }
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

impl Action {
    fn operation(self) -> Owner {
        match self {
            Self::Take(session_id) => Owner::Take { session_id },
            Self::Confirmed(intent, target, _) => {
                let session_id = target.session_id;
                let bridge_id = target.bridge.map(|b| b.id);
                match intent {
                    Intent::Port(action) => action.operation(
                        session_id,
                        target.port.expect("verified port").revision,
                        bridge_id,
                    ),
                    Intent::Share => Owner::Share {
                        session_id,
                        bridge_id: bridge_id.expect("verified bridge"),
                        history: false,
                        screen: false,
                    },
                    Intent::Give(seconds) => Owner::Give {
                        session_id,
                        bridge_id: bridge_id.expect("verified bridge"),
                        ttl_ms: u64::from(seconds) * 1000,
                        allow_detached: false,
                    },
                    Intent::Revoke => Owner::Revoke {
                        session_id,
                        bridge_id: bridge_id.expect("verified bridge"),
                    },
                }
            }
        }
    }
}

// A standalone takeover has its own connection. A pinned takeover
// goes through the controller even if the owner endpoint is unavailable.
pub async fn submit(
    client: Option<Client>,
    action: Action,
    take: Option<&mpsc::Sender<super::TakeRequest>>,
) -> Outcome {
    if let (Action::Take(_), Some(take)) = (&action, take) {
        let (tx, rx) = oneshot::channel();
        if take.send(tx).await.is_err() {
            return Outcome::NotSent;
        }
        return match rx.await {
            Ok(Some(status)) => accepted(status),
            Ok(None) => Outcome::Rejected,
            Err(_) => Outcome::Unknown,
        };
    }
    let mut client = match (client, &action) {
        (Some(client), Action::Confirmed(_, _, deadline)) if Instant::now() < *deadline => client,
        (None, Action::Take(_)) => match Client::connect().await {
            Ok(client) => client,
            Err(_) => return Outcome::NotSent,
        },
        _ => return Outcome::NotSent,
    };
    if matches!(action, Action::Confirmed(Intent::Port(_), ..)) {
        return match client.call::<SerialStatus>(action.operation()).await {
            Ok(_) => Outcome::Accepted,
            Err(e) if e.is::<Rejected>() => Outcome::Rejected,
            Err(_) => Outcome::Unknown,
        };
    }
    let operation = action.operation();
    let result = if matches!(operation, Owner::Give { .. }) {
        client
            .call::<()>(operation)
            .await
            .map(|_| InputStatus::default())
    } else {
        client.call::<InputStatus>(operation).await
    };
    match result {
        Ok(status) => accepted(status),
        Err(e) if e.is::<Rejected>() => Outcome::Rejected,
        Err(_) => Outcome::Unknown,
    }
}

fn accepted(status: InputStatus) -> Outcome {
    if status.in_flight || status.uncertain {
        Outcome::UnresolvedWrite
    } else {
        Outcome::Accepted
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
            assert!(reader.next(&Scope::All, None).now_or_never().is_none());
            assert_eq!(reader.job.len(), 1);
            let start = Instant::now();
            send.send(()).unwrap();
            assert!(reader.next(&Scope::All, None).await.unwrap().is_none());
            let expected = Duration::from_secs(delay);
            assert!(reader.due >= start + expected);
            assert!(reader.due <= Instant::now() + expected);
            assert!(reader.job.is_empty());
        }
    }
}
