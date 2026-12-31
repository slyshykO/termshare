use super::*;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[tokio::test]
async fn private_helper_starts_closed_and_stops_without_device_access() {
    let target = if cfg!(windows) {
        "COM99999"
    } else {
        "/dev/termshare-nonexistent"
    };
    let session = Handle::start_managed("closed".into(), target.into(), Settings::default())
        .await
        .unwrap();
    assert!(session.info().serial);
    assert!(!session.current().accepts_input());
    session.set_port(false).await.unwrap();
    session.request_stop();
    session.wait().await.unwrap();
    assert_eq!(session.info().state, "exited");
    assert_eq!(session.info().exit_code, Some(0));
    assert!(!session.info().incomplete);
    assert!(
        Handle::start_managed("bad".into(), "*".into(), Settings::default())
            .await
            .is_err()
    );
}

#[cfg(target_os = "linux")]
#[path = "../../../../../termshare-serial/tests/common/mod.rs"]
mod pty;

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_and_reopen_preserve_the_session_but_not_input_or_parser_state() -> Result<()> {
    use crate::{
        ipc::wire::{Action, Agent},
        mcp::types::{Ending as InputEnding, TextArgs},
    };
    use std::io::Write;
    use termshare_core::{
        ids::{BridgeId, Offset},
        policy::ShareOptions,
    };
    use termshare_serial_protocol::Ending;

    let (mut device, target) = pty::pair();
    let session = Handle::start_managed(
        "uart".into(),
        target.clone(),
        Settings {
            enter: Ending::Crlf,
            echo: true,
            ..Settings::default()
        },
    )
    .await?;
    let original = session.info();
    let mut controller = session.attach(false)?;
    let viewer = session.attach(true)?;
    let bridge = BridgeId::random();
    session.share(
        bridge,
        ShareOptions {
            history: true,
            screen: true,
        },
    )?;
    let grant = session.grant(bridge)?;
    let give = || session.give(bridge, Duration::from_secs(30), false);
    assert!(give().is_err());
    session.set_port(true).await?;
    controller.resize(93, 27).await?;
    viewer.resize(50, 25).await?;
    assert_eq!((session.info().cols, session.info().rows), (93, 27));
    let observe = |cursor, needle: &'static str| {
        session.observe(move |core| {
            core.wait_for(grant, Offset(cursor), needle, Duration::from_secs(3))
        })
    };
    device.write_all(b"ready\x1b[6n")?;
    assert_eq!(observe(0, "ready").await?.status, "matched");
    give()?;
    let lease_id = session.visible(bridge).unwrap().lease.unwrap().lease_id;
    for (seq, ending, expected) in [
        (1, InputEnding::None, b"x".as_slice()),
        (2, InputEnding::Cr, b"x\r\n"),
        (3, InputEnding::Lf, b"x\n"),
        (4, InputEnding::Crlf, b"x\r\n\n"),
    ] {
        let request = || {
            Agent::SendInput(TextArgs {
                session_id: session.id.clone(),
                lease_id: lease_id.clone(),
                seq,
                text: "x".into(),
                ending,
            })
        };
        let receipt = session.write(grant, request()).await?;
        assert_eq!(receipt.written_bytes, expected.len());
        assert_eq!(session.write(grant, request()).await?, receipt);
        pty::expect(&mut device, expected);
    }
    let expected = "readyxx\r\nx\nx\r\n\nbo";
    device.write_all(b"bo\x1b]52;c;")?;
    assert_eq!(observe(0, expected).await?.status, "matched");
    let old_generation = controller.input_status().generation;
    let attachment = controller.id;
    let paste = |generation| Action::Paste {
        attachment_id: attachment.to_string(),
        generation,
        text: "!".into(),
    };
    let mut pending = Box::pin(observe(0, "boot"));
    assert!(futures_util::poll!(&mut pending).is_pending());
    session.set_port(false).await?;
    assert_eq!(pending.await?.status, "gap");
    assert_eq!(session.info().state, "running");
    assert_eq!(session.info().viewers, 2);
    assert!(session.info().input.holder.is_none());
    assert!(give().is_err());
    assert!(
        controller
            .input(paste(controller.input_status().generation))
            .await
            .is_err()
    );
    let page = session.page(None, Some("0".into()))?;
    assert_eq!(page.text, expected);
    assert!(!page.eof);
    let external = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&target)?;
    drop(external);
    session.set_port(true).await?;
    assert_eq!(session.grant(bridge)?, grant);
    assert_eq!(session.info().pid, original.pid);
    assert_eq!(session.id, original.session_id);
    assert!(controller.input(paste(old_generation)).await.is_err());
    device.write_all(b"ot")?;
    assert_eq!(
        observe(expected.len() as u64, "ot").await?.status,
        "matched"
    );
    assert_eq!(observe(0, "boot").await?.status, "gap");
    assert_eq!(session.screen(grant)?.text.trim(), "ot");
    assert_eq!(controller.snapshot().screen.contents(), "ot");
    assert_eq!(
        session.page(None, Some("0".into()))?.text,
        format!("{expected}ot")
    );
    controller
        .input(paste(controller.input_status().generation))
        .await?;
    pty::expect(&mut device, b"!");
    give()?;
    let mut changes = session.revision.subscribe();
    drop(device);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            changes.changed().await.unwrap();
            if session.current().port.as_ref().unwrap().state == PortState::Disconnected {
                break;
            }
        }
    })
    .await?;
    assert_eq!(session.info().state, "running");
    assert!(session.info().input.holder.is_none());
    assert!(give().is_err());
    session.request_stop();
    session.wait().await?;
    assert_eq!(session.info().state, "exited");
    assert!(session.page(None, Some("0".into()))?.eof);
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stop_reaps_an_open_helper_even_if_it_cannot_read_parent_eof() -> Result<()> {
    use rustix::process::{Pid, Signal, kill_process, test_kill_process};
    for stalled in [false, true] {
        let (device, target) = pty::pair();
        let session =
            Handle::start_managed("stop".into(), target.clone(), Settings::default()).await?;
        session.set_port(true).await?;
        let pid = Pid::from_raw(session.info().pid as i32).unwrap();
        if stalled {
            kill_process(pid, Signal::STOP)?;
        }
        session.request_stop();
        session.wait().await?;
        assert_eq!(test_kill_process(pid), Err(rustix::io::Errno::SRCH));
        assert_eq!(session.info().incomplete, stalled);
        assert_eq!(
            session.info().state,
            if stalled { "failed" } else { "exited" }
        );
        // Linux keeps a PTY slave's TIOCEXCL flag after SIGKILL while
        // the master exists. HUP proves the last slave handle is gone.
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut fds = [PollFd::new(&device, PollFlags::IN)];
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 1,
                tv_nsec: 0,
            }),
        )?;
        assert!(fds[0].revents().contains(PollFlags::HUP));
        if !stalled {
            let _released = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&target)?;
        }
    }
    Ok(())
}
