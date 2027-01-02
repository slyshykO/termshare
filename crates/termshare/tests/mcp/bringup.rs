//! A simulated board running as a raw PTY child. Record each action separately
//! from its echo, so repeated output cannot hide a second write.
use super::*;

pub(super) fn child() {
    crossterm::terminal::enable_raw_mode().unwrap();
    let mut commands = fs::File::create("commands").unwrap();
    let mut out = io::stdout().lock();
    write!(out, "board-ready> ").unwrap();
    out.flush().unwrap();
    let mut input = io::stdin().lock();
    loop {
        let mut line = Vec::new();
        if input.read_until(b'\r', &mut line).unwrap() == 0 {
            break;
        }
        commands.write_all(&line).unwrap();
        let cmd = std::str::from_utf8(&line).unwrap().trim_end();
        write!(out, "{cmd}\r\n").unwrap();
        let answer = match cmd {
            "dhcp" => "DHCP bound",
            "fetch" => "Bytes transferred",
            "missing" => "TFTP error",
            "login" => "login:",
            "panic" => "Kernel panic",
            "restart" => "U-Boot 2015",
            "silent" => "Starting kernel",
            _ => panic!("unexpected command {cmd:?}"),
        };
        write!(out, "{answer}").unwrap();
        if matches!(cmd, "dhcp" | "fetch" | "missing") {
            write!(out, "\r\nTest").unwrap();
            out.flush().unwrap();
            thread::sleep(Duration::from_millis(10));
            write!(out, "Board # ").unwrap();
        }
        out.flush().unwrap();
    }
}

pub(super) fn check(rt: &Runtime) {
    let exe = env::current_exe().unwrap();
    let id = rt.ok(&[
        "run",
        "--name",
        "uart",
        "--serial",
        "--detached",
        "--",
        exe.to_str().unwrap(),
        "--bringup-child",
    ]);
    until(|| rt.ok(&["log", "uart"]).contains("board-ready"));
    let mut a = Bridge::open(rt, true);
    let mut b = Bridge::open(rt, false);
    let aid = a.list()["bridge_id"].as_str().unwrap().to_owned();
    let bid = b.list()["bridge_id"].as_str().unwrap().to_owned();
    for bridge in [&aid, &bid] {
        rt.ok(&["share", &id, bridge]);
    }
    check_capacity(rt, &mut b, &id, &bid);
    rt.ok(&["give", &id, &aid, "--for", "60s", "--allow-detached"]);
    let initial = a.list();
    let cursor = &initial["sessions"][0]["end"];
    let lease = &initial["sessions"][0]["lease"]["lease_id"];
    let send = |seq: u32, text: &str| json!({"session_id":id,"lease_id":lease,"seq":seq,"text":text,"ending":"cr","literals":["TestBoard #","TFTP error"]});
    let mut dhcp = send(1, "dhcp");
    dhcp["max_bytes"] = json!(8);
    for (field, value) in [
        ("idle_ms", json!(100)),
        ("timeout_ms", json!(30001)),
        ("max_bytes", json!(1)),
        ("literals", json!([])),
        ("literals", json!([""])),
        ("literals", json!(["界".repeat(171)])),
        ("literals", json!(vec!["x"; 9])),
    ] {
        let mut invalid = dhcp.clone();
        invalid[field] = value;
        assert_eq!(
            a.call("send_and_wait", invalid)["error"]["code"],
            "invalid_argument"
        );
    }
    assert_eq!(
        b.call("send_and_wait", dhcp.clone())["error"]["code"],
        "write_denied"
    );
    assert_eq!(a.list()["sessions"][0]["lease"]["next_seq"], 1);
    assert!(fs::read(rt.0.path().join("commands")).unwrap().is_empty());

    let watch = b.begin(
        "wait_for_any",
        json!({"session_id":id,"cursor":cursor,"literals":["fail","DHCP bound"]}),
    );
    let first = a.begin("send_and_wait", dhcp.clone());
    let second = a.begin("send_and_wait", dhcp.clone());
    let mut receipt = None;
    for _ in 0..2 {
        let response = a.receive();
        assert!(response["id"] == first || response["id"] == second);
        let result = a.check("send_and_wait", &response);
        if result["error"]["code"] == "in_progress" {
            continue;
        }
        let data = &result["data"];
        assert_eq!(data["wait"]["matched_index"], 0, "{result}");
        assert_eq!(data["receipt"]["before"], *cursor);
        assert_eq!(data["output"]["has_more"], true);
        receipt = Some(data["receipt"].clone());
    }
    let receipt = receipt.unwrap();
    let hit = b.finish(watch, "wait_for_any");
    assert_eq!(hit["data"]["matched_index"], 1);
    // Simulate losing the response. Only observation may repeat.
    dhcp["include_timestamps"] = json!(true);
    let reply = a.call("send_and_wait", dhcp);
    assert_eq!(reply["data"]["receipt"], receipt);
    let replay = b.call(
        "read_output",
        json!({
            "session_id":id,"cursor":cursor,"max_bytes":8,"include_timestamps":true
        }),
    );
    assert_eq!(reply["data"]["output"]["timestamps"][0]["start"], *cursor);
    assert_eq!(reply["data"]["output"], replay["data"]);
    let next = &reply["data"]["output"]["next"];
    let rest = a.call("read_output", json!({"session_id":id,"cursor":next}));
    assert!(
        rest["data"]["text"]
            .as_str()
            .unwrap()
            .contains("TestBoard #")
    );
    assert_eq!(
        a.call("send_and_wait", send(1, "fetch"))["error"]["code"],
        "sequence_conflict"
    );
    let fetch = a.call("send_and_wait", send(2, "fetch"));
    assert!(fetch["data"]["output"].get("timestamps").is_none());
    assert!(
        fetch["data"]["output"]["text"]
            .as_str()
            .unwrap()
            .contains("Bytes transferred")
    );
    assert_eq!(
        a.call("send_and_wait", send(3, "missing"))["data"]["wait"]["matched_index"],
        1
    );

    for (i, cmd) in ["login", "panic", "restart", "silent"].iter().enumerate() {
        let mut action = send(i as u32 + 4, cmd);
        action["literals"] = json!(["login:", "Kernel panic", "U-Boot "]);
        if *cmd == "silent" {
            action["timeout_ms"] = json!(150);
        }
        let reply = a.call("send_and_wait", action);
        if *cmd == "silent" {
            assert_eq!(reply["data"]["wait"]["status"], "timeout");
            assert_eq!(reply["data"]["receipt"]["seq"], 7);
        } else {
            assert_eq!(reply["data"]["wait"]["matched_index"], i, "{reply}");
        }
    }
    let mut idle = send(8, "silent");
    idle.as_object_mut().unwrap().remove("literals");
    idle["idle_ms"] = json!(80);
    let pending = a.begin("send_and_wait", idle);
    until(|| {
        fs::read(rt.0.path().join("commands"))
            .unwrap()
            .ends_with(b"silent\rsilent\r")
    });
    rt.ok(&["take", &id]);
    let reply = a.finish(pending, "send_and_wait");
    assert_eq!(reply["data"]["wait"]["status"], "idle", "{reply}");
    let idle = json!({"session_id":id,"cursor":cursor,"idle_ms":30});
    assert_eq!(b.call("wait_for_idle", idle)["data"]["status"], "idle");
    assert_eq!(
        fs::read(rt.0.path().join("commands")).unwrap(),
        b"dhcp\rfetch\rmissing\rlogin\rpanic\rrestart\rsilent\rsilent\r"
    );
    rt.ok(&["give", &id, &aid, "--for", "1s", "--allow-detached"]);
    let mut action = send(1, "silent");
    action["lease_id"] = a.list()["sessions"][0]["lease"]["lease_id"].clone();
    action.as_object_mut().unwrap().remove("literals");
    action["idle_ms"] = json!(1200);
    let reply = a.call("send_and_wait", action);
    assert_eq!(reply["data"]["wait"]["status"], "idle", "{reply}");
    assert_eq!(reply["data"]["receipt"]["seq"], 1);
    assert!(a.list()["sessions"][0].get("lease").is_none());

    rt.ok(&["give", &id, &aid, "--for", "30s", "--allow-detached"]);
    let mut action = send(1, "restart");
    action["lease_id"] = a.list()["sessions"][0]["lease"]["lease_id"].clone();
    action["timeout_ms"] = json!(30000);
    let pending = a.begin("send_and_wait", action);
    until(|| {
        fs::read(rt.0.path().join("commands"))
            .unwrap()
            .ends_with(b"silent\rrestart\r")
    });
    rt.ok(&["revoke", &id, &aid]);
    rt.ok(&["share", &id, &aid, "--history"]);
    let reply = a.finish(pending, "send_and_wait");
    assert_eq!(reply["error"]["code"], "not_found", "{reply}");
    assert!(reply.get("data").is_none());
    assert_eq!(
        fs::read(rt.0.path().join("commands")).unwrap(),
        b"dhcp\rfetch\rmissing\rlogin\rpanic\rrestart\rsilent\rsilent\rsilent\rrestart\r"
    );
    rt.ok(&["stop", &id]);
    a.close();
    b.close();
}

