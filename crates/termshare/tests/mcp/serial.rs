//! Real stdio bridges, daemon and managed helper on an isolated virtual UART.
use super::*;
use uuid::Uuid;

fn change(id: &str, control: &Value, revision: &str) -> Value {
    json!({"session_id":id, "control_id":control, "request_id":Uuid::new_v4(), "expected_revision":revision})
}

pub(super) fn check() {
    let rt = Runtime(tempfile::tempdir().unwrap());
    rt.start_managed_daemon();
    let (mut device, target) = pty::pair();
    let id = rt.ok(&[
        "serial",
        "start",
        "--name",
        "uart",
        "--port",
        &target,
        "--detached",
    ]);
    let mut controller = client::Client::open(rt.0.path(), &["attach", &id]).unwrap();
    controller.wait("CONTROL").unwrap();
    device.write_all(b"private").unwrap();
    controller.wait("private").unwrap();
    let owner = || rt.json(&["serial", "status", &id, "--json"]);
    let original = owner();
    let status = json!({"session_id":id});
    let mut a = Bridge::open(&rt, false);
    let mut b = Bridge::open(&rt, true);
    let aid = a.list()["bridge_id"].as_str().unwrap().to_owned();
    let bid = b.list()["bridge_id"].as_str().unwrap().to_owned();
    assert_ne!(aid, bid);
    let invalid = change(&id, &json!(Uuid::new_v4()), "2");
    assert_eq!(
        a.call("serial_close", invalid.clone())["error"]["code"],
        "not_found"
    );
    for bridge in [&aid, &bid] {
        rt.ok(&["share", &id, bridge]);
    }
    let public = json!({"state":"open","revision":"2","stream_start":"7","input_available":false,"uncertain_write":false});
    assert_eq!(a.call("serial_status", status.clone())["data"], public);
    assert_eq!(
        b.call("serial_open", invalid.clone())["error"]["code"],
        "control_denied"
    );
    for bad in ["01", "18446744073709551616", "+2"] {
        let mut args = invalid.clone();
        args["expected_revision"] = json!(bad);
        assert_eq!(
            b.call("serial_close", args)["error"]["code"],
            "invalid_argument"
        );
    }
    rt.ok(&["give", &id, &bid, "--for", "60s"]);
    assert_eq!(
        b.call("serial_status", status.clone())["data"]["input_available"],
        true
    );
    assert_eq!(
        b.call("serial_close", invalid.clone())["error"]["code"],
        "control_denied"
    );
    let grant = |bridge: &str, ttl: &str| {
        rt.json(&["serial", "grant", &id, bridge, "--for", ttl, "--json"])["control"]["control_id"]
            .clone()
    };
    let mut panel = client::Client::open(rt.0.path(), &["ui"]).unwrap();
    panel.wait(&id).unwrap();
    panel.input.write_all(b"p").unwrap();
    panel.wait("revision 2").unwrap();
    let first = grant(&aid, "120s");
    let first_close = change(&id, &first, "2");
    let view = a.call("serial_status", status.clone());
    assert_eq!(view["data"]["control"]["control_id"], first);
    assert_eq!(view["data"]["input_available"], false);
    assert!(
        b.call("serial_status", status.clone())["data"]
            .get("control")
            .is_none()
    );
    assert_eq!(
        b.call("serial_close", first_close.clone())["error"]["code"],
        "control_denied"
    );
    assert_eq!(
        a.call("serial_close", first_close.clone())["error"]["code"],
        "busy"
    );
    rt.ok(&["take", &id]);
    assert_eq!(
        a.call("serial_close", first_close)["error"]["code"],
        "control_denied"
    );
    assert_eq!(owner()["revision"], "2");

    let control = grant(&aid, "120s");
    let no_lease = json!({"session_id":id,"lease_id":Uuid::new_v4(),"seq":1,"key":"Space"});
    assert_eq!(
        a.call("send_key", no_lease)["error"]["code"],
        "lease_expired"
    );
    rt.ok(&["give", &id, &aid, "--for", "60s"]);
    let lease = a.list()["sessions"][0]["lease"]["lease_id"].clone();
    let combined = json!({"session_id":id,"lease_id":lease,"seq":1,"text":"X","ending":"none","literals":["never"],"timeout_ms":10000});
    let send = a.begin("send_and_wait", combined.clone());
    pty::expect(&mut device, b"X");
    let close = change(&id, &control, "2");
    let one = a.begin("serial_close", close.clone());
    let two = a.begin("serial_close", close.clone());
    let mut completed = 0;
    let mut interrupted = false;
    let closed = json!({"state":"closed","revision":"4","changed":true,"uncertain_write":false});
    for _ in 0..3 {
        let response = a.receive();
        if response["id"] == send {
            let result = a.check("send_and_wait", &response);
            assert_eq!(result["data"]["receipt"]["written_bytes"], 1, "{result}");
            assert_eq!(result["data"]["wait"]["status"], "gap");
            interrupted = true;
        } else {
            assert!(response["id"] == one || response["id"] == two);
            let result = a.check("serial_close", &response);
            if result["error"]["code"] != "in_progress" {
                assert_eq!(result["data"], closed, "{result}");
                completed += 1;
            }
        }
    }
    assert!(interrupted && completed >= 1);
    assert_eq!(a.call("serial_close", close.clone())["data"], closed);
    assert_eq!(
        a.call("serial_open", close.clone())["error"]["code"],
        "request_conflict"
    );
    let mut conflict = close.clone();
    conflict["expected_revision"] = json!("4");
    assert_eq!(
        a.call("serial_close", conflict)["error"]["code"],
        "request_conflict"
    );
    assert_eq!(
        a.call("serial_close", change(&id, &control, "2"))["error"]["code"],
        "revision_conflict"
    );
    assert_eq!(
        a.call("serial_close", change(&id, &control, "4"))["data"]["changed"],
        false
    );
    let snapshot = a.call("serial_status", status.clone());
    assert_eq!(snapshot["data"]["control"]["control_id"], control);
    assert_eq!(snapshot["data"]["input_available"], false);
    assert_eq!(snapshot["data"]["revision"], owner()["revision"]);
    panel.wait("closed   115200 baud   revision 4").unwrap();
    assert_eq!(
        b.call("serial_status", status.clone())["data"]["state"],
        "closed"
    );
    assert!(a.list()["sessions"][0].get("lease").is_none());
    for (tool, args) in [
        ("send_and_wait", combined),
        (
            "send_input",
            json!({"session_id":id,"lease_id":lease,"seq":2,"text":"!"}),
        ),
        (
            "send_key",
            json!({"session_id":id,"lease_id":lease,"seq":2,"key":"Enter"}),
        ),
    ] {
        assert_eq!(a.call(tool, args)["error"]["code"], "port_closed");
    }
    let external = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&target)
        .unwrap();
    drop(external);
    let open = change(&id, &control, "4");
    let opened = a.call("serial_open", open.clone());
    assert_eq!(
        opened["data"],
        json!({"state":"open","revision":"6","changed":true,"stream_start":"7","uncertain_write":false})
    );
    device.write_all(b"boot>").unwrap();
    let found = a.call(
        "wait_for",
        json!({"session_id":id,"cursor":opened["data"]["stream_start"],"literal":"boot>"}),
    );
    assert_eq!(found["data"]["status"], "matched");
    assert_eq!(a.call("serial_open", open), opened);
    assert_eq!(a.call("serial_close", close.clone())["data"], closed);
    let current = owner();
    assert_eq!(current["pid"], original["pid"]);
    assert_eq!(current["revision"], "6");
    assert_eq!(current["state"], "open");
    assert_eq!(current["controller_attached"], true);
    panel.wait("open   115200 baud   revision 6").unwrap();
    panel.input.write_all(b"q").unwrap();
    panel.finish(true).unwrap();
    panel.assert_absent(control.as_str().unwrap()).unwrap();
    assert_eq!(
        a.call("serial_status", status.clone())["data"]["input_available"],
        false
    );
    // Three accepted intents so far, including a no-op. No eviction at capacity.
    for _ in 3..64 {
        assert_eq!(
            a.call("serial_open", change(&id, &control, "6"))["data"]["changed"],
            false
        );
    }
    assert_eq!(
        a.call("serial_close", change(&id, &control, "6"))["error"]["code"],
        "rate_limited"
    );
    assert_eq!(a.call("serial_close", close.clone())["data"], closed);
    rt.ok(&["serial", "revoke", &id, &aid]);
    assert_eq!(
        a.call("serial_close", close)["error"]["code"],
        "control_denied"
    );
    let short = grant(&bid, "1s");
    assert_eq!(
        b.call("serial_close", change(&id, &short, "6"))["data"]["revision"],
        "8"
    );
    until(|| owner()["control"].is_null());
    assert_eq!(
        b.call("serial_open", change(&id, &short, "8"))["error"]["code"],
        "control_expired"
    );
    let old = grant(&bid, "60s");
    b.close();
    until(|| owner()["control"].is_null());
    let mut b = Bridge::open(&rt, true);
    let new_id = b.list()["bridge_id"].as_str().unwrap().to_owned();
    assert_ne!(new_id, bid);
    let stale = change(&id, &old, "8");
    assert_eq!(
        b.call("serial_open", stale.clone())["error"]["code"],
        "not_found"
    );
    rt.ok(&["share", &id, &new_id]);
    assert_eq!(
        b.call("serial_open", stale)["error"]["code"],
        "control_denied"
    );
    assert_eq!(owner()["state"], "closed");
    let fresh = grant(&new_id, "60s");
    let opened = b.call("serial_open", change(&id, &fresh, "8"));
    assert_eq!(opened["data"]["revision"], "10");
    device.write_all(b"fresh boot>").unwrap();
    for observer in [&mut a, &mut b] {
        let wait = observer.call(
            "wait_for",
            json!({"session_id":id,"cursor":opened["data"]["stream_start"],"literal":"fresh boot>"}),
        );
        assert_eq!(wait["data"]["status"], "matched");
    }
    controller.wait("fresh boot>").unwrap();
    rt.ok(&["give", &id, &new_id, "--for", "60s"]);
    let lease = b.list()["sessions"][0]["lease"]["lease_id"].clone();
    let send = b.call(
        "send_input",
        json!({"session_id":id,"lease_id":lease,"seq":1,"text":"Z"}),
    );
    assert_eq!(send["data"]["written_bytes"], 1);
    pty::expect(&mut device, b"Z");
    // Replay a completed close across an unplug with the same live grant.
    let late = change(&id, &fresh, "10");
    let receipt = b.call("serial_close", late.clone());
    assert_eq!(receipt["data"]["revision"], "12");
    assert_eq!(
        b.call("serial_open", change(&id, &fresh, "12"))["data"]["revision"],
        "14"
    );
    rt.ok(&["give", &id, &new_id, "--for", "60s"]);
    let lease = b.list()["sessions"][0]["lease"]["lease_id"].clone();
    assert!(lease.is_string());
    drop(device);
    until(|| owner()["state"] == "disconnected");
    let unplugged = owner();
    assert_eq!(unplugged["pid"], original["pid"]);
    assert_eq!(unplugged["session_state"], "running");
    assert_eq!(unplugged["controller_attached"], true);
    assert_eq!(
        a.call("serial_status", status.clone())["data"]["state"],
        "disconnected"
    );
    assert!(b.list()["sessions"][0].get("lease").is_none());
    assert_eq!(
        b.call(
            "send_key",
            json!({"session_id":id,"lease_id":lease,"seq":1,"key":"Space"})
        )["error"]["code"],
        "port_changed"
    );
    assert_eq!(b.call("serial_close", late), receipt);
    assert_eq!(owner()["revision"], unplugged["revision"]);
    assert_eq!(owner()["state"], "disconnected");
    a.close();
    b.close();
    controller.input.write_all(b"\x1dd").unwrap();
    controller.finish(true).unwrap();
    rt.ok(&["stop", &id]);

    check_fixture();
}

// Drive the opt-in managed scenario with a private PTY and an exact byte script.
// Hold the slave so the master can wait for input across deliberate closes.
fn check_fixture() {
    let (mut device, target) = pty::pair();
    let _slave = fs::File::open(&target).unwrap();
    let fixture = thread::spawn(move || {
        pty::expect(&mut device, b"\r\rcount\r");
        device.write_all(b"count=7\r\n").unwrap();
        pty::expect(&mut device, b"key\r");
        device.write_all(b"key> ").unwrap();
        pty::expect(&mut device, b" ");
        device.write_all(b"byte=20\r\n").unwrap();
        device
    });
    board::managed(&target);
    let _device = fixture.join().unwrap();
}
