//! Script the owner endpoint to exercise faults a healthy daemon cannot reproduce.
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    thread,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Client, TIMEOUT};

const SESSION: &str = "10000000-aaaa-4000-8000-000000000001";
const BRIDGE: &str = "20000000-aaaa-4000-8000-000000000002";

fn request(io: &mut UnixStream) -> Result<Value> {
    let mut len = [0; 4];
    io.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= 4096);
    let mut body = vec![0; len];
    io.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

fn reply(io: &mut UnixStream, req: &Value, value: Value) -> Result<()> {
    frame(io, json!({"v":1, "id":req["id"], "ok":value}))
}

fn frame(io: &mut UnixStream, value: Value) -> Result<()> {
    let body = serde_json::to_vec(&value)?;
    io.write_all(&(body.len() as u32).to_be_bytes())?;
    io.write_all(&body)?;
    Ok(())
}

fn accept(listener: &UnixListener) -> Result<UnixStream> {
    let start = Instant::now();
    let mut io = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && start.elapsed() < TIMEOUT => {
                thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    };
    io.set_nonblocking(false)?;
    io.set_read_timeout(Some(TIMEOUT))?;
    io.set_write_timeout(Some(TIMEOUT))?;
    let hello = request(&mut io)?;
    ensure!(hello["op"] == "hello");
    reply(&mut io, &hello, json!({"pid":1}))?;
    Ok(io)
}

fn snapshot(io: &mut UnixStream, check: bool, leased: bool) -> Result<()> {
    let req = request(io)?;
    let holder = leased.then_some(BRIDGE);
    let info = json!({
        "session_id": SESSION, "name":"board", "pid":42, "state":"running", "rows":24,
        "cols":80, "serial":true, "oldest":"0", "end":"0", "incomplete":false,
        "viewers":1, "shared":true, "writer":holder.unwrap_or("human"),
        "input":{"holder":holder, "remaining_secs":if leased {60} else {0},
                 "in_flight":false, "uncertain":false, "generation":u64::from(leased)}
    });
    if check {
        ensure!(
            req["op"] == "info" && req["args"]["session_id"] == SESSION,
            "{req}"
        );
        reply(io, &req, info)?;
    } else {
        ensure!(req["op"] == "list", "{req}");
        reply(io, &req, json!([info]))?;
    }
    let req = request(io)?;
    ensure!(req["op"] == "ping", "{req}");
    reply(io, &req, json!({"protocol":1}))?;
    let req = request(io)?;
    ensure!(req["op"] == "agents", "{req}");
    reply(
        io,
        &req,
        json!([{
            "bridge_id":BRIDGE, "label":"codex", "age_secs":1,
            "grants":[{"session_id":SESSION, "name":"board", "history":false, "screen":false,
                       "remaining_ms":leased.then_some(60000)}]
        }]),
    )
}

fn endpoint() -> Result<(tempfile::TempDir, UnixListener)> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("runtime");
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let record = dir.join("owner.json");
    fs::write(
        &record,
        json!({"pid":1, "instance":"0".repeat(32), "token":"fixture"}).to_string(),
    )?;
    fs::set_permissions(record, fs::Permissions::from_mode(0o600))?;
    let path = dir.join("owner.sock");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;

    Ok((root, listener))
}