fn check_capacity(rt: &Runtime, a: &mut Bridge, id: &str, bridge_id: &str) {
    rt.ok(&["give", id, bridge_id, "--for", "60s", "--allow-detached"]);
    let initial = a.list();
    let cursor = &initial["sessions"][0]["end"];
    let lease = &initial["sessions"][0]["lease"]["lease_id"];
    let dhcp =
        json!({"session_id":id,"lease_id":lease,"seq":1,"text":"dhcp","ending":"cr","idle_ms":10});
    // A fifth wait establishes that all four slots are occupied. A combined
    // call must then fail admission even with a valid lease and sequence.
    let mut waits = std::collections::HashMap::new();
    for i in 0..5 {
        let (tool, args) = if i % 2 == 0 {
            (
                "wait_for_idle",
                json!({"session_id":id,"cursor":cursor,"idle_ms":30000,"timeout_ms":30000}),
            )
        } else {
            (
                "wait_for_any",
                json!({"session_id":id,"cursor":cursor,"literals":["absent"],"timeout_ms":30000}),
            )
        };
        waits.insert(a.begin(tool, args), tool);
    }
    let refused = a.receive();
    let tool = waits.remove(&refused["id"].as_u64().unwrap()).unwrap();
    assert_eq!(a.check(tool, &refused)["error"]["code"], "busy");
    assert_eq!(a.call("send_and_wait", dhcp)["error"]["code"], "busy");
    assert_eq!(a.list()["sessions"][0]["lease"]["next_seq"], 1);
    assert!(fs::read(rt.0.path().join("commands")).unwrap().is_empty());
    rt.ok(&["revoke", id, bridge_id]);
    while !waits.is_empty() {
        let response = a.receive();
        let tool = waits.remove(&response["id"].as_u64().unwrap()).unwrap();
        assert_eq!(a.check(tool, &response)["error"]["code"], "not_found");
    }
    rt.ok(&["share", id, bridge_id]);
}
