//! A bridge owns one connection. Only the reader can start work, and only
//! the writer can dispatch results. Dropping the connection drops all waits.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

use anyhow::{Result, ensure};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use serde_json::json;
use termshare_core::{Error, ids::BridgeId, policy::Grant};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex as AsyncMutex, mpsc},
    time::timeout,
};
use tokio_util::{bytes::Bytes, sync::CancellationToken};

use super::{Registry, respond, session::Handle};
use crate::{
    ipc::wire::*,
    mcp::types::{ListData, ReadArgs, Wait},
};

struct Pending {
    cancel: CancellationToken,
    waiting: bool,
    writing: bool,
}

// Queue only small descriptors, never pages or grids. Bind each session
// request to its original grant, even if the owner re-shares during a wait.
enum Work {
    Reply(Outcome),
    List,
    Scoped(Weak<Handle>, Grant, Query),
}

enum Query {
    Read(ReadArgs),
    Screen,
    Wait(Result<Wait, Error>),
    Write(Result<termshare_core::policy::Receipt, Error>),
}

async fn prepare(
    registry: &AsyncMutex<Registry>,
    bridge: BridgeId,
    operation: Agent,
) -> Result<Work, Error> {
    operation.validate()?;
    let session_id = match &operation {
        Agent::Ping {} => return Ok(Work::Reply(Outcome::Ok(json!({})))),
        Agent::ListSessions(_) => return Ok(Work::List),
        Agent::ReadOutput(args) => &args.session_id,
        Agent::ReadScreen(args) => &args.session_id,
        Agent::WaitFor(args) => &args.session_id,
        Agent::SendInput(args) => &args.session_id,
        Agent::SendKey(args) => &args.session_id,
        Agent::Cancel { .. } => unreachable!(),
    };
    // Full IDs only. Unknown and unshared sessions are indistinguishable.
    let session = registry
        .lock()
        .await
        .by_id(session_id)
        .map_err(|_| Error::NotFound)?;
    let grant = session.grant(bridge)?;
    let query = match operation {
        Agent::ReadOutput(args) => Query::Read(args),
        Agent::ReadScreen(_) => Query::Screen,
        Agent::WaitFor(args) => Query::Wait(session.wait_for(grant, args).await),
        Agent::SendInput(_) | Agent::SendKey(_) => {
            Query::Write(session.write(grant, operation).await)
        }
        _ => unreachable!(),
    };
    Ok(Work::Scoped(Arc::downgrade(&session), grant, query))
}

fn encode(id: &str, result: Outcome) -> Result<Bytes> {
    Ok(Bytes::from(serde_json::to_vec(&Reply {
        v: VERSION,
        id: id.into(),
        result,
    })?))
}

impl Work {
    async fn dispatch(
        self,
        id: &str,
        registry: &AsyncMutex<Registry>,
        bridge: BridgeId,
    ) -> Result<Bytes> {
        match self {
            Self::Reply(result) => encode(id, result),
            Self::List => {
                let registry = registry.lock().await;
                let sessions = registry
                    .sessions
                    .iter()
                    .filter_map(|s| s.visible(bridge))
                    .collect();
                encode(
                    id,
                    Outcome::Ok(json!(ListData {
                        bridge_id: bridge.0.to_string(),
                        sessions
                    })),
                )
            }
            Self::Scoped(weak, grant, query) => {
                let Some(session) = weak.upgrade() else {
                    return encode(id, Error::NotFound.into());
                };
                let result = match query {
                    Query::Read(args) => session.read(grant, args).map(|page| json!(page)),
                    Query::Screen => session.screen(grant).map(|screen| json!(screen)),
                    Query::Wait(result) => result.map(|wait| json!(wait)),
                    Query::Write(result) => {
                        result.map(|receipt| json!(crate::mcp::types::Receipt::from(receipt)))
                    }
                };
                let bytes = encode(id, result.map(Outcome::Ok).unwrap_or_else(Outcome::from))?;
                // Check after potentially expensive grid rendering and JSON encoding.
                // No lock is held during the actual IPC write.
                if session.grant(bridge) != Ok(grant) {
                    return encode(id, Error::NotFound.into());
                }
                Ok(bytes)
            }
        }
    }
}

