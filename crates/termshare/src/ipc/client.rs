//! Owner RPCs and the handoff to an interactive connection.
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::{Endpoint, platform, read_record, runtime_dir, wire::*};

/// A definitive owner rejection, distinct from losing the IPC reply.
#[derive(Debug)]
pub struct Rejected(String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

pub struct Client {
    io: Connection<platform::Client>,
    id: u64,
    pub pid: u32,
}

impl Client {
    pub fn into_stream(self) -> Connection<platform::Client> {
        self.io
    }

    pub async fn connect() -> Result<Self> {
        timeout(HELLO_TIMEOUT, async {
            let dir = runtime_dir()?;
            let record = read_record(&dir, Endpoint::Owner)
                .context("cannot read daemon credentials, try 'termshare daemon start'")?;
            let stream = platform::open(&dir, &record, Endpoint::Owner).await?;
            let mut client = Self {
                io: connect(stream),
                id: 0,
                pid: record.pid,
            };
            let hello = client
                .exchange(Greeting::Hello {
                    token: record.token,
                    label: None,
                })
                .await?;
            ensure!(hello["pid"] == client.pid, "daemon identity changed");
            client.io.codec_mut().set_max_frame_length(MAX_FRAME);
            Ok(client)
        })
        .await
        .context("daemon handshake timed out")?
    }

    async fn exchange(&mut self, operation: impl Serialize) -> Result<Value> {
        self.id += 1;
        let id = self.id.to_string();
        send(
            &mut self.io,
            &Request {
                v: VERSION,
                id: id.clone(),
                operation,
            },
        )
        .await?;
        let reply: Reply = receive(&mut self.io).await?;
        ensure!(reply.v == VERSION && reply.id == id, "unexpected IPC reply");
        match reply.result {
            Outcome::Ok(value) => Ok(value),
            Outcome::Error { message, .. } => bail!(Rejected(message)),
        }
    }

    pub async fn call<T: DeserializeOwned>(&mut self, op: Owner) -> Result<T> {
        let reply = timeout(CALL_TIMEOUT, self.exchange(op))
            .await
            .context("daemon request timed out")??;
        Ok(serde_json::from_value(reply)?)
    }

    pub async fn shutdown(mut self, force: bool) -> Result<()> {
        self.call::<()>(Owner::Shutdown { force }).await?;
        let pid = self.pid;
        drop(self);
        let path = runtime_dir()?;
        timeout(HELLO_TIMEOUT, async {
            while read_record(&path, Endpoint::Owner).is_ok_and(|record| record.pid == pid) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("daemon shutdown timed out")
    }
}
