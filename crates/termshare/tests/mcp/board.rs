//! Opt-in hardware check only. Never probe arbitrary serial ports during CI.
use super::*;
use client::Client;

fn attach(rt: &Runtime) -> Client {
    let mut client = Client::open(rt.0.path(), &["attach", "uart"]).unwrap();
    client.wait("CONTROL").unwrap();
    client
}

fn detach(mut client: Client) {
    client.input.write_all(b"\x1dd").unwrap();
    client.finish(true).unwrap();
}

fn visit_manager(client: &mut Client, id: &str) {
    client.input.write_all(b"\x1dm").unwrap();
    client.wait("Pinned session").unwrap();
    client.wait(id).unwrap();
    client.input.write_all(b"?").unwrap();
    client.wait("Manager help").unwrap();
    client.input.write_all(b"q").unwrap();
    client.wait("AGENT").unwrap();
}

fn pair(rt: &Runtime, mcp: &mut Bridge) -> String {
    let list = mcp.list();
    assert_eq!(list["sessions"], json!([]));
    let bridge = list["bridge_id"].as_str().unwrap();
    rt.ok(&["share", "uart", bridge]);
    bridge.to_owned()
}

fn wait(mcp: &mut Bridge, id: &str, receipt: &Value, literal: &str) -> String {
    let before = &receipt["data"]["before"];
    assert!(before.is_string(), "{receipt}");
    let args = json!({"session_id":id,"cursor":before,"literal":literal,"timeout_ms":5000});
    let result = mcp.call("wait_for", args);
    let page = mcp.call("read_output", json!({"session_id":id,"cursor":before}));
    assert_eq!(
        result["data"]["status"], "matched",
        "Expected {literal:?}, got {page}"
    );
    page["data"]["text"].as_str().unwrap().to_owned()
}

