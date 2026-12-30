//! Exercise both manager entry points with a real shell and a stdio MCP bridge.
use super::{Bridge, Runtime, client::Client, json};
use anyhow::Result;
use std::io::Write;

pub(super) fn check() -> Result<()> {
    let rt = Runtime(tempfile::tempdir()?);
    rt.ok(&["daemon", "start"]);
    let root = rt.0.path();
    let mut args = vec![
        "run",
        "--name",
        "uart",
        "--cwd",
        root.to_str().unwrap(),
        "--",
    ];
    // Only the shell's expanded output contains the expected markers.
    #[cfg(unix)]
    let (shell, setup, probe, resume) = (
        &["sh"][..],
        "ts_probe=alive; echo ready-$ts_probe\r",
        "echo agent-$ts_probe",
        "echo human-$ts_probe\r",
    );
    #[cfg(windows)]
    let (shell, setup, probe, resume) = (
        &["cmd.exe", "/d", "/q"][..],
        "set ts_probe=alive\recho ready-%ts_probe%\r",
        "echo agent-%ts_probe%",
        "echo human-%ts_probe%\r",
    );
    args.extend_from_slice(shell);
    let mut human = Client::open(root, &args)?;
    human.wait("CONTROL")?;
    human.input.write_all(setup.as_bytes())?;
    human.wait("ready-alive")?;
    let before = rt.info();
    let id = before["session_id"].as_str().unwrap();
    let mut bridge = Bridge::open(&rt, true);
    let initial = bridge.list();
    let bridge_id = initial["bridge_id"].as_str().unwrap();
    assert_eq!(initial["sessions"], json!([]));

    let mut panel = Client::open(root, &["ui"])?;
    panel.wait(id)?;
    panel.wait(bridge_id)?;
    panel.input.write_all(b"s")?;
    panel.wait_confirmation("Share future output")?;
    panel.input.write_all(b"y")?;
    panel.wait("Sharing future output only")?;
    panel.input.write_all(b"q")?;
    panel.finish(true)?;
    let shared = bridge.list();
    let session = &shared["sessions"][0];
    assert_eq!(session["session_id"], id);
    assert_eq!(session["screen_allowed"], false);
    assert_eq!(session["oldest"], session["end"]);
    assert!(session.get("lease").is_none());

    human.input.write_all(b"\x1dm")?;
    human.wait("Pinned session")?;
    human.wait(bridge_id)?;
    human.input.write_all(b"[[g")?;
    human.wait_confirmation("Give input for 15s")?;
    human.input.write_all(b"y")?;
    human.wait("AGENT")?;
    let current = bridge.list();
    let lease = &current["sessions"][0]["lease"];
    assert!((1..=15_000).contains(&lease["remaining_ms"].as_u64().unwrap()));
    let result = bridge.call(
        "send_and_wait",
        json!({
            "session_id":id, "lease_id":lease["lease_id"], "seq":lease["next_seq"],
            "text":probe, "ending":"cr", "literals":["agent-alive"], "timeout_ms":5000
        }),
    );
    assert_eq!(result["data"]["wait"]["status"], "matched", "{result}");
    human.wait("agent-alive")?;
    human.input.write_all(b"\x1dt")?;
    human.wait("Input reclaimed")?;
    let reclaimed = bridge.list();
    assert_eq!(reclaimed["sessions"][0]["session_id"], id);
    assert!(reclaimed["sessions"][0].get("lease").is_none());

    human.input.write_all(b"\x1dm")?;
    human.wait(bridge_id)?;
    human.input.write_all(b"r")?;
    human.wait_confirmation("Revoke access")?;
    human.input.write_all(b"y")?;
    human.wait("Access revoked")?;
    assert_eq!(bridge.list()["sessions"], json!([]));
    human.input.write_all(b"q")?;
    human.wait("CONTROL")?;
    human.input.write_all(resume.as_bytes())?;
    human.wait("human-alive")?;
    let after = rt.info();
    for key in ["pid", "session_id", "viewers", "writer", "cols", "rows"] {
        assert_eq!(after[key], before[key], "manager changed {key}");
    }
    human.input.write_all(b"exit\r")?;
    human.finish(true)?;
    bridge.close();
    println!("Standalone share, attached handoff, MCP shell action, takeover and revoke passed.");
    Ok(())
}
