//! Inject after the platform reader. ConPTY can repaint or coalesce output,
//! so exact byte counts must be measured on the daemon side of that boundary.
use super::*;
use crate::{
    daemon::{
        Daemon,
        supervisor::{READ_SIZE, READER_SLOTS, Workers},
    },
    ipc::{Endpoint, wire::*},
    mcp::types::ReadArgs,
};
use serde_json::json;
use termshare_core::policy::ShareOptions;
use tokio::io::duplex;

const STREAM: usize = 64 * 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_readers_do_not_block_capture_or_control() -> Result<()> {
    let (events, rx) = mpsc::channel(READER_SLOTS);
    let workers = Workers {
        pid: 7,
        control: crate::daemon::supervisor::Backend::Pty(std::sync::mpsc::sync_channel(1).0),
        input: mpsc::channel(1).0.downgrade(),
        events: rx,
    };
    let session = Handle::from_workers(workers, "load".into(), 80, 24, true, false)?;
    let daemon = Arc::new(Daemon::default());
    let mut registry = daemon.registry.lock().await;
    registry.insert(session.clone());
    let fast = registry.register("fast".into());
    let slow = registry.register("slow".into());
    drop(registry);
    for reader in [fast, slow] {
        session.share(reader, ShareOptions::default())?;
    }
    let fast = session.grant(fast)?;
    let slow = session.grant(slow)?;

    // Connect a real viewer, then stop reading. A single display update
    // exceeds this transport's capacity. Only this viewer may time out.
    let (client, server) = duplex(256);
    let peer = daemon.clone();
    let task = tokio::spawn(async move { peer.handle(server, Endpoint::Owner, "local").await });
    let mut io = connect(client);
    for request in [
        json!({"v":1,"id":"1","op":"hello","args":{"token":"local"}}),
        json!({"v":1,"id":"2","op":"attach","args":{"session_id":session.id,"view":true,"cols":80,"rows":24}}),
    ] {
        send(&mut io, &request).await?;
        let reply: Reply = timeout(HELLO_TIMEOUT, receive(&mut io)).await??;
        assert!(matches!(reply.result, Outcome::Ok(_)));
    }
    assert_eq!(session.info().viewers, 1);

    let page = |grant, offset: usize| {
        session.read(
            grant,
            ReadArgs {
                session_id: session.id.clone(),
                cursor: offset.to_string(),
                max_bytes: MAX_LIMIT,
                include_timestamps: true,
            },
        )
    };
    let mut revision = session.revision.subscribe();
    // Bound the lead of the producer so the fast reader is deterministic
    // even on busy CI hosts. Never advance the slow reader's cursor.
    let mut chunk = vec![b'x'; READ_SIZE];
    chunk[READ_SIZE - 2..].copy_from_slice(b"\r\n");
    for i in 0..STREAM / READ_SIZE {
        let start = i * READ_SIZE;
        chunk[..8].copy_from_slice(format!("{i:08}").as_bytes());
        events.send(Output::Bytes(chunk.clone())).await.unwrap();
        timeout(HELLO_TIMEOUT, revision.changed()).await??;
        let result = page(fast, start)?;
        assert_eq!(result.dropped, "0");
        assert_eq!(result.next, (start + READ_SIZE).to_string());
        assert_eq!(result.text.as_bytes(), chunk);
        if i % 128 == 0 {
            let info = timeout(
                HELLO_TIMEOUT,
                daemon.dispatch(Owner::Info {
                    session_id: session.id.clone(),
                }),
            )
            .await??;
            assert_eq!(info["pid"], 7);
            assert_eq!(
                info["oldest"],
                (start + READ_SIZE)
                    .saturating_sub(DEFAULT_CAPACITY)
                    .to_string()
            );
        }
    }
    let lag = page(slow, 0)?;
    assert_eq!(lag.dropped, (STREAM - DEFAULT_CAPACITY).to_string());
    assert_eq!(lag.start, lag.dropped);
    let timestamps = lag.timestamps.unwrap();
    assert_eq!(timestamps[0].start, lag.start);
    assert!(timestamps[0].unix_ms.is_some());
    assert_eq!(lag.end, STREAM.to_string());
    assert!(
        lag.text
            .starts_with(&format!("{:08}", (STREAM - DEFAULT_CAPACITY) / READ_SIZE))
    );

    drop(io);
    assert!(timeout(HELLO_TIMEOUT, task).await??.is_err());
    assert_eq!(session.info().viewers, 0);
    events.send(Output::Eof).await.unwrap();
    events.send(Output::Exited(0)).await.unwrap();
    drop(events);
    session.wait().await?;
    assert!(page(fast, STREAM)?.eof);
    Ok(())
}