pub(super) fn run(port: &str) {
    assert!(!port.is_empty() && !port.starts_with('-'));
    let rt = Runtime(tempfile::tempdir().unwrap());
    rt.ok(&["daemon", "start"]);
    let client = if cfg!(windows) { "plink.exe" } else { "plink" };
    let launch = [
        "run",
        "--name",
        "uart",
        "--serial",
        "--detached",
        "--",
        client,
        "-batch",
        "-serial",
        port,
        "-sercfg",
        "115200,8,n,1,N",
    ];
    let id = rt.ok(&launch);
    let pid = rt.info()["pid"].clone();
    let mut first = attach(&rt);
    // Synchronize even if an interrupted prior run left a pending key probe.
    first.input.write_all(b"\r\rcount\r").unwrap();
    first.wait("count=").unwrap();
    let mut original = Bridge::open(&rt, true);
    let old = pair(&rt, &mut original);
    rt.ok(&["give", "uart", &old, "--for", "30s"]);
    let lease = original.list()["sessions"][0]["lease"]["lease_id"].clone();
    let arm = original.call(
        "send_input",
        json!({"session_id":id,"lease_id":lease,"seq":1,"text":"key","ending":"cr"}),
    );
    wait(&mut original, &id, &arm, "key>");
    detach(first);
    until(|| rt.info()["viewers"] == 0 && rt.info()["writer"].is_null());
    original.close();
    until(|| rt.agents() == json!([]));

    let mut human = attach(&rt);
    human.resize(88, 24).unwrap();
    until(|| rt.info()["cols"] == 88);
    let mut mcp = Bridge::open(&rt, true);
    let mut observer = Bridge::open(&rt, false);
    let bridge = pair(&rt, &mut mcp);
    assert_ne!(bridge, old);
    let other = pair(&rt, &mut observer);
    assert_eq!(rt.info()["pid"], pid);
    rt.ok(&["give", "uart", &bridge, "--for", "30s"]);
    human.wait("AGENT").unwrap();
    // The fixture's next-byte probe is still armed across this visit.
    visit_manager(&mut human, &id);
    let session = mcp.list()["sessions"][0].clone();
    assert_eq!(session["session_id"], id);
    let lease = &session["lease"]["lease_id"];
    let command = |seq: u32, text: &str| json!({"session_id":id,"lease_id":lease,"seq":seq,"text":text,"ending":"cr"});
    let space = json!({"session_id":id,"lease_id":lease,"seq":1,"key":"Space"});
    if cfg!(windows) {
        let mut interrupt = space.clone();
        interrupt["key"] = json!("CtrlC");
        assert_eq!(
            mcp.call("send_key", interrupt)["error"]["code"],
            "invalid_argument"
        );
    }
    let receipt = mcp.call("send_key", space.clone());
    assert_eq!(receipt["data"]["written_bytes"], 1, "{receipt}");
    wait(&mut mcp, &id, &receipt, "byte=20");
    wait(&mut observer, &id, &receipt, "byte=20");
    human.wait("byte=20").unwrap();
    println!("Space was the first byte after reconnect, resize, bridge restart and menu use.");
    let count = |mcp: &mut Bridge, seq| {
        let receipt = mcp.call("send_input", command(seq, "count"));
        let text = wait(mcp, &id, &receipt, "\n");
        text.lines()
            .find_map(|s| s.trim().strip_prefix("count=")?.parse::<u32>().ok())
            .unwrap_or_else(|| panic!("Invalid count response {text:?}"))
    };
    let initial = count(&mut mcp, 2);
    visit_manager(&mut human, &id);
    assert_eq!(count(&mut mcp, 3), initial, "menu changed the ping count");
    assert_eq!(rt.info()["pid"], pid);
    let token = uuid::Uuid::new_v4().simple().to_string();
    let ping = format!("ping {token}");
    let args = command(4, &ping);
    let receipt = mcp.call("send_input", args.clone());
    assert_eq!(
        receipt["data"]["written_bytes"],
        ping.len() + 1,
        "{receipt}"
    );
    let expected = format!("pong {token} count={}", initial + 1);
    wait(&mut mcp, &id, &receipt, &expected);
    wait(&mut observer, &id, &receipt, &expected);
    human.wait(&expected).unwrap();
    // Deliberately replay this already acknowledged sequence. The board
    // counter independently verifies whether the second call wrote bytes.
    assert_eq!(mcp.call("send_input", args), receipt);
    assert_eq!(count(&mut mcp, 5), initial + 1);
    println!("Board confirmed {expected}. The duplicate returned the same receipt and count.");
    // Keep a byte probe armed through shutdown and the next Plink startup.
    let receipt = mcp.call("send_input", command(6, "key"));
    wait(&mut mcp, &id, &receipt, "key>");
    human.input.write_all(b"\x1dt").unwrap();
    human.wait("Input reclaimed").unwrap();
    assert!(mcp.list()["sessions"][0].get("lease").is_none());
    assert_eq!(
        mcp.call("send_key", space)["error"]["code"],
        "lease_expired"
    );
    detach(human);
    rt.ok(&["revoke", "uart", &bridge]);
    rt.ok(&["revoke", "uart", &other]);
    mcp.close();
    observer.close();
    rt.ok(&["stop", "uart"]);
    let reopened = rt.ok(&launch);
    assert_ne!(id, reopened);
    let mut human = attach(&rt);
    human.input.write_all(b"\r").unwrap();
    human.wait("byte=0d").unwrap();
    human.input.write_all(b"count\r").unwrap();
    human.wait(&format!("count={}", initial + 1)).unwrap();
    // Probe Ctrl+C last. A processed console may interrupt Plink itself.
    human.input.write_all(b"key\r").unwrap();
    human.wait("key>").unwrap();
    human.input.write_all(b"\x03").unwrap();
    until(|| rt.info()["state"] == "exited" || rt.ok(&["log", "uart"]).contains("byte=03"));
    if rt.ok(&["log", "uart"]).contains("byte=03") {
        println!("Ctrl+C reached the fixture as 0x03.");
        detach(human);
    } else {
        println!("Ctrl+C interrupted the serial client. No ETX confirmed.");
        // A probe can remain armed across Plink exits. Leave the fixture
        // accepting line commands again for the next manual test.
        rt.ok(&["stop", "uart"]);
        rt.ok(&launch);
        let mut reset = attach(&rt);
        reset.input.write_all(b"\rcount\r").unwrap();
        reset.wait(&format!("count={}", initial + 1)).unwrap();
        detach(reset);
    }
    rt.ok(&["stop", "uart"]);
    println!("Takeover and immediate reopen passed. First byte was Enter (0x0d). Port released.");
}

// EOF exits the independent monitor without sending payload to the fixture.
fn external(port: &str, available: bool) {
    let mut child = Command::new(helper::helper_path())
        .args(["--port", port])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("external monitor did not exit");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let result = child.wait_with_output().unwrap();
    let message = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.success(), available, "{message}");
    if available {
        assert!(message.starts_with("Connected to "), "{message}");
    } else {
        assert!(message.contains("opening "), "{message}");
    }
}