pub fn lost_reply_and_slow_refresh() -> Result<()> {
    let (root, listener) = endpoint()?;
    let mut panel = Client::open(root.path(), &["ui"])?;
    let mut io = accept(&listener)?;
    snapshot(&mut io, false, false)?;
    panel.wait("Observe")?;
    panel.wait("unsupported")?;
    panel.input.write_all(b"p")?;
    panel.wait("Port controls unsupported")?;
    panel.input.write_all(b"g")?;
    panel.wait_confirmation("Give input for 60s")?;
    panel.input.write_all(b"yy")?;
    // Complete the periodic refresh pending during the countdown.
    snapshot(&mut io, false, false)?;
    snapshot(&mut io, true, false)?;
    let give = request(&mut io)?;
    ensure!(
        give["op"] == "give"
            && give["args"]
                == json!({
                    "session_id":SESSION, "bridge_id":BRIDGE, "ttl_ms":60000, "allow_detached":false
                }),
        "{give}"
    );
    drop(io); // The operation took effect, but the acknowledgement was lost.
    let mut slow = accept(&listener)?;
    snapshot(&mut slow, false, true)?;
    panel.wait("No automatic retry")?;
    panel.wait("Input")?;
    let refresh = request(&mut slow)?;
    ensure!(
        refresh["op"] == "list",
        "unexpected resubmission: {refresh}"
    );
    // Hold the list reply indefinitely. Take must use another connection.
    panel.input.write_all(b"t")?;
    let mut takeover = accept(&listener)?;
    let take = request(&mut takeover)?;
    ensure!(take["op"] == "take" && take["args"]["session_id"] == SESSION);
    reply(
        &mut takeover,
        &take,
        json!({"holder":null, "remaining_secs":0,
        "in_flight":false, "uncertain":false, "generation":1}),
    )?;
    let mut fresh = accept(&listener)?;
    snapshot(&mut fresh, false, false)?;
    panel.wait("Human control confirmed")?;

    // A new give has been sent. Its reply can arrive after the takeover.
    panel.input.write_all(b"g")?;
    panel.wait_confirmation("Give input for 60s")?;
    panel.input.write_all(b"y")?;
    // Complete the periodic refresh pending during the countdown.
    snapshot(&mut fresh, false, false)?;
    snapshot(&mut fresh, true, false)?;
    let give = request(&mut fresh)?;
    ensure!(give["op"] == "give");
    panel.input.write_all(b"t")?;
    let mut takeover = accept(&listener)?;
    let take = request(&mut takeover)?;
    ensure!(take["op"] == "take");
    reply(
        &mut takeover,
        &take,
        json!({"holder":null, "remaining_secs":0,
        "in_flight":false, "uncertain":false, "generation":1}),
    )?;
    reply(&mut fresh, &give, Value::Null)?;
    let mut latest = accept(&listener)?;
    snapshot(&mut latest, false, true)?;
    panel.wait("Bridge still holds input")?;
    panel.input.write_all(b"q")?;
    panel.finish(true)
}

fn display(io: &mut UnixStream, text: &str, part: u8, parts: u8) -> Result<()> {
    frame(
        io,
        json!({
            "v":1, "attachment_id":"original", "event":"snapshot", "revision":"5", "end":"1",
            "cols":80, "rows":24, "part":part, "parts":parts, "data":text
        }),
    )
}

fn controller(root: &tempfile::TempDir, listener: &UnixListener) -> Result<(Client, UnixStream)> {
    let mut panel = Client::open(root.path(), &["attach", "board"])?;
    let mut io = accept(listener)?;
    let attach = request(&mut io)?;
    ensure!(attach["op"] == "attach");
    reply(
        &mut io,
        &attach,
        json!({"session_id":SESSION, "attachment_id":"original"}),
    )?;
    display(&mut io, "initial", 1, 1)?;
    // Interrupt an incomplete update. The new baseline must start from scratch.
    display(&mut io, "old-part", 1, 2)?;
    panel.wait("initial")?;
    panel.input.write_all(b"\x1dm")?;
    panel.wait("Pinned session")?;
    Ok((panel, io))
}