pub(super) async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    registry: &AsyncMutex<Registry>,
    bridge: BridgeId,
    mut io: Connection<S>,
    hello: String,
) -> Result<()> {
    respond(
        &mut io,
        hello,
        Ok(json!({"bridge_id":bridge.0.to_string(),"max_frame":MAX_FRAME})),
    )
    .await?;
    io.codec_mut().set_max_frame_length(MAX_FRAME);
    let (mut output, mut input) = io.split::<Bytes>();
    let pending = Mutex::new(HashMap::<String, Pending>::new());
    let (tx, mut rx) = mpsc::channel::<(String, Work)>(MAX_CALLS + 2);

    let reader = async {
        let mut tasks = FuturesUnordered::new();
        loop {
            let frame = tokio::select! {
                frame = input.next() => match frame {
                    Some(frame) => frame?,
                    None => return Ok(()),
                },
                Some(done) = tasks.next(), if !tasks.is_empty() => {
                    tx.try_send(done).map_err(|_| anyhow::anyhow!("slow agent"))?;
                    continue;
                }
            };
            let request: Request<Agent> = serde_json::from_slice(&frame)?;
            request.validate()?;
            let Request { id, operation, .. } = request;
            let mut active = pending.lock().unwrap();
            ensure!(!active.contains_key(&id), "duplicate request ID");
            let writing = operation.is_write();
            let waiting = matches!(operation, Agent::WaitFor(_));
            let work = if let Agent::Cancel { request_id } = operation {
                if let Some(call) = active.get(&request_id) {
                    call.cancel.cancel();
                }
                Outcome::Ok(json!({}))
            } else if active.len() >= MAX_CALLS
                || (waiting && active.values().filter(|p| p.waiting).count() >= MAX_WAITS)
            {
                Outcome::busy()
            } else {
                let cancel = CancellationToken::new();
                active.insert(
                    id.clone(),
                    Pending {
                        cancel: cancel.clone(),
                        waiting,
                        writing,
                    },
                );
                tasks.push(async move {
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Work::Reply(cancelled()),
                        result = prepare(registry, bridge, operation) => result.unwrap_or_else(|e| Work::Reply(e.into())),
                    };
                    (id, result)
                });
                continue;
            };
            tx.try_send((id, Work::Reply(work)))
                .map_err(|_| anyhow::anyhow!("slow agent"))?;
        }
    };
    let writer = async {
        while let Some((id, work)) = rx.recv().await {
            let mut bytes = work.dispatch(&id, registry, bridge).await?;
            if let Some(call) = pending
                .lock()
                .unwrap()
                .remove(&id)
                .filter(|p| p.cancel.is_cancelled())
            {
                bytes = encode(
                    &id,
                    if call.writing {
                        Error::OutcomeUnknown.into()
                    } else {
                        cancelled()
                    },
                )?;
            }
            timeout(CALL_TIMEOUT, output.send(bytes)).await??;
        }
        Ok(())
    };
    tokio::select! { result = reader => result, result = writer => result }
}

fn cancelled() -> Outcome {
    Outcome::Error {
        code: "cancelled".into(),
        message: "request cancelled".into(),
    }
}

#[tokio::test]
async fn queued_replies_cannot_cross_grant_generations() -> Result<()> {
    use crate::mcp::types::{ScreenArgs, WaitArgs};
    use termshare_core::policy::ShareOptions;

    // Let this test binary print its test list into a real PTY and exit.
    let exe = std::env::current_exe()?.to_string_lossy().into_owned();
    let launch = Launch::capture(
        "fixture".into(),
        None,
        vec![exe, "--list".into()],
        false,
        false,
    )?;
    let session = Handle::start(launch).await?;
    session.wait().await?;
    let registry = AsyncMutex::new(Registry::default());
    registry.lock().await.insert(session.clone());
    let bridge = registry.lock().await.register("test".into());
    let options = ShareOptions {
        history: true,
        screen: true,
    };
    session.share(bridge, options)?;
    let queued = [
        Agent::ReadOutput(ReadArgs {
            session_id: session.id.clone(),
            cursor: "0".into(),
            max_bytes: 4096,
        }),
        Agent::ReadScreen(ScreenArgs {
            session_id: session.id.clone(),
        }),
        Agent::WaitFor(WaitArgs {
            session_id: session.id.clone(),
            cursor: "0".into(),
            literal: "queued_replies".into(),
            timeout_ms: 0,
        }),
    ];
    for operation in queued {
        let work = prepare(&registry, bridge, operation).await?;
        // Simulate a stalled writer. Even an identical new grant cannot
        // authorize a page, screen, or already-completed wait in its queue.
        session.revoke(bridge);
        session.share(bridge, options)?;
        let bytes = work.dispatch("1", &registry, bridge).await?;
        let reply: Reply = serde_json::from_slice(&bytes)?;
        assert!(matches!(reply.result, Outcome::Error {code, ..} if code == "not_found"));
    }
    Ok(())
}
