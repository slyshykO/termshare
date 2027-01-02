//! A bridge owns one connection. Only the reader can start work, and only
//! the writer can dispatch results. Dropping the connection drops all waits.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use anyhow::{Result, ensure};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use serde_json::json;
use termshare_core::{
    Error,
    ids::BridgeId,
    policy::{Grant, Receipt},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex as AsyncMutex, mpsc},
    time::timeout,
};
use tokio_util::{bytes::Bytes, sync::CancellationToken};

use super::{
    Registry, respond,
    session::{Handle, managed::SerialReceipt},
};
use crate::{
    ipc::wire::*,
    mcp::types::{ListData, Observation, ReadArgs, SendAndWaitResult},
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
    Scoped(Weak<Handle>, Grant, Result<Query, Error>),
}

enum Query {
    Read(ReadArgs),
    Screen,
    SerialStatus,
    SerialChange {
        control: uuid::Uuid,
        receipt: Result<SerialReceipt, Rejected>,
    },
    Wait(Observation),
    Write(Receipt),
    Combined {
        receipt: Receipt,
        wait: Observation,
        max_bytes: usize,
        include_timestamps: bool,
    },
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
        Agent::SerialStatus(args) => &args.session_id,
        Agent::SerialOpen(args) | Agent::SerialClose(args) => &args.session_id,
        Agent::WaitFor(args) => &args.session_id,
        Agent::WaitForAny(args) => &args.session_id,
        Agent::WaitForIdle(args) => &args.session_id,
        Agent::SendAndWait(args) => &args.session_id,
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
    let query = prepare_query(&session, grant, operation).await;
    Ok(Work::Scoped(Arc::downgrade(&session), grant, query))
}

async fn prepare_query(
    session: &Arc<Handle>,
    grant: Grant,
    operation: Agent,
) -> Result<Query, Error> {
    let open = matches!(operation, Agent::SerialOpen(_));
    Ok(match operation {
        Agent::SerialStatus(_) => Query::SerialStatus,
        Agent::SerialOpen(args) | Agent::SerialClose(args) => Query::SerialChange {
            control: uuid::Uuid::parse_str(&args.control_id)
                .map_err(|_| Error::InvalidSerialRequest)?,
            receipt: session.agent_change(grant, args, open).await,
        },
        Agent::ReadOutput(args) => Query::Read(args),
        Agent::ReadScreen(_) => Query::Screen,
        Agent::WaitFor(args) => {
            let mut result = session
                .observe(|core| {
                    core.wait_for(
                        grant,
                        args.cursor.parse()?,
                        &args.literal,
                        Duration::from_millis(args.timeout_ms),
                    )
                })
                .await?;
            // The original wait_for schema has no index.
            result.matched_index = None;
            Query::Wait(result)
        }
        Agent::WaitForAny(args) => Query::Wait(
            session
                .observe(|core| {
                    core.wait_for_any(
                        grant,
                        args.cursor.parse()?,
                        &args.literals,
                        Duration::from_millis(args.timeout_ms),
                    )
                })
                .await?,
        ),
        Agent::WaitForIdle(args) => Query::Wait(
            session
                .observe(|core| {
                    core.wait_for_idle(
                        grant,
                        args.cursor.parse()?,
                        Duration::from_millis(args.idle_ms),
                        Duration::from_millis(args.timeout_ms),
                    )
                })
                .await?,
        ),
        Agent::SendAndWait(args) => {
            let max_bytes = args.max_bytes;
            let include_timestamps = args.include_timestamps;
            let (receipt, wait) = session.send_and_wait(grant, args).await?;
            Query::Combined {
                receipt,
                wait,
                max_bytes,
                include_timestamps,
            }
        }
        Agent::SendInput(_) | Agent::SendKey(_) => {
            Query::Write(session.write(grant, operation).await?)
        }
        _ => unreachable!(),
    })
}

impl Query {
    fn response(self, session: &Handle, grant: Grant) -> Result<serde_json::Value, Rejected> {
        Ok(match self {
            Self::SerialStatus => json!(session.agent_status(grant)?),
            Self::SerialChange { control, receipt } => {
                json!(session.checked_receipt(grant, control, receipt?)?)
            }
            Self::Read(args) => json!(session.read(grant, args)?),
            Self::Screen => json!(session.screen(grant)?),
            Self::Wait(wait) => json!(wait),
            Self::Write(receipt) => json!(crate::mcp::types::Receipt::from(receipt)),
            Self::Combined {
                receipt,
                wait,
                max_bytes,
                include_timestamps,
            } => {
                // Materialize only when ready to send, under the original read grant.
                let read = ReadArgs {
                    session_id: session.id.clone(),
                    cursor: receipt.before.to_string(),
                    max_bytes,
                    include_timestamps,
                };
                json!(SendAndWaitResult {
                    receipt: receipt.into(),
                    wait,
                    output: session.read(grant, read)?
                })
            }
        })
    }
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
                let result = query
                    .map_err(Rejected::from)
                    .and_then(|query| query.response(&session, grant));
                let bytes = encode(
                    id,
                    match result {
                        Ok(value) => Outcome::Ok(value),
                        Err(Rejected { code, message }) => Outcome::Error { code, message },
                    },
                )?;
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
        Ok(json!({
            "bridge_id":bridge.0.to_string(), "max_frame":MAX_FRAME,
            "extended_waits":true, "serial_control_v1":true, "output_timestamps_v1":true
        })),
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
            let waiting = operation.is_wait();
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
    use crate::mcp::types::{ScreenArgs, WaitAnyArgs, WaitArgs, WaitIdleArgs};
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
            include_timestamps: true,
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
        Agent::WaitForAny(WaitAnyArgs {
            session_id: session.id.clone(),
            cursor: "0".into(),
            literals: vec!["queued_replies".into()],
            timeout_ms: 0,
        }),
        Agent::WaitForIdle(WaitIdleArgs {
            session_id: session.id.clone(),
            cursor: "0".into(),
            idle_ms: 1,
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