pub fn covered_attachment() -> Result<()> {
    let (root, listener) = endpoint()?;
    let (mut panel, mut io) = controller(&root, &listener)?;
    let mut owner = accept(&listener)?;
    snapshot(&mut owner, true, true)?;
    panel.wait(BRIDGE)?;
    // Stall the next owner read while sending much more than a socket buffer.
    let refresh = request(&mut owner)?;
    ensure!(refresh["op"] == "info" && refresh["args"]["session_id"] == SESSION);
    let busy = "covered-output".repeat(8000);
    for _ in 0..32 {
        display(&mut io, &busy, 1, 1)?;
    }
    panel.input.write_all(b"t")?;
    let take = request(&mut io)?;
    ensure!(take["op"] == "take" && take["args"]["attachment_id"] == "original");
    reply(
        &mut io,
        &take,
        json!({"holder":null, "remaining_secs":0,
           "in_flight":false, "uncertain":false, "generation":2}),
    )?;
    // The next management connection fails. The controller must survive.
    drop(accept(&listener)?);
    panel.wait("STALE")?;
    panel.input.write_all(b"q")?;
    let resync = request(&mut io)?;
    ensure!(resync["op"] == "resync" && resync["args"]["attachment_id"] == "original");
    display(&mut io, "before-ack", 1, 1)?;
    reply(&mut io, &resync, Value::Null)?;
    display(&mut io, "fresh-", 1, 2)?;
    panel.wait("Restoring session")?;
    panel.input.write_all(b"\r\x03\x1b[200~hidden\x1b[201~")?;
    // No write or partial paint before the final part.
    io.set_read_timeout(Some(std::time::Duration::from_millis(100)))?;
    let err = io.read(&mut [0]).unwrap_err();
    ensure!(matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    io.set_read_timeout(Some(TIMEOUT))?;
    display(&mut io, "screen", 2, 2)?;
    panel.wait("fresh-screen")?;
    panel.wait("CONTROL")?;
    panel.input.write_all(b"\x1dd")?;
    let detach = request(&mut io)?;
    ensure!(detach["op"] == "detach" && detach["args"]["attachment_id"] == "original");
    reply(&mut io, &detach, Value::Null)?;
    panel.finish(true)?;
    for private in ["old-part", "covered-output", "before-ack"] {
        panel.assert_absent(private)?;
    }

    // Each aborted visit can leave an unaccepted management connection.
    // Use a fresh listener for the next controller.
    let (root, listener) = endpoint()?;
    let (mut panel, mut io) = controller(&root, &listener).context("late diff controller")?;
    // A diff cannot use the baseline from before the manager opened.
    panel.input.write_all(b"q")?;
    let resync = request(&mut io)?;
    ensure!(resync["op"] == "resync");
    reply(&mut io, &resync, Value::Null)?;
    frame(
        &mut io,
        json!({
            "v":1, "attachment_id":"original", "event":"diff", "revision":"6", "base":"5",
            "end":"2","cols":80, "rows":24, "part":1, "parts":1, "data":"late-diff"
        }),
    )?;
    panel.wait("invalid restore snapshot")?;
    panel.finish(false)?;
    panel.assert_absent("late-diff")?;

    // An acknowledged resync with no complete snapshot must time out
    // even while terminal input is pending. No request may follow it.
    let (root, listener) = endpoint()?;
    let (mut panel, mut io) = controller(&root, &listener).context("restore timeout controller")?;
    panel.input.write_all(b"q")?;
    let resync = request(&mut io)?;
    ensure!(resync["op"] == "resync");
    reply(&mut io, &resync, Value::Null)?;
    display(&mut io, "partial", 1, 2)?;
    panel.input.write_all(b"\r\x03q")?;
    panel.wait("timed out restoring attachment")?;
    panel.finish(false)?;
    ensure!(io.read(&mut [0])? == 0);
    panel.assert_absent("partial")
}

pub fn legacy_daemon_rejects_serial_locally() -> Result<()> {
    let (root, listener) = endpoint()?;
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_termshare"))
        .env("TERMSHARE_RUNTIME_DIR", root.path().join("runtime"))
        .args(["serial", "close", "fixture", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let mut io = accept(&listener)?;
    let ping = request(&mut io)?;
    ensure!(ping["op"] == "ping");
    reply(&mut io, &ping, json!({"pid":1, "protocol":1, "sessions":1}))?;
    ensure!(
        io.read(&mut [0])? == 0,
        "a serial command reached a legacy daemon"
    );
    let result = child.wait_with_output()?;
    ensure!(!result.status.success());
    let error: Value = serde_json::from_slice(&result.stdout)?;
    ensure!(error["error"]["code"] == "unsupported_operation");
    Ok(())
}
