//! Opt-in hardware check only. Never probe arbitrary serial ports during CI.
use super::*;

pub(super) fn run(port: &str) {
    assert!(!port.is_empty() && !port.starts_with('-'));
    let rt = Runtime(tempfile::tempdir().unwrap());
    rt.ok(&["daemon", "start"]);
    let client = if cfg!(windows) { "plink.exe" } else { "plink" };
    let id = rt.ok(&[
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
    ]);
    let mut mcp = Bridge::open(&rt, true);
    let list = mcp.list();
    assert_eq!(list["sessions"], json!([]));
    let bridge = list["bridge_id"].as_str().unwrap();
    rt.ok(&["share", "uart", bridge]);
    rt.ok(&["give", "uart", bridge, "--for", "30s", "--allow-detached"]);
    let session = mcp.list()["sessions"][0].clone();
    assert_eq!(session["session_id"], id);
    let lease = &session["lease"]["lease_id"];
    let command = |seq: u32, text: &str| json!({"session_id":id,"lease_id":lease,"seq":seq,"text":text,"ending":"cr"});
    let wait = |mcp: &mut Bridge, receipt: &Value, literal: &str| {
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
    };
    let count = |mcp: &mut Bridge, seq| {
        let receipt = mcp.call("send_input", command(seq, "count"));
        let text = wait(mcp, &receipt, "\n");
        text.lines()
            .find_map(|s| s.trim().strip_prefix("count=")?.parse::<u32>().ok())
            .unwrap_or_else(|| panic!("Invalid count response {text:?}"))
    };
    let initial = count(&mut mcp, 1);
    let token = uuid::Uuid::new_v4().simple().to_string();
    let ping = format!("ping {token}");
    let args = command(2, &ping);
    let receipt = mcp.call("send_input", args.clone());
    assert_eq!(
        receipt["data"]["written_bytes"],
        ping.len() + 1,
        "{receipt}"
    );
    let expected = format!("pong {token} count={}", initial + 1);
    wait(&mut mcp, &receipt, &expected);
    // Deliberately replay this already acknowledged sequence. The board
    // counter independently verifies whether the second call wrote bytes.
    assert_eq!(mcp.call("send_input", args), receipt);
    assert_eq!(count(&mut mcp, 3), initial + 1);
    println!("Board confirmed {expected}. The duplicate returned the same receipt and count.");
    let receipt = mcp.call("send_input", command(4, "key"));
    wait(&mut mcp, &receipt, "key>");
    let receipt = mcp.call(
        "send_key",
        json!({"session_id":id,"lease_id":lease,"seq":5,"key":"Space"}),
    );
    assert_eq!(receipt["data"]["written_bytes"], 1, "{receipt}");
    wait(&mut mcp, &receipt, "byte=20");
    rt.ok(&["take", "uart"]);
    assert!(mcp.list()["sessions"][0].get("lease").is_none());
    rt.ok(&["revoke", "uart", bridge]);
    mcp.close();
    rt.ok(&["stop", "uart"]);
    println!("Board received Space (0x20). Lease reclaimed, access revoked and port released.");
}
