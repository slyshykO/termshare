//! Multiplex tool calls over one authenticated agent connection. A failed
//! connection drops every outstanding reply. Only a new call can reconnect.
use std::collections::HashMap;

use anyhow::{Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::{
    sync::{Mutex, mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{Endpoint, platform, read_record, runtime_dir, wire::*};

struct Call {
    operation: Agent,
    cancel: CancellationToken,
    reply: oneshot::Sender<Outcome>,
}

pub struct Client {
    label: String,
    connection: Mutex<Option<mpsc::Sender<Call>>>,
}

impl Client {
    pub async fn new(label: String) -> Self {
        let client = Self {
            label,
            connection: Mutex::new(None),
        };
        // Be visible in "agents" even before the first tool call. Discovery
        // and tools/list must still work when the daemon isn't running.
        let _ = client.connection().await;
        client
    }

    async fn connection(&self) -> Result<mpsc::Sender<Call>> {
        let mut current = self.connection.lock().await;
        if let Some(tx) = current.as_ref().filter(|tx| !tx.is_closed()) {
            return Ok(tx.clone());
        }
        let (io, extended_waits) = timeout(HELLO_TIMEOUT, connect_agent(&self.label)).await??;
        let (tx, rx) = mpsc::channel(MAX_CALLS);
        tokio::spawn(async move {
            let _ = run(io, rx, extended_waits).await;
        });
        *current = Some(tx.clone());
        Ok(tx)
    }

    pub async fn call(&self, operation: Agent) -> Outcome {
        if let Err(error) = operation.validate() {
            return error.into();
        }
        let Ok(tx) = self.connection().await else {
            return unavailable();
        };
        let (reply, result) = oneshot::channel();
        let writing = operation.is_write();
        let cancel = CancellationToken::new();
        // Also fires when the SDK drops a cancelled request future.
        let _guard = cancel.clone().drop_guard();
        match tx.try_send(Call {
            operation,
            cancel,
            reply,
        }) {
            Ok(()) => (),
            Err(mpsc::error::TrySendError::Full(_)) => return Outcome::busy(),
            Err(mpsc::error::TrySendError::Closed(_)) => return unavailable(),
        }
        match timeout(AGENT_TIMEOUT, result).await {
            Ok(Ok(reply)) => reply,
            _ if writing => termshare_core::Error::OutcomeUnknown.into(),
            _ => unavailable(),
        }
    }
}

async fn connect_agent(label: &str) -> Result<(Connection<platform::Client>, bool)> {
    let dir = runtime_dir()?;
    let record = read_record(&dir, Endpoint::Agent)?;
    let mut io = connect(platform::open(&dir, &record, Endpoint::Agent).await?);
    send(
        &mut io,
        &Request {
            v: VERSION,
            id: "hello".into(),
            operation: Greeting::Hello {
                token: record.token,
                label: Some(label.into()),
            },
        },
    )
    .await?;
    let reply: Reply = receive(&mut io).await?;
    ensure!(
        reply.v == VERSION
            && reply.id == "hello"
            && matches!(&reply.result, Outcome::Ok(v) if v["bridge_id"].is_string()),
        "unexpected agent greeting"
    );
    io.codec_mut().set_max_frame_length(MAX_FRAME);
    let extended_waits = matches!(reply.result, Outcome::Ok(v) if v["extended_waits"] == true);
    Ok((io, extended_waits))
}

async fn run<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut io: Connection<S>,
    mut calls: mpsc::Receiver<Call>,
    extended_waits: bool,
) -> Result<()> {
    let mut next = 0u64;
    let mut pending = HashMap::<String, oneshot::Sender<Outcome>>::new();
    let mut cancellations = FuturesUnordered::new();
    loop {
        let request = tokio::select! {
            reply = receive::<_,Reply>(&mut io) => {
                let reply = reply?;
                ensure!(reply.v == VERSION, "unexpected IPC version");
                if let Some(tx) = pending.remove(&reply.id) {
                    let _ = tx.send(reply.result);
                }
                continue;
            }
            Some(request_id) = cancellations.next(), if !cancellations.is_empty() => {
                if pending.remove(&request_id).is_none() {
                    continue;
                }
                next += 1;
                Request {v:VERSION, id:next.to_string(), operation: Agent::Cancel {request_id}}
            }
            call = calls.recv() => {
                let Some(Call {operation,cancel,reply}) = call else {return Ok(())};
                if cancel.is_cancelled() { continue; }
                if !extended_waits && operation.needs_extended_waits() {
                    let _ = reply.send(Outcome::Error {
                        code: "unsupported_operation".into(),
                        message: "Upgrade the daemon for extended waits. No input was sent.".into(),
                    });
                    continue;
                }
                if pending.len() >= MAX_CALLS {
                    let _ = reply.send(Outcome::busy());
                    continue;
                }
                next += 1;
                let id = next.to_string();
                pending.insert(id.clone(), reply);
                let key = id.clone();
                cancellations.push(async move {cancel.cancelled().await; key});
                Request {v: VERSION, id, operation}
            }
        };
        timeout(CALL_TIMEOUT, send(&mut io, &request)).await??;
    }
}

fn unavailable() -> Outcome {
    Outcome::Error {
        code: "daemon_unavailable".into(),
        message: "Run 'termshare daemon start', retry list_sessions and share the new bridge ID."
            .into(),
    }
}

#[tokio::test]
async fn disconnect_fails_inflight_calls_without_replaying() {
    let (stream, server) = tokio::io::duplex(4096);
    let (tx, rx) = mpsc::channel(MAX_CALLS);
    let client = Client {
        label: "test".into(),
        connection: Mutex::new(Some(tx)),
    };
    let task = tokio::spawn(run(connect(stream), rx, true));
    let mut io = connect(server);
    let calls = async {
        use crate::mcp::types::{KeyArgs, NamedKey};
        let write = Agent::SendKey(KeyArgs {
            session_id: uuid::Uuid::new_v4().to_string(),
            lease_id: uuid::Uuid::new_v4().to_string(),
            seq: 1,
            key: NamedKey::Space,
        });
        let (a, b) = tokio::join!(client.call(Agent::Ping {}), client.call(write));
        assert!(matches!(a, Outcome::Error {code, ..} if code == "daemon_unavailable"));
        assert!(matches!(b, Outcome::Error {code, ..} if code == "outcome_unknown"));
    };
    let daemon = async move {
        let a: Request<Agent> = receive(&mut io).await.unwrap();
        let b: Request<Agent> = receive(&mut io).await.unwrap();
        assert_ne!(a.id, b.id);
        drop(io);
    };
    timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(calls, daemon);
    })
    .await
    .unwrap();
    assert!(task.await.unwrap().is_err());
}

#[tokio::test]
async fn older_daemon_never_receives_a_combined_write_or_fallback() {
    let (stream, server) = tokio::io::duplex(4096);
    let (tx, rx) = mpsc::channel(MAX_CALLS);
    let client = Client {
        label: "test".into(),
        connection: Mutex::new(Some(tx)),
    };
    let task = tokio::spawn(run(connect(stream), rx, false));
    let args = serde_json::from_value(serde_json::json!({
        "session_id":uuid::Uuid::new_v4().to_string(),
        "lease_id":uuid::Uuid::new_v4().to_string(),
        "seq":1,"text":"dhcp","ending":"cr","idle_ms":1
    }))
    .unwrap();
    let reply = client.call(Agent::SendAndWait(args)).await;
    assert!(matches!(reply, Outcome::Error {code, ..} if code == "unsupported_operation"));
    drop(client);
    task.await.unwrap().unwrap();
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let mut server = server;
    server.read_to_end(&mut bytes).await.unwrap();
    assert!(bytes.is_empty());
}
