//! Daemon-owned PTYs and live client connections.

mod agent;
mod attachment;
mod registry;
mod session;
mod supervisor;

#[cfg(test)]
#[tokio::test]
async fn incompatible_hellos_are_rejected_before_registration() {
    let daemon = Daemon::default();
    for endpoint in [Endpoint::Owner, Endpoint::Agent] {
        for v in [0, VERSION + 1] {
            let (client, server) = tokio::io::duplex(1024);
            let mut io = connect(client);
            send(
                &mut io,
                &json!({"v":v, "id":"a", "op":"hello","args":{"token":"valid"}}),
            )
            .await
            .unwrap();
            let error = daemon.handle(server, endpoint, "valid").await.unwrap_err();
            assert_eq!(error.to_string(), "unsupported IPC version");
            assert!(receive::<_, Reply>(&mut io).await.is_err());
            assert!(daemon.registry.lock().await.agents().is_empty());
        }
    }
}

use std::{process, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use termshare_core::{ids::is_valid_name, policy::ShareOptions};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex, Notify, Semaphore},
    time::{interval, sleep, timeout},
};

use crate::ipc::{Endpoint, Runtime, wire::*};
use registry::Registry;

#[derive(Default)]
struct Daemon {
    registry: Mutex<Registry>,
    // Serialize starts against shutdown without blocking logs, status and
    // stop for existing sessions during a slow platform spawn.
    startup: Mutex<()>,
    shutdown: Notify,
}

pub async fn serve() -> Result<()> {
    let runtime = Runtime::acquire()?;
    let mut owners = runtime.listen(Endpoint::Owner)?;
    let mut agents = runtime.listen(Endpoint::Agent)?;
    let agent_token: Arc<str> = runtime.publish(Endpoint::Agent)?.into();
    let owner_token: Arc<str> = runtime.publish(Endpoint::Owner)?.into();
    let owner_limit = Arc::new(Semaphore::new(32));
    let agent_limit = Arc::new(Semaphore::new(8));
    let daemon = Arc::new(Daemon::default());
    let mut maintenance = interval(Duration::from_secs(1));
    let interrupt = interrupt_signal();
    tokio::pin!(interrupt);
    loop {
        let (connection, token, endpoint, limit) = tokio::select! {
            result = owners.accept() => (result, &owner_token, Endpoint::Owner, &owner_limit),
            result = agents.accept() => (result, &agent_token, Endpoint::Agent, &agent_limit),
            _ = daemon.shutdown.notified() => break,
            _ = &mut interrupt => {
                if daemon.stop(true).await.is_ok() {
                    break;
                }
                // Do not release the runtime lock while cleanup is pending.
                interrupt.set(interrupt_signal());
                continue;
            }
            _ = maintenance.tick() => {
                if let Ok(mut registry) = daemon.registry.try_lock() {
                    registry.prune();
                }
                continue;
            }
        };
        let Ok(connection) = connection else {
            sleep(Duration::from_millis(20)).await;
            continue;
        };
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let daemon = daemon.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let _permit = permit;
            // A malformed frame, bad credential or disconnect closes only this peer.
            let _ = daemon.handle(connection, endpoint, &token).await;
        });
    }
    Ok(())
}

async fn interrupt_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

