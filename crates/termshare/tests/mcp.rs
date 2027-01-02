//! Exercise the real stdio, IPC and PTY boundaries using a private runtime.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(12);

#[path = "mcp/board.rs"]
mod board;
#[path = "mcp/bringup.rs"]
mod bringup;
#[path = "common/client.rs"]
mod client;
#[path = "common/helper.rs"]
mod helper;
#[path = "mcp/manager.rs"]
mod manager;
#[cfg(target_os = "linux")]
#[path = "../../termshare-serial/tests/common/mod.rs"]
mod pty;
#[cfg(target_os = "linux")]
#[path = "mcp/serial.rs"]
mod serial;

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for fixture");
        thread::sleep(Duration::from_millis(25));
    }
}

fn child() {
    println!("retained history");
    io::stdout().flush().unwrap();
    wait_for_marker("go");
    print!("ready> ");
    io::stdout().flush().unwrap();
    wait_for_marker("finish");
    println!("finished");
}

fn wait_for_marker(marker: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !Path::new(marker).exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(25));
    }
}

struct Runtime(tempfile::TempDir);
impl Runtime {
    fn start_managed_daemon(&self) {
        let suffix = env::consts::EXE_SUFFIX;
        let exe = self.0.path().join(format!("termshare{suffix}"));
        let helper = self.0.path().join(format!("termshare-serial{suffix}"));
        fs::copy(env!("CARGO_BIN_EXE_termshare"), &exe).unwrap();
        fs::copy(helper::helper_path(), helper).unwrap();
        assert!(
            Command::new(exe)
                .args(["daemon", "start"])
                .env("TERMSHARE_RUNTIME_DIR", self.0.path().join("runtime"))
                .status()
                .unwrap()
                .success()
        );
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_termshare"));
        cmd.current_dir(self.0.path())
            .env("TERMSHARE_RUNTIME_DIR", self.0.path().join("runtime"));
        cmd
    }

