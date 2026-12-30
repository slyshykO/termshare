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

use anyhow::{Result, ensure};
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
    let body = serde_json::to_vec(&json!({"v":1, "id":req["id"], "ok":value}))?;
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

pub fn lost_reply_and_slow_refresh() -> Result<()> {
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

    let mut panel = Client::open(root.path(), &["ui"])?;
    let mut io = accept(&listener)?;
    snapshot(&mut io, false, false)?;
    panel.wait("Observe")?;
    panel.input.write_all(b"g")?;
    panel.wait("Give input for 60s")?;
    panel.input.write_all(b"yy")?;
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
    panel.wait("Give input for 60s")?;
    panel.input.write_all(b"y")?;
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
