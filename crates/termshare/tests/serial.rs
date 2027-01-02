//! Owner CLI and real private IPC. Stage the exact two sibling executables.
#[path = "common/helper.rs"]
mod helper;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

struct Runtime {
    root: tempfile::TempDir,
    exe: PathBuf,
    helper: PathBuf,
}

impl Runtime {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let suffix = std::env::consts::EXE_SUFFIX;
        let exe = root.path().join(format!("termshare{suffix}"));
        let helper = root.path().join(format!("termshare-serial{suffix}"));
        fs::copy(env!("CARGO_BIN_EXE_termshare"), &exe).unwrap();
        fs::copy(helper::helper_path(), &helper).unwrap();
        let rt = Self { root, exe, helper };
        rt.ok(&["daemon", "start"]);
        rt
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(&self.exe);
        command.env("TERMSHARE_RUNTIME_DIR", self.root.path().join("runtime"));
        command
    }

    fn ok(&self, args: &[&str]) -> String {
        let result = self.cli().args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_string()
    }

    fn serial(&self, args: &[&str], error: Option<&str>) -> Value {
        let result = self
            .cli()
            .arg("serial")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&result.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: {result:?}"));
        assert_eq!(
            result.status.success(),
            error.is_none(),
            "{args:?}: {value}"
        );
        assert_eq!(value["error"]["code"].as_str(), error, "{args:?}: {value}");
        value
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.cli().args(["daemon", "stop", "--force"]).output();
    }
}

#[test]
fn start_closed_and_validate_json_without_hardware() {
    let rt = Runtime::new();
    let port = if cfg!(windows) {
        "COM99999"
    } else {
        "/dev/termshare-nonexistent"
    };
    rt.serial(
        &["start", "--name", "board", "--port", "*", "--closed"],
        Some("invalid_target"),
    );
    assert_eq!(rt.ok(&["list", "--json"]), "[]");
    let created = rt.serial(
        &[
            "start",
            "--name",
            "board",
            "--port",
            port,
            "--closed",
            "--baud",
            "9600",
            "--enter",
            "lf",
            "--parity",
            "even",
            "--flow",
            "software",
            "--databits",
            "7",
            "--stopbits",
            "2",
            "--echo",
        ],
        None,
    );
    assert!(uuid::Uuid::parse_str(created["session_id"].as_str().unwrap()).is_ok());
    assert_eq!(created["target"], port);
    assert_eq!(
        created["settings"],
        json!({"baud":9600,"databits":7,"stopbits":2,"enter":"lf","echo":true,"parity":"even","flow":"software"})
    );
    assert_eq!(created["revision"], "0");
    assert_eq!(created["state"], "closed");
    assert_eq!(created["session_state"], "running");
    assert_eq!(created["managed_serial"], true);
    assert_eq!(rt.serial(&["status", "board"], None), created);
    assert_eq!(rt.serial(&["close", "board"], None), created);
    rt.serial(
        &["open", "board", "--expected-revision", "1"],
        Some("revision_conflict"),
    );
    rt.serial(
        &["grant", "board", "unknown", "--for", "301s"],
        Some("invalid_argument"),
    );
    rt.serial(&["status", "missing"], Some("not_found"));
    rt.ok(&["stop", "board"]);
    let path = rt.helper.to_str().unwrap();
    rt.ok(&[
        "run",
        "--name",
        "legacy",
        "--serial",
        "--detached",
        "--",
        path,
        "--version",
    ]);
    rt.serial(&["close", "legacy"], Some("not_managed_serial"));
}