    fn ok(&self, args: &[&str]) -> String {
        let result = self.cli().args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn agents(&self) -> Value {
        self.json(&["agents", "--json"])
    }

    fn info(&self) -> Value {
        self.json(&["info", "uart", "--json"])
    }

    fn launch(&self) -> String {
        let executable = env::current_exe().unwrap();
        let id = self.ok(&[
            "run",
            "--name",
            "uart",
            "--serial",
            "--detached",
            "--",
            executable.to_str().unwrap(),
            "--child",
        ]);
        until(|| self.ok(&["log", "uart"]).contains("retained history"));
        id
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.cli().args(["daemon", "stop", "--force"]).output();
    }
}

struct Bridge {
    child: Child,
    messages: Receiver<String>,
    modern: bool,
    next: u64,
    validators: HashMap<String, jsonschema::Validator>,
}

impl Bridge {
    fn open(runtime: &Runtime, modern: bool) -> Self {
        // Keep one bridge native. Launch the other from Linux, with the
        // original Windows runtime path passed unmodified in both directions.
        let mut command = if modern && env::args().skip(1).any(|arg| arg == "--wsl") {
            if !cfg!(windows) {
                panic!("--wsl requires a native Windows test build");
            }
            let mut cmd = Command::new("wsl.exe");
            cmd.env("TERMSHARE_RUNTIME_DIR", runtime.0.path().join("runtime"))
                .env("WSLENV", "TERMSHARE_RUNTIME_DIR")
                .args([
                    "--exec",
                    "sh",
                    "-c",
                    r#"exec "$(wslpath -u "$1")" mcp --label codex"#,
                    "sh",
                    env!("CARGO_BIN_EXE_termshare"),
                ]);
            cmd
        } else {
            let mut cmd = runtime.cli();
            cmd.args(["mcp", "--label", "codex"]);
            cmd
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, messages) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut bridge = Self {
            child,
            messages,
            modern,
            next: 0,
            validators: HashMap::new(),
        };
        if modern {
            let discovery = bridge.rpc("server/discover", json!({}));
            assert!(
                discovery["result"]["supportedVersions"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{discovery}"))
                    .contains(&json!("2026-07-28")),
                "{discovery}"
            );
        } else {
            let hello = bridge.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}));
            assert_eq!(hello["result"]["protocolVersion"], "2025-11-25", "{hello}");
            bridge.send(json!({"method":"notifications/initialized"}));
        }
        let catalog = bridge.rpc("tools/list", json!({}));
        let result = &catalog["result"];
        assert_eq!(result.get("resultType").is_some(), modern, "{catalog}");
        if modern {
            assert_eq!(result["ttlMs"], 0);
        }
        let tools = result["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 12);
        let mut mutations = 0;
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let write = matches!(
                name,
                "send_input" | "send_key" | "send_and_wait" | "serial_close" | "serial_open"
            );
            assert!(
                write
                    || [
                        "list_sessions",
                        "read_screen",
                        "read_output",
                        "wait_for",
                        "wait_for_any",
                        "wait_for_idle",
                        "serial_status"
                    ]
                    .contains(&name)
            );
            assert_eq!(tool["annotations"]["readOnlyHint"], !write);
            if write {
                mutations += 1;
                assert_eq!(tool["annotations"]["idempotentHint"], false);
                assert_eq!(tool["annotations"]["destructiveHint"], true);
                assert_eq!(tool["annotations"]["openWorldHint"], true);
            }
            let input = &tool["inputSchema"];
            assert_eq!(input["type"], "object");
            assert_eq!(input["additionalProperties"], false);
            if name == "serial_close" || name == "serial_open" {
                let valid = jsonschema::validator_for(input).unwrap();
                let mut sample = json!({"session_id":uuid::Uuid::new_v4(),"control_id":uuid::Uuid::new_v4(),
                    "request_id":uuid::Uuid::new_v4(),"expected_revision":"12"});
                assert!(valid.is_valid(&sample), "{input}");
                sample["port"] = json!("COM5");
                assert!(!valid.is_valid(&sample));
                sample.as_object_mut().unwrap().remove("port");
                for bad in [json!("01"), json!(-1), json!("+5")] {
                    sample["expected_revision"] = bad;
                    assert!(!valid.is_valid(&sample));
                }
            }
            if name == "send_input" {
                assert_eq!(input["properties"]["ending"]["default"], "none");
                let valid = jsonschema::validator_for(input).unwrap();
                let mut sample = json!({"session_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","seq":1,"text":"hello"});
                assert!(valid.is_valid(&sample));
                sample["text"] = json!("no\n");
                assert!(!valid.is_valid(&sample));
            }
            if name == "send_and_wait" {
                let valid = jsonschema::validator_for(input).unwrap();
                let mut sample = json!({"session_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","seq":1,"text":"hello","ending":"cr"});
                assert!(!valid.is_valid(&sample), "{input}");
                sample["literals"] = json!(["prompt"]);
                assert!(valid.is_valid(&sample), "{input}");
                sample["idle_ms"] = json!(100);
                assert!(!valid.is_valid(&sample));
                sample.as_object_mut().unwrap().remove("literals");
                assert!(valid.is_valid(&sample));
                sample.as_object_mut().unwrap().remove("ending");
                assert!(!valid.is_valid(&sample));
            }
            if name == "read_output" {
                assert_eq!(input["properties"]["max_bytes"]["default"], 4096);
            }
            if matches!(name, "read_output" | "send_and_wait") {
                assert_eq!(input["properties"]["include_timestamps"]["type"], "boolean");
                assert!(
                    !input["required"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("include_timestamps"))
                );
            }
            if name.starts_with("wait_for") || name == "send_and_wait" {
                assert_eq!(input["properties"]["timeout_ms"]["default"], 5000);
            }
            let output = &tool["outputSchema"];
            assert_eq!(output["type"], "object");
            let validator = jsonschema::validator_for(output).unwrap();
            assert!(!validator.is_valid(&json!({})));
            if name == "read_output" {
                let mut sample = json!({"data":{
                    "text":"ab","start":"0","next":"2","end":"2","dropped":"0",
                    "has_more":false,"eof":true,"incomplete":false,
                    "timestamps":[{"start":"0","unix_ms":null},{"start":"1","unix_ms":123}]
                }});
                assert!(validator.is_valid(&sample), "{output}");
                sample["data"]["timestamps"][0]["unix_ms"] = json!("invalid");
                assert!(!validator.is_valid(&sample));
            }
            bridge.validators.insert(name.into(), validator);
        }
        assert_eq!(mutations, 5);
        assert_eq!(bridge.validators.len(), 12);
        bridge
    }

    fn send(&mut self, mut value: Value) {
        value["jsonrpc"] = json!("2.0");
        if self.modern {
            value["params"]["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientInfo":{"name":"test","version":"1"},
                "io.modelcontextprotocol/clientCapabilities":{}
            });
        }
        writeln!(self.child.stdin.as_mut().unwrap(), "{value}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        self.send(json!({"method":method,"params":params,"id":self.next}));
        self.next
    }

    fn receive(&self) -> Value {
        let line = self.messages.recv_timeout(TIMEOUT).expect("no MCP reply");
        let value: Value = serde_json::from_str(&line).expect("stdout must contain only JSON-RPC");
        assert_eq!(value["jsonrpc"], "2.0");
        value
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params);
        let reply = self.receive();
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    fn begin(&mut self, name: &str, args: Value) -> u64 {
        self.request("tools/call", json!({"name":name,"arguments":args}))
    }

    fn check(&self, name: &str, response: &Value) -> Value {
        let result = &response["result"];
        let value = &result["structuredContent"];
        assert!(value.is_object(), "{response}");
        self.validators[name].validate(value).unwrap();
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *value);
        assert_eq!(result["isError"], value.get("error").is_some());
        assert_eq!(result.get("resultType").is_some(), self.modern);
        value.clone()
    }

    fn finish(&self, id: u64, name: &str) -> Value {
        let response = self.receive();
        assert_eq!(response["id"], id, "{response}");
        self.check(name, &response)
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        let id = self.begin(name, args);
        self.finish(id, name)
    }

    fn list(&mut self) -> Value {
        self.call("list_sessions", json!({}))["data"].take()
    }

    fn close(mut self) {
        drop(self.child.stdin.take());
        until(|| self.child.try_wait().unwrap().is_some());
        assert!(self.child.wait().unwrap().success());
        assert!(matches!(
            self.messages.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|s| s.is_none()) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn main() {
    if env::args().nth(1).as_deref() == Some("--ssh") {
        return check_ssh(&env::args().nth(2).expect("use cargo xtask check-ssh"));
    }
    if env::args().nth(1).as_deref() == Some("--rp2040-zero") {
        let port = env::args()
            .nth(2)
            .expect("specify the fixture's serial port");
        if env::args().nth(3).as_deref() == Some("--managed") {
            return board::managed(&port);
        }
        return board::run(&port);
    }
    if env::args().nth(1).as_deref() == Some("--input-child") {
        crossterm::terminal::enable_raw_mode().unwrap();
        let mut wire = fs::File::create("received").unwrap();
        println!("input-ready");
        io::stdout().flush().unwrap();
        let mut byte = [0];
        while io::stdin().read_exact(&mut byte).is_ok() {
            wire.write_all(&byte).unwrap();
            println!("received-{:02x}", byte[0]);
            io::stdout().flush().unwrap();
            if byte[0] == b'!' {
                break;
            }
        }
        return;
    }
    if env::args().nth(1).as_deref() == Some("--bringup-child") {
        return bringup::child();
    }
    if env::args().nth(1).as_deref() == Some("--child") {
        return child();
    }
    let rt = Runtime(tempfile::tempdir().unwrap());
    let invalid = rt
        .cli()
        .args(["mcp", "--label", "invalid label"])
        .output()
        .unwrap();
    assert!(!invalid.status.success() && invalid.stdout.is_empty() && !invalid.stderr.is_empty());

    let offline = rt.json(&["doctor", "--json"]);
    assert_eq!(offline["reachable"], false);
    assert!(!offline.to_string().contains("token"));
    let mut a = Bridge::open(&rt, false);
    assert_eq!(
        a.call("list_sessions", json!({}))["error"]["code"],
        "daemon_unavailable"
    );
    rt.ok(&["daemon", "start"]);
    let id = rt.launch();
    let report = rt.json(&["doctor", "uart", "--json"]);
    assert_eq!(report["reachable"], true);
    assert_eq!(report["bridges"], json!([]));
    assert!(rt.ok(&["doctor"]).contains("list_sessions"));
    let pid = rt.info()["pid"].clone();
    let mut b = Bridge::open(&rt, true);
    let first = a.list();
    let second = b.list();
    assert_eq!(first["sessions"], json!([]));
    assert_eq!(second["sessions"], json!([]));
    let aid = first["bridge_id"].as_str().unwrap();
    let bid = second["bridge_id"].as_str().unwrap();
    assert_ne!(aid, bid);
    let agents = rt.agents();
    let agents = agents.as_array().unwrap();
    assert_eq!(agents.len(), 2);
    assert_eq!(
        rt.json(&["doctor", "uart", "--json"])["bridges"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for expected in [aid, bid] {
        assert!(
            agents
                .iter()
                .any(|a| a["bridge_id"] == expected && a["label"] == "codex")
        );
    }
    assert!(
        !rt.cli()
            .args(["share", "uart", "codex"])
            .output()
            .unwrap()
            .status
            .success()
    );
    rt.ok(&["share", "uart", &aid[..8]]);
    assert_eq!(rt.info()["shared"], true);
    assert_eq!(
        a.call("serial_status", json!({"session_id":id}))["error"]["code"],
        "not_managed_serial"
    );
    assert_eq!(
        b.call("serial_status", json!({"session_id":id}))["error"]["code"],
        "not_found"
    );
    let visible = a.list();
    let session = &visible["sessions"][0];
    assert_eq!(session["session_id"], id);
    let cursor = &session["oldest"];
    assert_eq!(cursor, &session["end"]);
    assert_ne!(cursor, "0");
    let screen = json!({"session_id":id});
    let history = json!({"session_id":id,"cursor":"0"});
    let timed_read = json!({"session_id":id,"cursor":cursor,"include_timestamps":true});
    assert_eq!(
        a.call(
            "read_output",
            json!({"session_id":id,"cursor":"0","include_timestamps":true})
        )["error"]["code"],
        "before_grant"
    );
    assert_eq!(
        a.call("read_output", timed_read.clone())["data"]["timestamps"],
        json!([])
    );
    assert_eq!(
        a.call("read_screen", screen.clone())["error"]["code"],
        "screen_denied"
    );
    assert_eq!(
        a.call("read_output", history.clone())["error"]["code"],
        "before_grant"
    );
    assert_eq!(
        b.call("read_output", history.clone())["error"]["code"],
        "not_found"
    );
    assert_eq!(b.list()["sessions"], json!([]));
    rt.ok(&["share", "uart", bid, "--history", "--screen"]);
    assert!(
        b.call("read_output", history.clone())["data"]["text"]
            .as_str()
            .unwrap()
            .contains("retained history")
    );
    assert!(
        b.call("read_screen", screen.clone())["data"]["text"]
            .as_str()
            .unwrap()
            .contains("retained history")
    );

    let report = rt.json(&["doctor", "uart", "--json"]);
    assert!(!report.to_string().contains("retained history"));
    let bridges = report["bridges"].as_array().unwrap();
    let grant = &bridges.iter().find(|b| b["bridge_id"] == bid).unwrap()["grants"][0];
    assert_eq!(grant["history"], true);
    assert_eq!(grant["screen"], true);
    assert!(grant["remaining_ms"].is_null());
    assert!(rt.ok(&["doctor", "uart"]).contains("read-only"));
    let read = json!({"session_id":id,"cursor":cursor});
    let wait = json!({"session_id":id,"cursor":cursor,"literal":"ready>","timeout_ms":30000});
    let wa = a.begin("wait_for", wait.clone());
    let wb = b.begin("wait_for", wait.clone());
    assert_eq!(a.call("read_output", read.clone())["data"]["text"], "");
    assert_eq!(b.list()["sessions"][0]["screen_allowed"], true);
    let mut controller = client::Client::open(rt.0.path(), &["attach", "uart"]).unwrap();
    controller.wait("retained history").unwrap();
    controller.input.write_all(b"\x1dm").unwrap();
    controller.wait("Pinned session").unwrap();
    controller.input.write_all(b"?").unwrap();
    controller.wait("Manager help").unwrap();
    fs::write(rt.0.path().join("go"), []).unwrap();
    let matched = a.finish(wa, "wait_for");
    assert_eq!(matched["data"]["status"], "matched");
    assert_eq!(matched, b.finish(wb, "wait_for"));
    let page = a.call("read_output", read.clone());
    assert!(page["data"]["text"].as_str().unwrap().contains("ready>"));
    assert!(page["data"].get("timestamps").is_none());
    let mut timed = a.call("read_output", timed_read.clone());
    assert_eq!(timed, b.call("read_output", timed_read));
    let stamps = timed["data"]
        .as_object_mut()
        .unwrap()
        .remove("timestamps")
        .unwrap();
    assert_eq!(stamps[0]["start"], *cursor);
    assert!(stamps[0]["unix_ms"].as_u64().unwrap() > 1_000_000_000_000);
    assert_eq!(timed, page);
    assert_eq!(page, b.call("read_output", read.clone()));
    // Both agents keep receiving child output under the local manager.
    for result in [
        b.call("read_screen", screen.clone()),
        b.call("read_output", history.clone()),
    ] {
        let text = result["data"]["text"].as_str().unwrap();
        assert!(text.contains("ready>"), "{text}");
        for private in [
            "Manager help",
            "Pinned session",
            "Termshare",
            "CONTROL",
            "MCP bridge",
        ] {
            assert!(!text.contains(private), "{text}");
        }
    }
    controller.input.write_all(b"q").unwrap();
    controller.wait("ready>").unwrap();
    controller.wait("CONTROL").unwrap();
    controller.input.write_all(b"\x1dd").unwrap();
    controller.finish(true).unwrap();
    assert_eq!(rt.info()["pid"], pid);
    assert_eq!(a.call("wait_for", wait)["data"]["status"], "matched");
    check_limits(&mut a, &id);
    let pending = json!({"session_id":id,"cursor":cursor,"literal":"absent","timeout_ms":30000});
    check_cancellation(&mut a, &pending);
    let replaced = b.begin("wait_for", pending.clone());
    assert_eq!(b.list()["sessions"][0]["screen_allowed"], true);
    rt.ok(&["share", "uart", bid]);
    assert_eq!(b.finish(replaced, "wait_for")["error"]["code"], "not_found");
    assert_eq!(
        b.call("read_screen", screen.clone())["error"]["code"],
        "screen_denied"
    );
    let wa = a.begin("wait_for", pending.clone());
    assert_eq!(a.list()["sessions"].as_array().unwrap().len(), 1);
    rt.ok(&["revoke", "uart", aid]);
    assert_eq!(a.finish(wa, "wait_for")["error"]["code"], "not_found");
    assert_eq!(a.list()["sessions"], json!([]));
    let mut during_close = pending.clone();
    during_close["cursor"] = b.list()["sessions"][0]["end"].clone();
    b.begin("wait_for_idle", json!({"session_id":id, "cursor":during_close["cursor"], "idle_ms":30000, "timeout_ms":30000}));
    b.begin("wait_for", during_close);
    assert_eq!(b.list()["bridge_id"], bid);
    b.close();
    until(|| rt.agents().as_array().unwrap().len() == 1);
    assert_eq!(rt.info()["shared"], false);
    assert_eq!(rt.info()["pid"], pid);
    let mut b = Bridge::open(&rt, true);
    let fresh = b.list();
    assert_eq!(fresh["sessions"], json!([]));
    let new_id = fresh["bridge_id"].as_str().unwrap();
    assert_ne!(new_id, bid);
    let report = rt.ok(&["doctor", "uart"]);
    assert!(report.contains(new_id) && !report.contains(bid));
    assert!(
        !rt.cli()
            .args(["share", "uart", bid])
            .output()
            .unwrap()
            .status
            .success()
    );
    rt.ok(&["share", "uart", new_id, "--history"]);
    assert_eq!(b.call("read_output", read), page);
    assert_eq!(
        b.call("read_screen", screen)["error"]["code"],
        "screen_denied"
    );
    let wb = b.begin("wait_for", pending);
    let mut controller = client::Client::open(rt.0.path(), &["attach", "uart"]).unwrap();
    controller.wait("ready>").unwrap();
    controller.input.write_all(b"\x1dm").unwrap();
    controller.wait("Pinned session").unwrap();
    fs::write(rt.0.path().join("finish"), []).unwrap();
    controller.finish(true).unwrap();
    controller.assert_absent("Restoring session").unwrap();
    assert_eq!(b.finish(wb, "wait_for")["data"]["status"], "eof");
    until(|| rt.info()["state"] == "exited");
    assert_eq!(b.list()["sessions"][0]["exit_code"], 0);
    fs::remove_file(rt.0.path().join("go")).unwrap();
    fs::remove_file(rt.0.path().join("finish")).unwrap();
    let new_session = rt.launch();
    assert_ne!(new_session, id);
    assert_eq!(b.list()["sessions"], json!([]));
    assert_eq!(b.call("read_output", history)["error"]["code"], "not_found");
    rt.ok(&["daemon", "stop", "--force"]);
    assert_eq!(
        a.call("list_sessions", json!({}))["error"]["code"],
        "daemon_unavailable"
    );
    rt.ok(&["daemon", "start"]);
    let reconnected = a.list();
    assert_ne!(reconnected["bridge_id"], aid);
    assert_eq!(reconnected["sessions"], json!([]));
    a.close();
    b.close();
    manager::check().unwrap();
    check_input(&rt);
    bringup::check(&rt);
    #[cfg(target_os = "linux")]
    serial::check();
    println!(
        "MCP checks passed with two isolated clients, bridge restarts and simulated board output"
    );
}

fn check_ssh(dir: &str) {
    let rt = Runtime(tempfile::tempdir().unwrap());
    rt.ok(&["daemon", "start"]);
    let id = rt.ok(&[
        "run",
        "--name",
        "uart",
        "--cwd",
        dir,
        "--detached",
        "--",
        "ssh",
        "-a",
        "-e",
        "none",
        "-F",
        "client_config",
        "-tt",
        "fixture",
        "exec /bin/sh -i",
    ]);
    let mut human = client::Client::open(rt.0.path(), &["attach", &id]).unwrap();
    human.wait("CONTROL").unwrap();
    let pid = rt.info()["pid"].clone();
    human
        .input
        .write_all(b"shared_probe=board_session_42; echo ready-$shared_probe\r")
        .unwrap();
    human.wait("ready-board_session_42").unwrap();
    human.input.write_all(b"\x1dd").unwrap();
    human.finish(true).unwrap();
    let mut human = client::Client::open(rt.0.path(), &["attach", &id]).unwrap();
    human.wait("CONTROL").unwrap();
    let mut bridge = Bridge::open(&rt, true);
    let list = bridge.list();
    let bid = list["bridge_id"].as_str().unwrap();
    rt.ok(&["share", &id, bid]);
    rt.ok(&["give", &id, bid, "--for", "30s"]);
    let lease = bridge.list()["sessions"][0]["lease"]["lease_id"].clone();
    let receipt = bridge.call(
        "send_input",
        json!({"session_id":id,"lease_id":lease,"seq":1,
        "text":r#"printf 'agent-%s\n' "$shared_probe""#,"ending":"cr"}),
    );
    let result = bridge.call(
        "wait_for",
        json!({"session_id":id,"cursor":receipt["data"]["before"],
        "literal":"agent-board_session_42"}),
    );
    assert_eq!(result["data"]["status"], "matched", "{result}");
    human.wait("agent-board_session_42").unwrap();
    assert_eq!(rt.info()["pid"], pid);
    rt.ok(&["take", &id]);
    bridge.close();
    human.wait("CONTROL").unwrap();
    human.input.write_all(b"exit\r").unwrap();
    human.finish(true).unwrap();
    until(|| rt.info()["state"] == "exited");
    assert_eq!(rt.info()["exit_code"], 0);
    println!(
        "OpenSSH preserved the unsaved shell variable and PID through reattach and MCP handoff."
    );
}

fn check_input(rt: &Runtime) {
    let exe = env::current_exe().unwrap();
    let id = rt.ok(&[
        "run",
        "--name",
        "uart",
        "--serial",
        "--detached",
        "--",
        exe.to_str().unwrap(),
        "--input-child",
    ]);
    until(|| rt.ok(&["log", "uart"]).contains("input-ready"));
    let mut a = Bridge::open(rt, true);
    let mut b = Bridge::open(rt, false);
    let aid = a.list()["bridge_id"].as_str().unwrap().to_owned();
    let bid = b.list()["bridge_id"].as_str().unwrap().to_owned();
    let denied = |args: &[&str]| {
        assert!(
            !rt.cli().args(args).output().unwrap().status.success(),
            "{args:?}"
        )
    };
    let give = ["give", "uart", &aid, "--for", "30s", "--allow-detached"];
    denied(&give);
    rt.ok(&["share", "uart", &aid]);
    rt.ok(&["share", "uart", &bid]);
    denied(&give[..5]);
    denied(&["give", "uart", &aid, "--for", "10801s", "--allow-detached"]);
    rt.ok(&["give", "uart", &aid, "--for", "3h", "--allow-detached"]);
    denied(&["give", "uart", &bid, "--for", "30s", "--allow-detached"]);
    let list = a.list();
    let lease = &list["sessions"][0]["lease"];
    assert_eq!(lease["next_seq"], 1);
    assert!((10_700_000..=10_800_000).contains(&lease["remaining_ms"].as_u64().unwrap()));
    assert_eq!(rt.info()["writer"], aid);
    let report = rt.json(&["doctor", "uart", "--json"]);
    assert_eq!(report["sessions"][0]["input"]["holder"], aid);
    assert_eq!(report["sessions"][0]["input"]["uncertain"], false);
    assert!(
        report["sessions"][0]["input"]["remaining_secs"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(
        a.list()["sessions"][0]["lease"]["lease_id"],
        lease["lease_id"]
    );
    assert!(b.list()["sessions"][0].get("lease").is_none());
    let mut cmd = json!({"session_id":id,"lease_id":lease["lease_id"],"seq":1,"text":"m5-check","ending":"cr"});
    assert_eq!(
        b.call("send_input", cmd.clone())["error"]["code"],
        "write_denied"
    );
    for bad in ["", "a\n", "a\u{7f}", "\u{9b}", "🙂".repeat(1024).as_str()] {
        let mut args = cmd.clone();
        args["text"] = json!(bad);
        assert_eq!(
            a.call("send_input", args)["error"]["code"],
            "invalid_argument"
        );
    }
    let one = a.begin("send_input", cmd.clone());
    let two = a.begin("send_input", cmd.clone());
    let first = a.receive();
    let second = a.receive();
    assert_ne!(first["id"], second["id"]);
    for response in [&first, &second] {
        assert!(response["id"] == one || response["id"] == two);
        let result = a.check("send_input", response);
        assert!(
            result["data"]["written_bytes"] == 9 || result["error"]["code"] == "in_progress",
            "{result}"
        );
    }
    let receipt = a.call("send_input", cmd.clone());
    assert_eq!(receipt["data"]["written_bytes"], 9);
    assert_eq!(receipt["data"]["seq"], 1);
    assert_eq!(receipt["data"]["before"], list["sessions"][0]["end"]);
    let wait = json!({"session_id":id,"cursor":receipt["data"]["before"],"literal":"received-0d"});
    assert_eq!(a.call("wait_for", wait)["data"]["status"], "matched");
    assert_eq!(a.call("send_input", cmd.clone()), receipt);
    cmd["text"] = json!("changed");
    assert_eq!(
        a.call("send_input", cmd.clone())["error"]["code"],
        "sequence_conflict"
    );
    cmd["seq"] = json!(3);
    assert_eq!(
        a.call("send_input", cmd.clone())["error"]["code"],
        "sequence_conflict"
    );
    assert_eq!(a.list()["sessions"][0]["lease"]["next_seq"], 2);
    let key = json!({"session_id":id,"lease_id":lease["lease_id"],"seq":2,"key":"Space"});
    let space = a.call("send_key", key.clone());
    assert_eq!(space["data"]["written_bytes"], 1);
    assert_eq!(space, a.call("send_key", key.clone()));
    rt.ok(&["take", "uart"]);
    assert_eq!(
        a.call("send_key", key.clone())["error"]["code"],
        "lease_expired"
    );
    rt.ok(&["give", "uart", &aid, "--for", "1s", "--allow-detached"]);
    assert_eq!(
        a.call("send_key", key.clone())["error"]["code"],
        "lease_expired"
    );
    until(|| a.list()["sessions"][0].get("lease").is_none());
    rt.ok(&give);
    rt.ok(&["share", "uart", &aid]);
    assert!(a.list()["sessions"][0].get("lease").is_none());
    rt.ok(&give);
    rt.ok(&["revoke", "uart", &aid]);
    assert_eq!(a.call("send_key", key)["error"]["code"], "not_found");
    rt.ok(&["share", "uart", &aid]);
    rt.ok(&give);
    a.close();
    until(|| rt.info()["writer"].is_null());
    rt.ok(&["give", "uart", &bid, "--for", "10s", "--allow-detached"]);
    let last = b.list();
    let mut seq = 1;
    for ending in ["lf", "crlf"] {
        let args = json!({"session_id":id,"lease_id":last["sessions"][0]["lease"]["lease_id"],"seq":seq,"text":"x","ending":ending});
        let result = b.call("send_input", args);
        if cfg!(windows) {
            assert_eq!(result["error"]["code"], "invalid_argument");
            assert_eq!(b.list()["sessions"][0]["lease"]["next_seq"], seq);
        } else {
            assert!(result["data"]["before"].is_string());
            seq += 1;
        }
    }
    let args = json!({"session_id":id,"lease_id":last["sessions"][0]["lease"]["lease_id"],"seq":seq,"text":"!"});
    assert_eq!(b.call("send_input", args)["data"]["written_bytes"], 1);
    until(|| rt.info()["state"] == "exited");
    assert_eq!(
        fs::read(rt.0.path().join("received")).unwrap(),
        if cfg!(windows) {
            b"m5-check\r !".as_slice()
        } else {
            b"m5-check\r x\nx\r\n!"
        }
    );
    b.close();
}

fn check_limits(bridge: &mut Bridge, id: &str) {
    let cursor = bridge.list()["sessions"][0]["end"].clone();
    let mut args = json!({"session_id":id,"cursor":cursor,"literal":"absent","timeout_ms":0});
    assert_eq!(
        bridge.call("wait_for", args.clone())["data"]["status"],
        "timeout"
    );
    args["literal"] = json!("界".repeat(171));
    assert_eq!(
        bridge.call("wait_for", args.clone())["error"]["code"],
        "invalid_argument"
    );
    assert_eq!(
        bridge.call("read_output", json!({"session_id":id,"cursor":"01"}))["error"]["code"],
        "bad_cursor"
    );
    assert_eq!(
        bridge.call(
            "read_output",
            json!({"session_id":id,"cursor":cursor,"max_bytes":3})
        )["error"]["code"],
        "invalid_argument"
    );
    for params in [
        json!({"name":"execute","arguments":{}}),
        json!({"name":"send_input","arguments":{}}),
        json!({"name":"list_sessions","arguments":{"role":"owner"}}),
    ] {
        let result = bridge.rpc("tools/call", params);
        assert!(
            result.get("error").is_some() || result["result"]["isError"] == true,
            "{result}"
        );
    }
}

fn check_cancellation(bridge: &mut Bridge, pending: &Value) {
    // Whichever call arrives fifth must be refused while the others wait.
    let ids: Vec<_> = (0..5)
        .map(|_| bridge.begin("wait_for", pending.clone()))
        .collect();
    let refused = bridge.receive();
    assert_eq!(bridge.check("wait_for", &refused)["error"]["code"], "busy");
    for id in ids {
        if refused["id"] != id {
            bridge.send(json!({"method":"notifications/cancelled", "params":{"requestId":id}}));
        }
    }

    // A zero-timeout wait must get a slot before any original wait expires.
    let mut poll = pending.clone();
    poll["timeout_ms"] = json!(0);
    until(|| {
        let id = bridge.begin("wait_for", poll.clone());
        loop {
            let reply = bridge.receive();
            if reply["id"] == id {
                let result = bridge.check("wait_for", &reply);
                if result["error"]["code"] == "busy" {
                    return false;
                }
                assert_eq!(result["data"]["status"], "timeout");
                return true;
            }
            assert_eq!(
                bridge.check("wait_for", &reply)["error"]["code"],
                "cancelled"
            );
        }
    });
}