impl Daemon {
    async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: S,
        endpoint: Endpoint,
        token: &str,
    ) -> Result<()> {
        let mut io = connect(stream);
        let request: Request<Greeting> = timeout(HELLO_TIMEOUT, receive(&mut io)).await??;
        request.validate()?;
        let Greeting::Hello {
            token: supplied,
            label,
        } = request.operation;
        ensure!(
            supplied == token && label.as_deref().is_none_or(is_valid_name),
            "unauthorized"
        );
        if matches!(endpoint, Endpoint::Agent) {
            let bridge = self
                .registry
                .lock()
                .await
                .register(label.unwrap_or_else(|| "unlabelled".into()));
            let result = agent::serve(&self.registry, bridge, io, request.id).await;
            self.registry.lock().await.disconnect(bridge);
            return result;
        }
        let hello = json!({"pid": process::id(), "max_frame": MAX_FRAME});
        respond(&mut io, request.id, Ok(hello)).await?;
        io.codec_mut().set_max_frame_length(MAX_FRAME);
        loop {
            let request: Request<Owner> = receive(&mut io).await?;
            request.validate()?;
            if let Owner::Attach {
                session_id,
                view,
                cols,
                rows,
            } = request.operation
            {
                let session = self.registry.lock().await.lookup(&session_id);
                return attachment::serve(io, request.id, session, view, cols, rows).await;
            }
            let shutdown = matches!(request.operation, Owner::Shutdown { .. });
            let result = self.dispatch(request.operation).await;
            let closing = shutdown && result.is_ok();
            let sent = respond(&mut io, request.id, result).await;
            if closing {
                self.shutdown.notify_one();
                return sent;
            }
            sent?;
        }
    }

    async fn stop(&self, force: bool) -> Result<()> {
        let _startup = self.startup.lock().await;
        registry::shutdown(&self.registry, force).await
    }

    async fn change_port(&self, change: PortChange, open: bool) -> Result<Value> {
        let session = self
            .registry
            .lock()
            .await
            .by_id(&change.session_id)
            .map_err(|_| Rejected::new("not_found", "session not found"))?;
        Ok(json!(
            session.change_port(open, change.expected_revision).await?
        ))
    }

    async fn serial_access(
        &self,
        session_id: &str,
        bridge_id: &str,
        revision: u64,
        ttl: Option<Duration>,
    ) -> Result<Value> {
        let registry = self.registry.lock().await;
        let session = registry
            .by_id(session_id)
            .map_err(|_| Rejected::new("not_found", "session not found"))?;
        let bridge = registry
            .bridge(bridge_id)
            .map_err(|e| Rejected::new("not_found", &e.to_string()))?;
        Ok(json!(session.serial_access(bridge, revision, ttl)?))
    }

    async fn dispatch(&self, operation: Owner) -> Result<Value> {
        match operation {
            Owner::Attach { .. } => unreachable!("attach takes ownership of the stream"),
            Owner::Take { session_id } => Ok(json!(
                self.registry.lock().await.lookup(&session_id)?.take()
            )),
            Owner::Ping {} => Ok(
                json!({"pid":process::id(), "sessions":self.registry.lock().await.sessions.len(),
                    "version":env!("GIT_VERSION"), "protocol":VERSION, "serial_control_v1":true}),
            ),
            Owner::SerialStart {
                name,
                target,
                settings,
            } => {
                let _startup = timeout(HELLO_TIMEOUT, self.startup.lock())
                    .await
                    .map_err(|_| Rejected::new("busy", "daemon busy starting another session"))?;
                self.registry
                    .lock()
                    .await
                    .check_create(&name)
                    .map_err(|e| Rejected::new("busy", &e.to_string()))?;
                let session = session::Handle::start_managed(name, target, settings).await?;
                let status = session.serial_status()?;
                self.registry.lock().await.insert(session);
                Ok(json!(status))
            }
            Owner::SerialStatus { session_id } => {
                let session = self
                    .registry
                    .lock()
                    .await
                    .lookup(&session_id)
                    .map_err(|e| Rejected::new("not_found", &e.to_string()))?;
                Ok(json!(session.serial_status()?))
            }
            Owner::SerialOpen(change) => self.change_port(change, true).await,
            Owner::SerialClose(change) => self.change_port(change, false).await,
            Owner::SerialGrant {
                session_id,
                bridge_id,
                expected_revision,
                ttl_ms,
            } => {
                self.serial_access(
                    &session_id,
                    &bridge_id,
                    expected_revision,
                    Some(Duration::from_millis(ttl_ms)),
                )
                .await
            }
            Owner::SerialRevoke {
                session_id,
                bridge_id,
                expected_revision,
            } => {
                self.serial_access(&session_id, &bridge_id, expected_revision, None)
                    .await
            }
            Owner::Give {
                session_id,
                bridge_id,
                ttl_ms,
                allow_detached,
            } => {
                let registry = self.registry.lock().await;
                let id = registry.bridge(&bridge_id)?;
                registry.lookup(&session_id)?.give(
                    id,
                    Duration::from_millis(ttl_ms),
                    allow_detached,
                )?;
                Ok(Value::Null)
            }
            Owner::Agents {} => Ok(json!(self.registry.lock().await.agents())),
            Owner::Share {
                session_id,
                bridge_id,
                history,
                screen,
            } => {
                let registry = self.registry.lock().await;
                let id = registry.bridge(&bridge_id)?;
                let session = registry.lookup(&session_id)?;
                session.share(id, ShareOptions { history, screen })?;
                Ok(json!(session.info().input))
            }
            Owner::Revoke {
                session_id,
                bridge_id,
            } => {
                let registry = self.registry.lock().await;
                let id = registry.bridge(&bridge_id)?;
                let session = registry.lookup(&session_id)?;
                session.revoke(id);
                Ok(json!(session.info().input))
            }
            Owner::Create(launch) => {
                let _startup = timeout(HELLO_TIMEOUT, self.startup.lock())
                    .await
                    .map_err(|_| anyhow::anyhow!("daemon busy starting another session"))?;
                self.registry.lock().await.check_create(&launch.name)?;
                let session = session::Handle::start(launch).await?;
                let result = json!({"session_id":session.id});
                self.registry.lock().await.insert(session);
                Ok(result)
            }
            Owner::List {} => Ok(json!(
                self.registry
                    .lock()
                    .await
                    .sessions
                    .iter()
                    .map(|s| s.info())
                    .collect::<Vec<_>>()
            )),
            Owner::Info { session_id } => Ok(json!(
                self.registry.lock().await.lookup(&session_id)?.info()
            )),
            Owner::Log {
                session_id,
                tail,
                cursor,
            } => {
                let session = {
                    let registry = self.registry.lock().await;
                    if cursor.is_some() {
                        registry.by_id(&session_id)?
                    } else {
                        registry.lookup(&session_id)?
                    }
                };
                Ok(json!(session.page(tail, cursor)?))
            }
            Owner::Stop { session_id } => {
                let session = self.registry.lock().await.lookup(&session_id)?;
                session.request_stop();
                session.wait().await?;
                Ok(Value::Null)
            }
            Owner::Shutdown { force } => {
                self.stop(force).await?;
                Ok(Value::Null)
            }
        }
    }
}

async fn respond<S: AsyncWrite + Unpin>(
    io: &mut Connection<S>,
    id: String,
    result: Result<Value>,
) -> Result<()> {
    let result = match result {
        Ok(value) => Outcome::Ok(value),
        Err(error) if error.is::<Rejected>() => {
            let Rejected { code, message } = error.downcast::<Rejected>().unwrap();
            Outcome::Error { code, message }
        }
        Err(error) => Outcome::Error {
            code: if error.to_string() == session::input::BLOCKED {
                "input_blocked"
            } else if error.to_string().starts_with("busy:") {
                "busy"
            } else {
                "owner_error"
            }
            .into(),
            message: error.to_string(),
        },
    };
    timeout(
        CALL_TIMEOUT,
        send(
            io,
            &Reply {
                v: VERSION,
                id,
                result,
            },
        ),
    )
    .await?
}