#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "common/client.rs"]
mod client;
#[cfg(target_os = "linux")]
#[path = "../../termshare-serial/tests/common/mod.rs"]
mod pty;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::fs::symlink,
        process::{Child, Stdio},
        time::{Duration, Instant},
    };

    struct Process(Child);
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn wait_for(mut condition: impl FnMut() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "condition timed out"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn exclusive(rt: &Runtime, target: &str) -> Process {
        let mut child = Process(
            Command::new(&rt.helper)
                .args(["--port", target])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut banner = String::new();
        BufReader::new(child.0.stderr.take().unwrap())
            .read_line(&mut banner)
            .unwrap();
        assert!(banner.starts_with("Connected to"), "{banner}");
        child
    }

    #[test]
    fn external_process_keeps_exclusive_access_until_explicit_retry() {
        let rt = Runtime::new();
        let (mut device, target) = pty::pair();
        let start = rt.serial(
            &["start", "--name", "uart", "--port", &target, "--detached"],
            None,
        );
        assert_eq!(start["state"], "open");
        assert_eq!(start["revision"], "2");
        assert_eq!(start["identity"]["endpoint"], target);
        let id = start["session_id"].as_str().unwrap();
        device.write_all(b"before").unwrap();
        wait_for(|| rt.ok(&["log", id]) == "before");
        let closed = rt.serial(&["close", id, "--expected-revision", "2"], None);
        assert_eq!(closed["state"], "closed");
        assert_eq!(closed["changed"], true);
        assert_eq!(closed["revision"], "4");
        rt.serial(
            &["close", id, "--expected-revision", "2"],
            Some("revision_conflict"),
        );
        let mut other = exclusive(&rt, &target);
        rt.serial(&["open", id], Some("port_busy"));
        let busy = rt.serial(&["status", "uart"], None);
        assert_eq!(busy["last_error"], "port_busy");
        assert_eq!(busy["state"], "closed");
        assert_eq!(busy["session_state"], "running");
        assert_eq!(busy["revision"], "6");
        assert_eq!(busy["pid"], start["pid"]);
        other
            .0
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"tool\x18")
            .unwrap();
        pty::expect(&mut device, b"tool");
        assert!(other.0.wait().unwrap().success());
        assert_eq!(rt.serial(&["status", id], None), busy);
        let opened = rt.serial(&["open", "uart"], None);
        assert_eq!(opened["revision"], "8");
        assert_eq!(opened["state"], "open");
        assert_eq!(opened["pid"], start["pid"]);
        assert_eq!(opened["session_id"], id);
        assert_eq!(opened["stream_start"], "6");
        assert_eq!(opened["last_error"], Value::Null);
        assert_eq!(rt.serial(&["open", id], None)["changed"], false);
        device.write_all(b"after").unwrap();
        wait_for(|| rt.ok(&["log", id]) == "beforeafter");
        rt.ok(&["stop", id]);
        let _released = exclusive(&rt, &target);
    }

    #[test]
    fn panels_release_and_restore_the_same_controller_without_device_input() -> anyhow::Result<()> {
        let rt = Runtime::new();
        let (mut device, target) = pty::pair();
        let initial = rt.serial(&["start", "--name", "uart", "--port", &target], None);
        let id = initial["session_id"].as_str().unwrap();
        let status = || rt.serial(&["status", id], None);
        let mut controller = client::Client::open(rt.root.path(), &["attach", id])?;
        controller.wait("CONTROL")?;
        device.write_all(b"before")?;
        controller.wait("before")?;
        let mut panel = client::Client::open(rt.root.path(), &["ui"])?;
        panel.wait(id)?;
        panel.input.write_all(b"pc")?;
        panel.wait("DTR/RTS")?;
        panel.wait(&target)?;
        panel.input.write_all(b"n")?;
        panel.wait("Serial port")?;
        panel.input.write_all(b"pq")?;
        panel.finish(true)?;
        assert_eq!(status()["revision"], initial["revision"]);

        controller.input.write_all(b"\x1dm")?;
        controller.wait(id)?;
        controller.input.write_all(b"p\x1b[C]c")?;
        controller.wait("Release the port")?;
        controller.input.write_all(b"n")?;
        controller.wait("Serial port")?;
        controller.input.write_all(b"q")?;
        controller.wait("before")?;
        controller.wait("CONTROL")?;
        assert_eq!(status()["revision"], initial["revision"]);
        assert_eq!(rt.ok(&["log", id]), "before");
        // Check the master before a close could discard any stray menu bytes.
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut pending = [PollFd::new(&device, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        assert_eq!(
            poll(&mut pending, Some(&timeout))?,
            0,
            "menu sent device input"
        );

        controller.input.write_all(b"\x1dm")?;
        controller.wait(id)?;
        controller.input.write_all(b"pc")?;
        controller.wait_confirmation("Close port")?;
        controller.input.write_all(b"yy")?;
        controller.wait("Port released")?;
        let closed = status();
        assert_eq!(closed["state"], "closed");
        assert_eq!(closed["controller_attached"], true);
        assert_eq!(closed["session_state"], "running");
        assert_eq!(closed["pid"], initial["pid"]);
        controller.input.write_all(b"q")?;
        controller.wait("CONTROL")?;

        // The first bytes reaching the board come from the independent tool.
        let mut other = exclusive(&rt, &target);
        other.0.stdin.as_mut().unwrap().write_all(b"tool\x18")?;
        pty::expect(&mut device, b"tool");
        assert!(other.0.wait()?.success());

        let mut panel = client::Client::open(rt.root.path(), &["ui"])?;
        panel.wait("closed")?;
        panel.input.write_all(b"po")?;
        panel.wait_confirmation("Open port")?;
        panel.input.write_all(b"y")?;
        panel.wait("Port opened")?;
        panel.input.write_all(b"q")?;
        panel.finish(true)?;
        let opened = status();
        assert_eq!(opened["state"], "open");
        assert_eq!(opened["revision"], "6");
        assert_eq!(opened["session_id"], id);
        assert_eq!(opened["pid"], initial["pid"]);
        assert_eq!(opened["controller_attached"], true);
        device.write_all(b"new-boot")?;
        controller.wait("new-boot")?;
        controller.input.write_all(b"Z")?;
        pty::expect(&mut device, b"Z");
        assert_eq!(rt.ok(&["log", id]), "beforenew-boot");
        controller.input.write_all(b"\x1dd")?;
        controller.finish(true)?;
        rt.ok(&["stop", id]);
        let _released = exclusive(&rt, &target);
        Ok(())
    }

    #[test]
    fn panel_hardware_grant_and_revoke_preserve_keyboard_and_observation() -> anyhow::Result<()> {
        let rt = Runtime::new();
        let (mut device, target) = pty::pair();
        let _bridge = Process(
            rt.cli()
                .args(["mcp", "--label", "board"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let agents = || serde_json::from_str::<Value>(&rt.ok(&["agents", "--json"])).unwrap();
        wait_for(|| agents()[0]["bridge_id"].is_string());
        let snapshot = agents();
        let bridge = snapshot[0]["bridge_id"].as_str().unwrap();
        rt.serial(&["start", "--name", "uart", "--port", &target], None);
        let mut controller = client::Client::open(rt.root.path(), &["attach", "uart"])?;
        controller.wait("CONTROL")?;
        rt.ok(&["share", "uart", bridge]);
        let mut panel = client::Client::open(rt.root.path(), &["ui"])?;
        panel.wait(bridge)?;
        panel.input.write_all(b"p")?;
        panel.wait("Read-only")?;
        panel.input.write_all(b"[g")?;
        panel.wait_confirmation("Grant hardware control for 30s")?;
        panel.wait(bridge)?;
        panel.input.write_all(b"y")?;
        panel.wait("Hardware grant confirmed")?;
        let granted = rt.serial(&["status", "uart"], None);
        assert_eq!(granted["control"]["bridge_id"], bridge);
        assert!(granted["control"]["remaining_ms"].as_u64().unwrap() <= 30_000);
        assert!(agents()[0]["grants"][0]["remaining_ms"].is_null());
        rt.ok(&["give", "uart", bridge, "--for", "60s"]);
        controller.wait("AGENT")?;
        controller.input.write_all(b"\x1dm")?;
        controller.wait(bridge)?;
        controller.input.write_all(b"pr")?;
        controller.wait_confirmation("Revoke hardware control")?;
        controller.input.write_all(b"y")?;
        controller.wait("Hardware grant revoked")?;
        panel.wait("Read-only")?;
        let revoked = rt.serial(&["status", "uart"], None);
        assert!(revoked["control"].is_null());
        assert_eq!(revoked["revision"], granted["revision"]);
        assert!(agents()[0]["grants"][0]["remaining_ms"].is_number());
        panel.input.write_all(b"q")?;
        panel.finish(true)?;
        panel.assert_absent(granted["control"]["control_id"].as_str().unwrap())?;
        controller.input.write_all(b"q")?;
        controller.wait("AGENT")?;
        controller.input.write_all(b"\x1dt")?;
        controller.wait("CONTROL")?;
        controller.input.write_all(b"K")?;
        pty::expect(&mut device, b"K");
        controller.input.write_all(b"\x1dd")?;
        controller.finish(true)?;
        Ok(())
    }

    #[test]
    fn failed_initial_open_returns_a_recoverable_id() {
        let rt = Runtime::new();
        let (_device, target) = pty::pair();
        let mut other = exclusive(&rt, &target);
        let failure = rt.serial(
            &["start", "--name", "uart", "--port", &target],
            Some("port_busy"),
        );
        let id = failure["session_id"].as_str().unwrap();
        assert!(
            failure["error"]["message"]
                .as_str()
                .unwrap()
                .contains(&format!("serial open {id}"))
        );
        assert_eq!(rt.serial(&["status", id], None)["state"], "closed");
        other.0.stdin.as_mut().unwrap().write_all(b"\x18").unwrap();
        assert!(other.0.wait().unwrap().success());
        assert_eq!(rt.serial(&["open", id], None)["state"], "open");
    }

    #[test]
    fn grants_require_a_controller_and_end_on_take_disconnect_or_identity_change() {
        let rt = Runtime::new();
        let (mut device, target) = pty::pair();
        let (_other, replacement) = pty::pair();
        let alias = rt.root.path().join("adapter");
        symlink(&target, &alias).unwrap();
        let mut bridge = Process(
            rt.cli()
                .args(["mcp", "--label", "board"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let agents = || serde_json::from_str::<Value>(&rt.ok(&["agents", "--json"])).unwrap();
        wait_for(|| agents()[0]["bridge_id"].is_string());
        let agents_snapshot = agents();
        let id = agents_snapshot[0]["bridge_id"].as_str().unwrap();
        let session = rt.ok(&[
            "serial",
            "start",
            "--name",
            "uart",
            "--port",
            alias.to_str().unwrap(),
            "--detached",
        ]);
        let grant = ["grant", "uart", id, "--for", "300s"];
        let status = || rt.serial(&["status", "uart"], None);
        rt.ok(&["share", "uart", id]);
        rt.serial(&grant, Some("control_denied"));
        let mut controller = client::Client::open(rt.root.path(), &["attach", "uart"]).unwrap();
        controller.wait("CONTROL").unwrap();
        let turn = rt.serial(&grant, None);
        assert_eq!(turn["control"]["bridge_id"], id);
        assert!((1..=300_000).contains(&turn["control"]["remaining_ms"].as_u64().unwrap()));
        let control = turn["control"]["control_id"].as_str().unwrap();
        let doctor = rt.ok(&["doctor", "uart", "--json"]);
        assert!(!doctor.contains(control));
        assert_eq!(
            serde_json::from_str::<Value>(&doctor).unwrap()["managed_serial"][0]["bridge_id"],
            id
        );
        assert_eq!(agents()[0]["grants"][0]["remaining_ms"], Value::Null);
        rt.serial(&grant, Some("busy"));
        rt.ok(&["give", "uart", id, "--for", "60s"]);
        rt.serial(&["revoke", "uart", id], None);
        assert!(agents()[0]["grants"][0]["remaining_ms"].is_number());
        let regrant = rt.serial(&grant, None);
        assert_ne!(regrant["control"]["control_id"], control);
        let closed = rt.serial(&["close", "uart"], None);
        assert_eq!(
            closed["control"]["control_id"],
            regrant["control"]["control_id"]
        );
        assert_eq!(agents()[0]["grants"][0]["remaining_ms"], Value::Null);
        rt.serial(&["open", "uart"], None);
        // Input queued before the controller sees the new port generation
        // is discarded. Wait for output from the reopened port first.
        device.write_all(b"uart-reopened").unwrap();
        controller.wait("uart-reopened").unwrap();
        controller.input.write_all(b"\x1dt").unwrap();
        wait_for(|| status()["control"].is_null());
        rt.serial(&grant, None);
        rt.ok(&["take", &session]);
        assert!(status()["control"].is_null());
        rt.serial(&grant, None);
        controller.input.write_all(b"\x1dd").unwrap();
        controller.finish(true).unwrap();
        wait_for(|| status()["control"].is_null());
        let mut controller = client::Client::open(rt.root.path(), &["attach", "uart"]).unwrap();
        controller.wait("CONTROL").unwrap();
        rt.serial(&["grant", "uart", id, "--for", "1s"], None);
        let before_expiry = rt.serial(&["close", "uart"], None);
        wait_for(|| status()["control"].is_null());
        let expired = status();
        assert_eq!(expired["state"], "closed");
        assert_eq!(expired["revision"], before_expiry["revision"]);
        rt.serial(&grant, None);
        let swapped = rt.root.path().join("other");
        symlink(&replacement, &swapped).unwrap();
        fs::rename(swapped, &alias).unwrap();
        rt.serial(&["open", "uart"], Some("identity_mismatch"));
        assert!(status()["control"].is_null());
        assert_eq!(status()["identity"]["endpoint"], target);
        let _untouched = exclusive(&rt, &replacement);
        bridge.0.stdin.take();
        wait_for(|| agents() == json!([]));
    }
}