pub(super) fn managed(port: &str) {
    assert!(!port.is_empty() && !port.starts_with('-') && !port.contains(['*', '?']));
    let rt = Runtime(tempfile::tempdir().unwrap());
    rt.start_managed_daemon();
    let id = rt.ok(&[
        "serial",
        "start",
        "--name",
        "uart",
        "--port",
        port,
        "--detached",
    ]);
    let status = || rt.json(&["serial", "status", &id, "--json"]);
    let initial = status();
    println!(
        "Managed fixture on {} {} at 115200 8N1: {}",
        env::consts::OS,
        env::consts::ARCH,
        initial["identity"]
    );
    external(port, false);
    let mut human = attach(&rt);
    human.input.write_all(b"\r\rcount\r").unwrap();
    human.wait("count=").unwrap();
    let mut agent = Bridge::open(&rt, true);
    let mut observer = Bridge::open(&rt, false);
    let bridge = pair(&rt, &mut agent);
    assert_ne!(pair(&rt, &mut observer), bridge);
    let grant = rt.json(&["serial", "grant", &id, &bridge, "--for", "120s", "--json"]);
    let query = json!({"session_id":id});
    let control =
        agent.call("serial_status", query.clone())["data"]["control"]["control_id"].clone();
    assert!(control.is_string());
    assert_eq!(control, grant["control"]["control_id"]);
    assert!(
        observer.call("serial_status", query.clone())["data"]
            .get("control")
            .is_none()
    );
    let change = |revision: &str| json!({"session_id":id,"control_id":control,"expected_revision":revision,"request_id":uuid::Uuid::new_v4()});
    let close = change("2");
    assert_eq!(
        observer.call("serial_close", close.clone())["error"]["code"],
        "control_denied"
    );
    let give = |mcp: &mut Bridge| {
        rt.ok(&["give", &id, &bridge, "--for", "60s"]);
        mcp.list()["sessions"][0]["lease"]["lease_id"].clone()
    };
    let old = give(&mut agent);
    let arm = agent.call(
        "send_input",
        json!({"session_id":id,"lease_id":old,"seq":1,"text":"key","ending":"cr"}),
    );
    wait(&mut agent, &id, &arm, "key>");
    wait(&mut observer, &id, &arm, "key>");
    visit_manager(&mut human, &id);

    let closed = agent.call("serial_close", close.clone());
    assert_eq!(closed["data"]["changed"], true, "{closed}");
    assert_eq!(closed["data"]["revision"], "4");
    assert_eq!(agent.call("serial_close", close.clone()), closed);
    assert_eq!(
        observer.call("serial_status", query.clone())["data"]["state"],
        "closed"
    );
    assert_eq!(status()["revision"], "4");
    let stale = json!({"session_id":id,"lease_id":old,"seq":2,"key":"Enter"});
    assert_eq!(
        agent.call("send_key", stale.clone())["error"]["code"],
        "port_closed"
    );
    external(port, true);

    let opened = agent.call("serial_open", change("4"));
    assert_eq!(opened["data"]["revision"], "6", "{opened}");
    assert_eq!(agent.call("serial_close", close), closed);
    let current = status();
    assert_eq!(current["session_id"], id);
    assert_eq!(current["pid"], initial["pid"]);
    assert_eq!(current["controller_attached"], true);
    assert_eq!(current["state"], "open");
    assert_eq!(current["revision"], "6");
    assert_eq!(
        agent.call("send_key", stale)["error"]["code"],
        "lease_expired"
    );
    let lease = give(&mut agent);
    assert_ne!(lease, old);
    let space = agent.call(
        "send_key",
        json!({"session_id":id,"lease_id":lease,"seq":1,"key":"Space"}),
    );
    assert_eq!(space["data"]["written_bytes"], 1, "{space}");
    wait(&mut agent, &id, &space, "byte=20");
    wait(&mut observer, &id, &space, "byte=20");
    human.wait("byte=20").unwrap();
    detach(human);
    rt.ok(&["stop", &id]);
    external(port, true);
    agent.close();
    observer.close();
    println!(
        "Exclusive open, duplicate close, external access, first Space and immediate reuse passed. Unplug and DTR/RTS require separate checks."
    );
}
