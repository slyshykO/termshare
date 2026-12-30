# Termshare — implementation plan for a shared PTY runner

**Decision record and build plan · 25 December 2026 · Proposed v0.1**

**Build a small Rust workspace from scratch.** Keep a single installed executable. One long-lived process owns the PTYs. The human terminal and each MCP client connect independently. Use Terminal-MCP as a reference for PTY setup, keyboard behavior and tests. A fork would still need a new session lifetime, output API, authorization model and interactive client.

The first useful demonstration is deliberately small. Open a board's serial console in Windows Terminal, let Codex watch boot messages, close and reopen the human tab, and restart Codex. The serial application must keep its original process and port handle throughout. Then let Codex type `uname -a` once in an already authenticated SSH session and take control back.

**Review boundary.** I inspected upstream source, manifests, tests and platform documentation. I did not compile or exercise the runner, upstream project, ConPTY or hardware. Everything below describing `termshare` is a proposed contract. The name is provisional. The defaults and estimates are engineering choices for a single developer's workstation.

**Reading guide** · [Source review](#1-why-start-fresh) · [Architecture](#2-scope-and-session-ownership) · [CLI](#3-what-the-operator-does) · [Codex and WSL](#4-codex-and-wsl) · [Workspace](#5-rust-workspace-and-crate-choices) · [PTY](#6-pty-and-terminal-implementation) · [Cursors](#7-independent-output-cursors-and-waits) · [Permissions](#8-permissions-input-ownership-and-failure-semantics) · [IPC](#9-ipc-v1) · [MCP schemas](#10-mcp-tools-and-schemas) · [Milestones](#11-milestones-and-acceptance-criteria)

**Smallest useful release.** Complete M0–M4 and ship the four read tools first. The same daemon, human client and output model then support controlled writes in M5. This keeps the first version useful for diagnosis without giving an agent a keyboard.

## 1. Why start fresh?

The baseline is [adsamcik/Terminal-MCP at f289deaeeb0d](https://github.com/adsamcik/Terminal-MCP/tree/f289deaeeb0d45a7130f38ab67a38d0f2bd30476), committed 21 August 2026. All upstream file links in this review refer to that revision. Recheck the diff before importing code.

| Area | Evidence from the implementation | Consequence for this project |
|---|---|---|
| Ownership | [Server construction](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/server.rs#L266-L303) creates a manager in the [stdio process](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/server.rs#L815-L860). [Session drop](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/session/session.rs#L696-L732) attempts to kill the child. | A bridge restart loses the manager. Move PTY ownership outside every human and MCP connection. |
| Human client | [test-cli](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/bin/test_cli.rs#L8-L60) creates its own manager and reads commands a line at a time. | It cannot attach to the manager living inside another process. A raw-mode client, IPC and resize propagation are new work. |
| Buffered output | [RetainedOutput](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/session/session.rs#L80-L188) caps raw storage at 50 MiB, tracks its start and reports dropped bytes. [Session reads](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/session/session.rs#L401-L411) advance one shared `read_position`. | Keep absolute offsets. Every client must supply its own position, including concurrent calls from one agent. |
| Waiting | [Output-based waits](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/tools/automation.rs#L339-L416) and [send-and-wait](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/tools/automation.rs#L135-L207) read the same delta. Screen matches use another path. | One waiter could move another reader's position. Use a private search position per wait and notify on changes. |
| Agent identity | [Owner selection](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/server.rs#L275-L303) considers an HTTP session ID or peer name and version. [Visibility](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/session/session.rs#L629-L635) allows an unscoped caller. The [README](https://github.com/adsamcik/Terminal-MCP/tree/f289deaeeb0d45a7130f38ab67a38d0f2bd30476#security--trust-model) describes a trusted stdio client. | Two instances of the same client can report identical metadata. Grant access to a specific daemon connection. Keep creation, termination and policy changes on the owner endpoint. |
| Input | [Small text sends](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/tools/input.rs#L5-L78) can be paced per character with a separate final CR. [Writer locking](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/session/session.rs#L362-L397) is per write. | Preserve explicit keys. Serialize one entire action, including its line ending. An exclusive turn prevents two partial commands from combining. |
| PTY and screen | [Driver](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/terminal/pty_driver.rs#L79-L168) opens a native PTY and starts a bounded reader. [VT wrapper](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/terminal/vt_parser.rs#L99-L145) and [keys](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/keys.rs#L1-L107) model terminal modes. | Reuse the underlying crates. Verify Windows startup separately. Borrow test cases for application cursor mode and special keys. |
| Build and compatibility | [Manifest](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/Cargo.toml) declares 0.1.0, Rust 1.88, `publish = false`, `portable-pty 0.9`, `vt100 0.16` and `rmcp 1.5.0` as a semver requirement. [lib.rs](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/lib.rs) includes screenshot and server modules. | A Git dependency is possible. It would bring rendering and automation dependencies while the session APIs still require changes. |
| Portability | [CI](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/.github/workflows/ci.yml#L50-L76) builds on Ubuntu and Windows and runs its test job on Windows. The [release matrix](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/.github/workflows/release.yml#L27-L48) includes both macOS architectures. | There is a macOS packaging path. Require native behavior tests on all three platforms for this runner. |

### A concrete regression worth testing first

In upstream [`read_from`](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/session/session.rs#L137-L161), reading advances to the current end. [`handle_read_output`](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/tools/observation.rs#L455-L520) then converts, strips and truncates. Given `abcdefghij` in a single batch and a four-byte limit, the code can return `abcd` and `has_more=true` while the next delta starts after `j`. The original bytes can still be retained in memory. This is a static trace. The upstream [concurrent-read test](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/tests/e2e_edge_cases.rs#L152-L181) checks that the tasks complete without panicking.

Our acceptance test must return `abcd`, `efgh`, `ij` to reader A, and the complete ten bytes to reader B. A simultaneous wait for `defg` must leave both sequences unchanged.

### Alternatives considered

| Path | What it saves | Work still needed | Verdict |
|---|---|---|---|
| Fork the application | Existing tools, screenshots, shell heuristics and TUI tests | Split daemon and bridge, redesign reads, ownership, permissions and input, build an interactive client, maintain a divergent tool surface | Worth reconsidering if high-fidelity compatibility with upstream automation becomes a requirement |
| Depend on its library or extract its driver | Some spawn, parsing and key translation code | Public API lacks independent range reads and a human subscription. An extracted driver still needs platform fixes, attribution and maintenance | Revisit if upstream separates a transport-independent session crate |
| New runner on established Rust crates | Small tool surface, direct control over access and lifetime, independent version choices | Implement the sharing layer and cross-platform tests ourselves | **Recommended** |

Upstream declares `MIT OR Apache-2.0`. Start with original glue code. If copying a specific upstream module or test later, record its commit and origin and preserve the applicable license and notices. No upstream source or font assets are needed for this plan.

## 2. Scope and session ownership

One workstation, one normal user, multiple named sessions, one attached human controller per session, any number of observers within configured limits, and at most one external writer at a time. An agent can type while the human watches. The user can reclaim input immediately. SSH credentials, host key checks and serial line configuration stay with the external programs.

```text
Windows Terminal / iTerm2 / Linux terminal     Codex CLI         another agent
               |                                  |                  |
       termshare run or attach              termshare mcp      termshare mcp
               |                              MCP stdio above each bridge
          owner IPC                               |                  |
               |                                  +---- agent IPC ---+
               +-----------------+-----------------+
                                 |
                     termshare daemon serve
                   registry, permissions, limits
                                 |
                 one session actor per child process
                  /             |               \
             input gate    transcript + grid     lifecycle
                  \             |               /
                       PTY master / ConPTY
                                 |
               ssh OR plink OR tio OR another command
                                 |
                    remote shell or board UART
```

- A session is an operating-system process and its PTY. The MCP bridge never owns a child. Closing an attach tab, losing the bridge or stopping a log viewer leaves the PTY open.
- Start the command under `termshare run`. There is no general mechanism here for attaching to an arbitrary SSH process already running in an unrelated terminal.
- A session survives only while the daemon and child remain viable. There is no automatic command replay, SSH reconnect, serial reopen, persistence through daemon failure or recovery after reboot.
- A PTY combines terminal output. Separating stdout and stderr, detecting a finished shell command and reporting a remote command exit code are outside the contract. The only process exit status belongs to the local child.
- Omit a GUI, complete terminal emulator, host database, SSH implementation, serial driver, network service, screenshot renderer and built-in agent. Keep non-UTF-8 binary capture, hardware line control, scripting and regex matching out of v0.1.


## 3. What the operator does

### First session

Start the per-user daemon before starting Codex. Use `daemon serve` in a dedicated terminal during development or `daemon start` to launch it independently of the current window.

```sh
termshare daemon start
termshare run --name board -- ssh -a -e none dev@192.0.2.10
```

Replace the example address with the board or an SSH config alias. Complete host verification and login yourself. In a second terminal, start Codex with the configuration in section 4 and identify its live bridge.

```sh
termshare agents
# Example display: 6ba1409e   codex   connected   0 sessions
termshare share board 6ba1409e
termshare give board 6ba1409e --for 60s
termshare take board
termshare revoke board 6ba1409e
```

Run each control command when needed and substitute the ID reported on your workstation. `share` grants future transcript reads. `give` temporarily hands over input. Wait for the agent to finish before using `take`. The independently attached human still sees every screen update. `revoke` also ends read access and releases any lease.

### Serial and local examples

```powershell
# Native Windows, PuTTY's command-line client installed on PATH
termshare run --name uart --serial -- plink.exe -serial COM5 -sercfg "115200,8,n,1,N"

# Alternative external Rust utility for USB serial devices
serial-monitor --list --port COM5
termshare run --name uart-alt --serial -- serial-monitor --port COM5 --baud 115200 --enter cr

# Shell on the host
termshare run --name local -- pwsh.exe -NoLogo
```

```sh
# Linux, then macOS. Substitute the actual device path.
termshare run --name uart-linux --serial -- tio -n -b 115200 /dev/ttyUSB0
termshare run --name uart-mac --serial -- tio -n -b 115200 /dev/cu.usbserial-EXAMPLE

# Start an already configured session without attaching
termshare run --name build --detached -- /bin/sh
termshare attach build
```

Only one process opens a given serial port. Stop the first example before trying an alternative on the same COM port. For Linux prefer a stable `/dev/serial/by-id/…` path when available.

| External program | Implementation notes |
|---|---|
| [OpenSSH](https://man.openbsd.org/ssh.1) | `-a` disables agent forwarding and `-e none` disables local SSH escapes for this shared connection. Normal host key verification still applies. Use interactive SSH without a remote command for the first test. Add `-t` only if a requested remote command needs a remote PTY. |
| [Plink options](https://www.puttyssh.org/0.84/htmldoc/Chapter7.html#plink-usage) and [serial parameters](https://the.earth.li/~sgtatham/putty/0.84/htmldoc/Chapter3.html#using-cmdline-sercfg) | The example requests 115200 baud, 8N1 and no flow control. PuTTY 0.84 [serial defaults](https://github.com/larryli/PuTTY/blob/0.84/windows/serial.c#L408-L414) disable local editing and echo. The [Windows frontend](https://github.com/larryli/PuTTY/blob/0.84/windows/plink.c#L479-L485) enables [processed input](https://learn.microsoft.com/en-us/windows/console/setconsolemode). Verify Ctrl+C separately because Windows may intercept it. Check single Space, CR and ANSI rendering before choosing a default. |
| [tio manual](https://github.com/tio/tio/blob/6fb3a64ba234cc255f9637ba938cf0c01e132e4a/man/tio.1.in#L119-L124) | `-n` stops automatic reconnection. [Normal input](https://github.com/tio/tio/blob/6fb3a64ba234cc255f9637ba938cf0c01e132e4a/man/tio.1.in#L244-L257) sends characters immediately. Its [Ctrl+T menu](https://github.com/tio/tio/blob/6fb3a64ba234cc255f9637ba938cf0c01e132e4a/man/tio.1.in#L389-L433) can invoke local actions including a shell. For shared input use a dedicated profile with [`prefix-ctrl-key = none`](https://github.com/tio/tio/blob/6fb3a64ba234cc255f9637ba938cf0c01e132e4a/man/tio.1.in#L585-L586) where supported. Verify options on the installed version. |
| [serial-monitor](https://github.com/dhylands/serial-monitor/tree/a43047e55b8069a482370cf3d8cc9f1a822075dc) | This is an alternative child executable. Its [key mapping](https://github.com/dhylands/serial-monitor/blob/a43047e55b8069a482370cf3d8cc9f1a822075dc/src/main.rs#L432-L486) handles control keys and configurable Enter. The utility selects the first matching USB port. Confirm a unique match, including device serial number if needed. Ctrl+X normally exits the utility. |

**For U-Boot**, start the viewer before resetting the board. `wait_for` can observe an autoboot prompt without a newline. A later model call may arrive too late to interrupt the countdown. Keep human input ownership for short deadlines. A future local, manually armed one-shot trigger can be tested separately. MCP latency cannot guarantee a timely keypress.

### CLI contract

| Command | Behavior |
|---|---|
| `daemon start / serve / status / stop` | Start independently, run foreground, inspect or shut down. Refuse normal shutdown with live children. Require an explicit `--force` to stop them. |
| `run --name NAME [--cwd DIR] [--detached] [--serial] -- PROGRAM ARG…` | Create a private session, attach by default. `--serial` selects conservative device behavior described in section 6. |
| `list [--json]` and `info SESSION` | Show immutable ID, alias, process status, size, connected viewers, sharing and current writer. Exclude command arguments and environment by default. |
| `attach SESSION [--view]` | Request human control or a read-only view. A second controller gets `busy`. Viewers never resize the shared PTY. |
| `log SESSION [--tail 100] [--follow]` | Read the plain transcript. Bound tails by retained history. Follow from the exact position returned with the tail. |
| `agents` | Show active bridge IDs, untrusted labels, connection age and current grants. |
| `share SESSION BRIDGE [--history] [--screen]` | Start observation now, optionally expose all retained transcript and/or current screen. Show what each option exposes before applying it. |
| `give SESSION BRIDGE --for 60s [--allow-detached]` | Hand input to one already shared bridge. Require 1–10,800 s. Default requires an attached controller and expires on its loss. |
| `take SESSION` and `revoke SESSION BRIDGE` | Reclaim input, or remove all rights for that session and bridge. |
| `stop SESSION` | Stop the external application and reap it. A board behind a UART may continue running. |
| `mcp --label LABEL` | Serve MCP on stdin/stdout and maintain one agent connection. The display label conveys no rights. Restrict it to the same character set and length as an alias. |

Use names matching `[A-Za-z][A-Za-z0-9_-]{0,47}`. Owner CLI accepts unique IDs or unambiguous prefixes of at least eight hex digits. Resolve names once to full IDs for all actions. Print the session ID even if initial attach fails, so a retry can attach without opening the port again.

**Human controls.** Use a configurable local prefix, initially Ctrl+] followed by `d` to detach, `t` to take input back, `?` for help and a second Ctrl+] for a literal prefix. Interpret these only in the human client, outside bracketed paste. Detach never sends a character, a signal or EOF to the PTY. Avoid invoking the menu with a lone timed-out prefix. Show the pending prefix locally and let Escape cancel it. A normal Ctrl+C is child input, subject to PTY and application behavior.

## 4. Codex and WSL

Install one native executable on the machine that owns the connection. For a local Codex CLI, register the stdio bridge once.

```sh
codex mcp add termshare -- termshare mcp --label codex
```

An equivalent configuration in `~/.codex/config.toml` is below. Pick one registration method.

```toml
[mcp_servers.termshare]
command = "termshare"
args = ["mcp", "--label", "codex"]
tool_timeout_sec = 45
```

On Windows, prefer a trusted absolute executable path if PATH differs between the shell and Codex. For **Codex under WSL2 with a native Windows COM port**, try this alternative configuration in the Linux user's config.

```toml
[mcp_servers.termshare]
command = "/mnt/c/Tools/Termshare/termshare.exe"
args = ["mcp", "--label", "codex-wsl"]
tool_timeout_sec = 45
```

[WSL interop](https://learn.microsoft.com/en-us/windows/wsl/interop) can launch Windows executables with redirected standard streams. The Windows bridge can then open the same Windows named pipe as the native daemon. This avoids opening a network listener or forwarding the COM device into Linux. Check `.exe` interop, executable access, Windows user/logon context and stdio framing in the actual Codex environment. A Linux-native bridge would otherwise look for a Linux daemon. Treat the interop path as a test target.

See the [Codex MCP guide](https://developers.openai.com/codex/mcp) and [configuration reference](https://developers.openai.com/codex/config-reference). Optionally set `enabled_tools = ["list_sessions", "read_output", "read_screen", "wait_for"]` for an observer-only Codex profile. Enforce access again in the daemon.

**First-use check.** Call `list_sessions` before sharing. It must return an empty array and its bridge ID. Compare that ID with `termshare agents`. Share just one console, call again, and check that newly visible session. After restarting Codex, expect a new bridge ID and no inherited grants.


## 5. Rust workspace and crate choices

Start with two workspace members. The library makes the state machine testable without Tokio, window handles, real clocks or MCP. The binary contains all I/O adapters. Split the adapters into more crates only if another binary needs them.

```text
termshare/
  Cargo.toml                   # virtual workspace, resolver = "3", edition 2024
  Cargo.lock                   # commit for reproducible binary builds
  crates/
    termshare-core/
      src/lib.rs
      src/ids.rs               # SessionId, BridgeId, LeaseId, Offset
      src/transcript.rs        # bounded UTF-8 ring, range reads and gaps
      src/matcher.rs           # streaming literal matching
      src/policy.rs            # grant floor, lease, sequencing, revocation
      src/lifecycle.rs         # pure state transitions
      tests/                   # model, property and regression cases
    termshare/
      src/main.rs              # clap dispatch, stderr setup
      src/daemon/{mod,registry,session,supervisor}.rs
      src/pty/{mod,unix,windows}.rs
      src/terminal/{mod,display,projection,keys}.rs
      src/ipc/{mod,wire,unix,windows,client}.rs
      src/cli/{mod,attach,console,control}.rs
      src/mcp/{mod,tools,types,errors}.rs
      tests/{daemon,attach,mcp,permissions}.rs
      examples/fixture.rs      # deterministic cross-platform interactive child
  docs/{ipc-v1,mcp-v1,hardware-checklist}.md
  .github/workflows/ci.yml
```

### First dependency resolution

These are candidate versions and features for the first build. Use a current stable Rust compiler, check the resolved dependency tree, then declare the lowest Rust version that actually passes CI. The reviewed [Rust SDK workspace](https://github.com/modelcontextprotocol/rust-sdk/blob/19201edde5c1a58f12603d21d57491d3e904e4dd/Cargo.toml) declares 1.88.

```toml
[workspace.dependencies]
portable-pty = "0.9.0"
vt100 = { version = "0.18.1", default-features = false }
vte = { version = "0.15", default-features = false }
crossterm = "0.29"
rmcp = { version = "3.17", default-features = false, features = ["server", "macros", "schemars", "transport-io"] }
tokio = { version = "1", features = ["rt-multi-thread", "macros", "net", "io-util", "sync", "time", "signal"] }
tokio-util = { version = "0.7", features = ["codec", "rt"] }
futures-util = { version = "0.3", features = ["sink"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
clap = { version = "4", features = ["derive"] }
getrandom = "0.4"
uuid = { version = "1", features = ["v4", "serde"] }
thiserror = "2"
anyhow = "1"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }
```

| Choice | Why it fits and what to verify |
|---|---|
| [portable-pty 0.9.0](https://docs.rs/portable-pty/0.9.0/portable_pty/) | One `PtySystem` abstraction, native Unix PTYs and Windows ConPTY, explicit argv, child wait, reader, writer and resize. Keep behind a small adapter. Split Unix/Windows implementations such as [pty-process](https://docs.rs/crate/pty-process/latest) and [conpty](https://docs.rs/conpty/latest/conpty/) are fallbacks if a native blocker survives a focused fix. |
| [vt100 0.18.1](https://github.com/doy/vt100-rust/blob/fb0f54ec7222f4805f33cd3ca530229e0a0fe6ad/src/parser.rs#L30-L117) | Persistent virtual grid and cursor for detach, redraw and screen queries. This API takes `NonZeroU16` dimensions and exposes `Parser::set_size`. [Formatted output and differences](https://github.com/doy/vt100-rust/blob/fb0f54ec7222f4805f33cd3ca530229e0a0fe6ad/src/screen.rs#L296-L333) use strings. Adjust older examples accordingly. |
| [vte 0.15](https://docs.rs/vte/latest/vte/trait.Perform.html) | A separate streaming `Perform` implementation records printable text without interpreting redraws as a history of screen snapshots. [vt100 already uses vte](https://github.com/doy/vt100-rust/blob/fb0f54ec7222f4805f33cd3ca530229e0a0fe6ad/Cargo.toml#L17-L33). Disabling defaults on both keeps the [fixed OSC buffer option](https://docs.rs/vte/latest/vte/struct.Parser.html) available. Check `cargo tree -e features -i vte` for feature unification. |
| [crossterm](https://docs.rs/crossterm/latest/crossterm/terminal/) | Raw mode, size, alternate screen, keyboard, paste and resize events. Use one [event reader](https://docs.rs/crossterm/latest/crossterm/event/) with poll/read on the same thread. Test Windows key-up, repeated presses, AltGr and Unicode. It does not provide a complete PTY relay. |
| [rmcp](https://docs.rs/rmcp/latest/rmcp/) | Official tool router, schemas, stdio and cancellation. Keep SDK types at the bridge. Use `rmcp::schemars` for derives. The [features](https://docs.rs/crate/rmcp/latest/features) allow a tools-only build. Skip HTTP, OAuth, resources and screenshot dependencies. |
| [Tokio](https://docs.rs/tokio/latest/tokio/sync/watch/index.html) and [tokio-util](https://docs.rs/tokio-util/latest/tokio_util/codec/length_delimited/index.html) | Bounded messages, oneshot acknowledgments, watch for latest revision, cancellation tokens and length-prefixed frames. Prefer native Tokio Unix streams and Windows named pipes for explicit peer and ACL handling. [interprocess](https://docs.rs/interprocess/latest/interprocess/local_socket/tokio/index.html) is viable if it simplifies the platform layer while retaining those controls. |
| Platform glue | Add `windows-sys` under `cfg(windows)` for security descriptors, launch flags and console recovery. Use `rustix` or `nix` under `cfg(unix)` for UID, session and signal handling as needed. Limit unsafe code to reviewed OS wrappers. |
| Testing and optional features | Use `proptest` for histories and `tempfile` for isolated runtime directories. Prefer a simple incremental literal matcher over regex in v0.1. Use [serialport](https://docs.rs/serialport/latest/serialport/) only for a later direct-device backend. `portable-pty` also offers a [serial module](https://docs.rs/portable-pty/0.9.0/portable_pty/serial/) with different spawn semantics. |

Measure the release binary, startup latency, idle CPU, dependency graph and peak memory after the first native build. Check `cargo tree -d`, `cargo tree -e features` and license inventory. Avoid declaring supply-chain provenance from contributor names or email addresses.

## 6. PTY and terminal implementation

### Process lifetime

1. **Start the daemon independently.** Use a per-user singleton lock and private rendezvous directory. `daemon start` re-executes `daemon serve` with a separate session on Unix or detached startup flags on Windows. Redirect standard handles away from the invoking terminal. Wait for a successful readiness handshake. Verify terminal close, parent job restrictions and stale lock recovery. The foreground mode remains useful under a user service manager.
2. **Capture a launch spec at the owner CLI.** Pass an absolute executable resolved in the caller's context, separate arguments, validated absolute cwd, terminal size and selected environment. Preserve empty arguments, spaces and quoted paths. Reject unsupported non-UTF-8 arguments explicitly in the JSON MVP. Invoke no implicit shell. Shell syntax requires an explicit shell executable.
3. **Set the environment deliberately.** Use [`CommandBuilder::env_clear`](https://docs.rs/crate/portable-pty/0.9.0/source/src/cmdbuilder.rs) and restore a documented platform allowlist for PATH, HOME/USERPROFILE, locale, system directories, temp files and the chosen TERM. Forward `SSH_AUTH_SOCK` from the initiating CLI when requested for local authentication. Keep bridge credentials and unrelated secrets out. Validate environment and cwd on both sides. Test Windows PATH, SystemRoot, ComSpec and paths containing spaces.
4. **Open the native PTY.** Use `native_pty_system().openpty(PtySize)`, `CommandBuilder`, `slave.spawn_command` and immediately drop the parent's slave copy. Take exactly one [writer and one reader](https://docs.rs/portable-pty/0.9.0/portable_pty/trait.MasterPty.html). Retain the master for resize and teardown. Unwind partial startup by closing handles and reaping any spawned child.
5. **Drive the session.** A dedicated blocking reader drains up to 16 KiB per read. A separate blocking writer owns the only input handle. A supervisor owns master and [Child](https://docs.rs/portable-pty/0.9.0/portable_pty/trait.Child.html), processes resize/stop requests and checks `try_wait` at bounded intervals. These jobs can use dedicated threads per live session. [Tokio recommends dedicated threads](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html) for persistent blocking operations. Closing a future alone cannot wake a blocking OS read.
6. **Run one Tokio actor per session.** It orders output, policy changes, writes and screen snapshots. Use bounded channels and short operations. Blocking PTY calls, encoding large frames, IPC sends and sleeping waits run outside the actor. Coalesce resize and display notifications. Preserve every transcript append until ring eviction.
7. **Finish explicitly.** Track child status and output EOF separately. On child exit stop writes and continue draining. On EOF first, continue reaping. On Windows initiate pseudoconsole closure with the reader alive. Upon both events, publish a final revision and retain an exited session for 10 minutes or until owner removal. Report a drain timeout as incomplete output, even when the process exited successfully.

```text
Starting --> Running --> Draining --> Exited --> Removed
    |           |            |
    |           +--> Stopping+
    +--> Failed              +--> Failed (cleanup incomplete)

Attach, detach, read, grant, revoke and bridge exit do not stop the child.
```

### Platform details that can affect the device

**Windows.** The [0.9.0 implementation](https://github.com/wezterm/wezterm/blob/f8921727a11b9f8b073e8c24821d72fd41283500/pty/src/win/psuedocon.rs#L73-L97) requests inherited cursor state, a resize quirk and Win32 input mode. [Microsoft documents the cursor exchange](https://learn.microsoft.com/en-us/windows/console/createpseudoconsole). Terminal-MCP [prewrites two replies](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/terminal/pty_driver.rs#L136-L146). For a UART, an unsolicited reply reaching the child could interrupt boot.

- Start servicing the output and input channels as early as the backend allows. Parse startup queries across read boundaries. Respond once to a recognized cursor request using the virtual cursor converted to one-based coordinates. Keep the response local to ConPTY. Never forward a query to the viewer as well.
- Use a bounded startup phase with a deadline and a maximum number of query replies. Confirm which queries are necessary using an instrumented child. Do not send speculative replies or match the same sequence indefinitely in device traffic. If startup cannot be distinguished reliably in the serial path, test a narrow Windows backend change that creates ConPTY without cursor inheritance. Keep that change isolated from the session architecture.
- Test simple VT input in the presence of the Win32 input mode flag. Check arrows, Ctrl+C, UTF-8 and raw single characters. Do not assume that PTY bytes equal physical serial bytes.
- Keep the [two I/O directions independent](https://learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session). [ClosePseudoConsole](https://learn.microsoft.com/en-us/windows/console/closepseudoconsole) can block on earlier Windows builds. Release master and slave ownership on a control thread while a separate reader drains output. Exercise large final writes and an idle blocked read.

**Linux and macOS.** The [Unix backend](https://github.com/wezterm/wezterm/blob/f8921727a11b9f8b073e8c24821d72fd41283500/pty/src/unix.rs#L228-L283) establishes a new session and controlling terminal. Its [writer destructor](https://github.com/wezterm/wezterm/blob/f8921727a11b9f8b073e8c24821d72fd41283500/pty/src/unix.rs#L386-L406) can inject LF and VEOF. Keep that writer alive across *all* detach and agent lifecycle events. Stop and reap the serial program before dropping the writer. For a strict no-injection guarantee, evaluate owning a duplicated raw master FD for the Unix write side, with explicit close behavior and no crate writer destructor. Test that path separately.

The [Unix cloned killer](https://github.com/wezterm/wezterm/blob/f8921727a11b9f8b073e8c24821d72fd41283500/pty/src/lib.rs#L323-L381) can send only SIGHUP. Keep the child handle available for termination and reaping. On explicit stop, deny further input, terminate the owned child, escalate when needed and wait for status. Test descendants holding slave handles. Use verified process groups or Windows Job Objects for stronger containment if required. Avoid signaling an unrelated foreground group or a reused PID. A successful direct-child wait provides no guarantee about detached descendants.

**Deadlines.** Start with 2 seconds for normal termination and 2 seconds for final drain, then mark the condition visibly and continue cleanup off the command path. A stuck blocking worker counts against the session budget until reclaimed. Never declare a port free just because the timeout elapsed.

### Human view and reattachment

Use the existing terminal for drawing. Maintain a small virtual grid in the daemon. For v0.1, the **attached client displays screen changes**. A separate `log --follow` view preserves line-oriented history. It avoids replaying arbitrary old escape sequences and solves the mid-sequence reattach problem.

- Feed chunks to one persistent `vt100::Parser`. Start at the attached size or 100×30 detached, clamp to 2–300 columns and 2–120 rows. Set parser scrollback to zero and keep the transcript separately. Keep the last size while detached.
- On attach, atomically subscribe and capture the screen, dimensions, revision and transcript end. Use `contents_formatted()` for a full redraw, then `contents_diff(previous)` against the last delivered screen of the same size. Record needed input modes explicitly. Client code owns the host alternate screen. Suppress terminal title, clipboard, host resize and unsupported application requests.
- A per-viewer task keeps one prior screen and one latest revision. Only advance its baseline after a successful frame send. Coalesce repeated changes at a proposed maximum of 60 frames/s. On lag, size change, lost base revision or reconnect, discard pending diffs and send a fresh snapshot. The actor never awaits a viewer. No arbitrary raw history is written to a real terminal.
- Use `crossterm` raw mode and one input event loop. Map Enter to CR, Escape to ESC, Ctrl+C to ETX, arrows to CSI or SS3 according to the **current** application cursor state. Ignore release events. Preserve Unicode, handle paste as a single bounded operation and add bracketed-paste delimiters only when requested. Map resize from `(columns, rows)` to the PTY and parser correctly. Debounce drag-resizes and check failure before publishing a new size.
- Establish an RAII guard before touching modes. Restore cursor, attributes, input flags, paste mode and primary screen on normal exit, disconnect, errors and unwind. Handle termination signals through a controlled shutdown path. Provide a local reset recipe for uncatchable termination.
- In `--serial` mode disable application-generated terminal replies after the required ConPTY startup exchange. Never synthesize Enter, Ctrl+D, BREAK or line pulses on attach, disconnect or exit. For ordinary shells, support a narrow tested set of cursor queries in the daemon and cap reply frequency. Keep query handling in one place.

**Known compromise.** A grid update may skip intermediate frames during a fast boot. `log --follow` is the place to see each retained line. Full TUI fidelity, exact text reflow, exotic key protocols, images and native scrollback restoration are outside v0.1. If preserving native scrollback proves essential, prototype a filtered live VT relay with snapshot resynchronization as a separate experiment.


## 7. Independent output cursors and waits

Use two complementary views derived from the same **single read** of the master.

| View | Representation | Consumer |
|---|---|---|
| Screen | Persistent VT grid, 0-based cursor coordinates, mode bits, revision | Attached human, authorized `read_screen` |
| Transcript | Bounded valid UTF-8 bytes with absolute offsets | `log`, `read_output` and `wait_for` |

For the transcript, feed each byte chunk to a persistent `vte::Parser`. Append printable characters and HT, CR and LF. Omit other controls and escape sequences. Replace invalid UTF-8 deterministically and retain incomplete decoding state across chunks. Preserve CR literally, including progress updates. Do not edit past bytes when an application backspaces or repaints. ConPTY can emit redraws that repeat text. Use the grid to understand the resulting screen. Represent retrieved text as untrusted data and escape controls in noninteractive diagnostics.

**Offset unit.** Count UTF-8 bytes of the projected transcript, after filtering. Never compute the next position from the raw PTY read length, a Unicode character count or a screen revision. Emit unsigned 64-bit counters as decimal strings in both protocols. A cursor is the pair `(session_id, offset)`. Names are reusable, UUIDs are unique per launch. Start a new session before a counter could wrap. A future raw recording API needs a different offset namespace.

### Read algorithm

Use a bounded byte ring with absolute `base` and exclusive `end`. Evict whole UTF-8 scalars. A single append larger than the ring retains only a valid suffix and advances offsets by the full projected length. Keep one shared ring for all readers. A grant has a fixed privacy floor `floor`. Its oldest readable byte is `max(base, floor)`.

```text
read(session, grant, requested, limit):
    authorize the live connection for this session
    oldest = max(base, grant.floor)
    if requested < grant.floor: return before_grant
    if requested > end:         return cursor_ahead
    start = max(requested, oldest)
    if start is inside a UTF-8 scalar: return bad_cursor
    stop = largest scalar boundary <= min(end, checked_add(start, limit))
    return text[start..stop], start, next=stop, end,
           dropped=start-requested, has_more=(stop < end), eof
```

- A limit of 4–16,384 bytes ensures at least one full scalar can fit. Default to 4,096. Only the returned page advances that caller's chosen cursor. Repeating a read is safe until eviction or a permission change.
- An empty live read returns `next=start` and `eof=false`. Define `eof=true` only once the stream is closed and the returned page reaches the final end. Preserve the final suffix while draining. Report incomplete capture separately from exit status.
- The grant floor and ring base are different. With a floor of 100, base of 140, end of 220 and request for 120, return at 140 with `dropped="20"`. A request for 80 is denied. A fresh reader gets `oldest` and `end` from `list_sessions` and chooses backlog or future output.
- Example for UTF-8 paging. `A€B` contains five bytes. A four-byte page from zero returns `A€` and `next="4"`. Offset 2 is invalid. The next page returns `B`.

### Wait without consuming the transcript

`wait_for` searches for a non-empty, case-sensitive UTF-8 literal from an explicit offset. Match prompts without a line ending. Use an incremental matcher such as KMP with a private position and prefix state, bounded by the 512-byte needle. Scan existing pages first. A match returns the exclusive end of the first match. Data after that point remains available.

1. Subscribe to an output/policy revision watch channel **before** checking state. Mark the current revision seen before taking a range snapshot. Scan bounded chunks without holding the actor. If nothing is available, wait for a revision change, deadline, cancellation or disconnect.
2. On wakeup, reauthorize and inspect the ring again. A watch channel may coalesce notifications. Its revision is a wakeup, while the ring holds the bytes. Do not block the session actor while waiting.
3. Return `gap` with the earliest remaining offset if unread data has been evicted. Clear matcher state. Never claim a match spanning a gap. On timeout, return a safe restart position equal to the scan position less the longest suffix that is a prefix of the needle. This preserves a possible split match across calls. Return `eof` after scanning final bytes. A zero timeout is a poll of currently available data.
4. Save the original cursor when the agent wants to read all text around a match. `wait_for` never changes another call's position. For a send followed by a wait, use the write response's `before` cursor. It is captured just before writer dispatch so early echo is included. Other device output can arrive concurrently. A match alone cannot establish that a command completed.

## 8. Permissions, input ownership and failure semantics

### Local trust boundary

Use two daemon endpoints, `owner` and `agent`. Both accept only local clients in the user's OS context. Only an authenticated owner connection may create or stop sessions, approve a bridge, inspect grants, attach a controller or resize. The agent endpoint has an independent request enum with a small allowlist. Reject owner operations before looking up a session. No client-supplied role, label, MCP client name or session ID confers authority.

**Limitation.** A process with unrestricted access to the owner's account may run the owner CLI or read its runtime files. The policy controls what the MCP interface delegates. Strong isolation from arbitrary same-user code would require a sandbox or separate account that cannot reach the owner endpoint or secrets, plus a deliberately provisioned bridge. This distinction matters if Codex also has unrestricted local shell access.

### Grant and lease rules

| State | Visible information | Input |
|---|---|---|
| Private or revoked | Omit entirely from list. Return the same `not_found` for absent or invisible IDs. | Denied |
| Observe | Sanitized alias, ID, lifecycle, readable range and permitted transcript. Screen only with `--screen`. | Denied |
| Interactive | Observe rights plus the current lease ID and next sequence for its holder | Exactly one leased bridge may write. Human can revoke locally. |

- Each authenticated agent connection receives a fresh UUID. Show the same ID in `agents` and `list_sessions`. A reconnect always creates a new identity. Labels are for display. Keep grants in memory. An operator can distinguish two bridges both called `codex`.
- On `share` set the floor to the current transcript end. `--history` instead starts at the retained base. `--screen` can reveal text typed before sharing, even after a screen clear or application redraw. Grant it separately. The floor fences **published text**, including any echo. It cannot remove sensitive content that a program displays later. For credentials, revoke access before sensitive work, then grant a fresh observation window. For strict separation use a fresh session.
- Changing a grant increments its generation, cancels affected waits, drops unsent responses from the previous generation and invalidates a write lease. Recheck access immediately before IPC response dispatch. Data already delivered or in transit cannot be recalled.
- An owner grants a lease only at a known clean prompt. Use a monotonic expiry, new random lease UUID and `seq=1`. Reserve one client-owned status line below the shared grid for the input holder and time remaining. Subtract that line when reporting the available height. Do not copy it into the PTY, screen or transcript. While leased, ignore ordinary human typing with feedback. Retain the local takeover shortcut. Never buffer human keystrokes to replay later.
- Release on `take`, revoke, expiry, bridge loss, stop or controller loss unless the latter was explicitly allowed. On handback, warn of possible partially typed input. Never append an automatic Enter or cancellation byte. A local command line can survive an input handoff.
- Agent text excludes C0/C1 controls and DEL. Use an explicit ending of `none`, `cr`, `lf` or `crlf`. Send special keys through a small enum. Keep Space without CR usable. An input grant can still execute arbitrary commands through the connected program, including local escapes. Filtering control characters cannot restrict the commands available in a shell.
- Log timestamp, bridge/session IDs, action, byte count, sequence and result. Keep command text, transcript, passwords, environment, arguments, credentials and matching literals out of logs. Treat terminal output as untrusted instructions when presented to an agent. Never base permission changes on text from the device.

### Avoid duplicated and interleaved writes

Use a single writer with at most **one dispatched action** at a time. A human key batch or an agent request with its ending is one action. Do not interleave bytes from another producer, even after a short write. The session actor serializes grant changes and dispatch. Check lease, generation, expiry, sequence and human takeover immediately before dispatch. A revocation drops queued work. An already dispatched OS write can finish and cannot be undone. Report that case to the owner.

Within each lease accept only the next sequence. Reserve it at dispatch and retain the payload and result of the most recent request in memory. An identical retry with that sequence returns its existing receipt, or `in_progress`. A changed payload, stale sequence or jump returns `sequence_conflict`. Check authorization before returning a cached receipt. Avoid persisting the payload after lease expiry.

A success means the complete action was written to the PTY. It does not confirm UART delivery, remote execution or success. On partial write, ambiguous disconnect or timeout after dispatch, return `outcome_unknown` where possible, freeze agent input and require owner inspection before granting a new turn. Never automatically repeat a mutating call. Cancelling an MCP request never implies Ctrl+C.

## 9. IPC v1

### Endpoint creation and authentication

- **Linux/macOS** — Put two filesystem Unix sockets in a short, owner-verified 0700 runtime directory. Prefer `XDG_RUNTIME_DIR` when valid. On macOS use a verified user temporary directory or a private directory under the user's home. Use 0600 sockets, disallow symlinks, validate path length, compare [peer UID](https://docs.rs/tokio/latest/tokio/net/struct.UnixStream.html#method.peer_cred) to the expected user. Remove stale sockets only while holding the singleton lock and after checking owner and liveness.
- **Windows** — Create two byte-mode local pipe names such as `\\.\pipe\termshare-<instance>-agent`. Use [Tokio ServerOptions](https://docs.rs/tokio/latest/tokio/net/windows/named_pipe/struct.ServerOptions.html) with `reject_remote_clients(true)` and `first_pipe_instance(true)` for the first instance only. Supply a [restricted DACL](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights) for the intended logon SID. Keep a listening instance available while accepting more connections. Test a second Windows user and WSL-launched bridge.
- **Both** — Generate an unpredictable per-start instance ID and separate 256-bit owner and bridge tokens via the OS RNG using [`getrandom`](https://docs.rs/getrandom/latest/getrandom/). Publish endpoint metadata and tokens in separate owner-protected files using atomic replacement after both listeners are ready. No command-line tokens or token logging. Verify the endpoint owner before sending a credential. For Windows use a private random pipe name and verify the server process against the protected rendezvous record. Reject invalid permissions, remote clients, wrong endpoint tokens or a missing credential. No TCP listener in v0.1.

### Framing and dispatch

Use one long-lived full-duplex connection per attachment or agent bridge. Configure [`LengthDelimitedCodec`](https://docs.rs/tokio-util/latest/tokio_util/codec/length_delimited/index.html) for an unsigned four-byte big-endian payload length and one UTF-8 JSON object per frame. Exclude the header from the length. Reject zero length, frames over 1 MiB, invalid UTF-8 and malformed JSON. Limit unauthenticated frames to 4 KiB and the first hello to 3 seconds. Use explicit version 1. Do not fall back silently. No binary blobs in agent requests.

Each JSON line below illustrates one framed payload. The IPC stream itself has length prefixes. Different requests may complete out of order. An `id` is unique while outstanding on one connection. Replies carry the same `id` and exactly one of `ok` or `error`. Events have an `event` field and no request ID.

```jsonl
{"v":1,"id":"1","op":"hello","args":{"token":"<agent-token>","label":"codex"}}
{"v":1,"id":"1","ok":{"bridge_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","max_frame":1048576}}
{"v":1,"id":"2","op":"read_output","args":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","cursor":"100","max_bytes":4}}
{"v":1,"id":"2","ok":{"text":"abcd","start":"100","next":"104","end":"110","dropped":"0","has_more":true,"eof":false,"incomplete":false}}
{"v":1,"id":"3","op":"read_screen","args":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc"}}
{"v":1,"id":"3","error":{"code":"screen_denied","message":"Screen sharing is disabled."}}
{"v":1,"id":"5","op":"cancel","args":{"request_id":"4"}}
```

| Direction | Operations and fields |
|---|---|
| Either endpoint | `hello` first, `ping`, `cancel {request_id}` scoped to this connection. Cancelling an already completed request is harmless. |
| Owner → daemon | `create {name, program, args, cwd, env, rows, cols, serial}` returns session ID. `list`, `info`, `log`, `stop`, `shutdown` use owner rights. |
| Owner → daemon | `attach {session_id, view, rows, cols}` returns attachment ID. `key`, `paste`, `resize`, `resync`, `detach` are bound to that attachment ID and connection. Validate every event. |
| Owner → daemon | `agents`, `share {session_id, bridge_id, history, screen}`, `give {session_id, bridge_id, ttl_ms, allow_detached}`, `take` and `revoke` apply the rules in section 8. |
| Agent → daemon | Only the six operations in section 10 plus common connection operations. Derive the bridge identity from the accepted connection. |
| Daemon → attached owner | `snapshot` and `diff` carry attachment ID, revision, dimensions, terminal data and, for diffs, base revision. Other events are `writer_changed`, `exit` and `resync_required`. Send oversized snapshots as bounded numbered parts for one revision. Apply only a complete snapshot. If the view is smaller, crop the grid to that viewport before formatting to avoid accidental wrapping into the status line. |

Use an independent reader and writer task per connection, a bounded outbound queue, a request-ID map and cancellable per-request tasks. Never hold the IPC read loop while a wait is pending. On a slow client drop superseded screen frames, resynchronize or disconnect that client. For request/reply traffic, return `busy` before accepting work over budget. Never silently drop a write receipt and assume success.

**Initial limits for measurement.** Eight live sessions, eight bridges, 16 in-flight calls per bridge with at most four waits, 4 MiB transcript per session, 16 × 16 KiB reader queue per session, 64 KiB queued human input, 4 KiB agent action including the ending and 2 MiB pending outbound data per connection. Count retained exited sessions against a separate global memory budget. At 115200 baud with 8N1, 4 MiB holds about six minutes if each UART byte produces one transcript byte. Terminal conversion and redraws change this estimate.


## 10. MCP tools and schemas

Implement `termshare mcp` with [rmcp 3.17](https://github.com/modelcontextprotocol/rust-sdk/tree/19201edde5c1a58f12603d21d57491d3e904e4dd), `ServerHandler`, `ServiceExt`, `#[tool_router]`, typed `Parameters<T>` and generated JSON Schema. Use [`stdio_pipes()`](https://github.com/modelcontextprotocol/rust-sdk/blob/19201edde5c1a58f12603d21d57491d3e904e4dd/crates/rmcp/src/transport/io.rs#L8-L58) if available in the locked release, falling back to `stdio()`. Keep stdout exclusively for [newline-delimited MCP JSON-RPC](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio), with diagnostics on stderr. There is no four-byte IPC header on this boundary.

Let the SDK handle [protocol versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning). Exercise both 2026-07-28 discovery/per-request metadata and 2025-11-25 legacy initialization. Do not copy upstream's [pre-initialization filter](https://github.com/adsamcik/Terminal-MCP/blob/f289deaeeb0d45a7130f38ab67a38d0f2bd30476/src/compatibility.rs#L37-L79) into the new bridge. Keep one stable tool catalog. No general execute, open, close, grant, resize or file tools.

| Tool | Input definition | Successful payload | Behavior |
|---|---|---|---|
| `list_sessions` | `ListArgs` | `ListData` | Return own bridge ID, permitted sessions, readable offsets and any lease this connection holds. |
| `read_output` | `ReadArgs` | `Page` | Nonblocking range read. Caller chooses the next cursor. |
| `read_screen` | `ScreenArgs` | `Screen` | Current screen as text. Require explicit screen grant. |
| `wait_for` | `WaitArgs` | `Wait` | Literal test over retained and future transcript. Maximum wait 30 seconds. |
| `send_input` | `TextArgs` | `Receipt` | One text action, no ending by default. Never split the optional ending into a second request. |
| `send_key` | `KeyArgs` | `Receipt` | One named key. `CtrlC` requests a keypress, not process termination. |

Mark the first four tools read-only. Mark writes potentially destructive, non-idempotent and open-world. Tool annotations aid the client UI. They cannot enforce policy. Default any cache lifetime to zero for live state. Allow concurrent tool calls, especially read and wait while a write is pending.

### Response mapping

For a successful IPC `ok` value, return `{"data": <value>}` as `structuredContent`. For an IPC error, return `{"error": {"code": "...", "message": "..."}}` with `isError=true`. Include the same JSON as text for compatibility. Use [`CallToolResult::structured` and `structured_error`](https://docs.rs/rmcp/latest/rmcp/model/struct.CallToolResult.html) and verify their serialized output. Let the SDK populate revision-specific fields. Follow the [MCP tools error model](https://modelcontextprotocol.io/specification/2026-07-28/server/tools#error-handling) for unknown tools and malformed RPC messages.

Map [request cancellation](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation) through [`RequestContext.ct`](https://docs.rs/rmcp/latest/rmcp/service/struct.RequestContext.html) or a dropped-future guard to IPC `cancel`. A bridge EOF releases the bridge and its grants. A daemon disconnect fails pending reads promptly. A dispatched write without a receipt has an unknown outcome. Reconnection starts a fresh, unshared bridge. Keep the ability to list tools when the daemon is absent. Calls requiring the daemon should give an actionable `daemon_unavailable` error.

### Machine-readable schema definitions

Use this JSON Schema 2020-12 bundle as the contract for types and fixtures. The document groups definitions to remove duplication. For each tool, expand its named input definition into `inputSchema`. For `outputSchema` use an object with exactly one required branch, `data` referring to the named successful payload or `error` referring to `Failure`. The `ReadResult` definition demonstrates that wrapper. Inline local references or include the needed `$defs` in **each** exported root. Never send a reference to a separate document. Emit explicit object roots to support older clients.

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$defs": {
    "Id": {"type":"string","format":"uuid","pattern":"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"},
    "Offset": {"type":"string","pattern":"^(0|[1-9][0-9]{0,19})$"},
    "Seq": {"type":"integer","minimum":1,"maximum":4294967295},
    "ListArgs": {"type":"object","properties":{},"additionalProperties":false},
    "ReadArgs": {
      "type":"object","additionalProperties":false,"required":["session_id","cursor"],
      "properties":{
        "session_id":{"$ref":"#/$defs/Id"},"cursor":{"$ref":"#/$defs/Offset"},
        "max_bytes":{"type":"integer","minimum":4,"maximum":16384,"default":4096}
      }
    },
    "ScreenArgs": {
      "type":"object","additionalProperties":false,"required":["session_id"],
      "properties":{"session_id":{"$ref":"#/$defs/Id"}}
    },
    "WaitArgs": {
      "type":"object","additionalProperties":false,"required":["session_id","cursor","literal"],
      "properties":{
        "session_id":{"$ref":"#/$defs/Id"},"cursor":{"$ref":"#/$defs/Offset"},
        "literal":{"type":"string","minLength":1,"maxLength":512},
        "timeout_ms":{"type":"integer","minimum":0,"maximum":30000,"default":5000}
      }
    },
    "TextArgs": {
      "type":"object","additionalProperties":false,"required":["session_id","lease_id","seq","text"],
      "properties":{
        "session_id":{"$ref":"#/$defs/Id"},"lease_id":{"$ref":"#/$defs/Id"},"seq":{"$ref":"#/$defs/Seq"},
        "text":{"type":"string","minLength":1,"maxLength":4096,"pattern":"^[^\\x00-\\x1F\\x7F-\\x9F]+$"},
        "ending":{"type":"string","enum":["none","cr","lf","crlf"],"default":"none"}
      }
    },
    "KeyArgs": {
      "type":"object","additionalProperties":false,"required":["session_id","lease_id","seq","key"],
      "properties":{
        "session_id":{"$ref":"#/$defs/Id"},"lease_id":{"$ref":"#/$defs/Id"},"seq":{"$ref":"#/$defs/Seq"},
        "key":{"type":"string","enum":["Enter","Space","Tab","Escape","Backspace","Up","Down","Left","Right","CtrlC","CtrlD"]}
      }
    },
    "Lease": {
      "type":"object","additionalProperties":false,"required":["lease_id","next_seq","remaining_ms"],
      "properties":{
        "lease_id":{"$ref":"#/$defs/Id"},"next_seq":{"$ref":"#/$defs/Seq"},
        "remaining_ms":{"type":"integer","minimum":0,"maximum":10800000}
      }
    },
    "Session": {
      "type":"object","additionalProperties":false,
      "required":["session_id","name","state","oldest","end","screen_allowed","incomplete"],
      "properties":{
        "session_id":{"$ref":"#/$defs/Id"},"name":{"type":"string","maxLength":48},
        "state":{"type":"string","enum":["running","stopping","draining","exited","failed"]},
        "oldest":{"$ref":"#/$defs/Offset"},"end":{"$ref":"#/$defs/Offset"},
        "screen_allowed":{"type":"boolean"},"incomplete":{"type":"boolean"},
        "lease":{"$ref":"#/$defs/Lease"},"exit_code":{"type":"integer"}
      }
    },
    "ListData": {
      "type":"object","additionalProperties":false,"required":["bridge_id","sessions"],
      "properties":{"bridge_id":{"$ref":"#/$defs/Id"},"sessions":{"type":"array","items":{"$ref":"#/$defs/Session"}}}
    },
    "Page": {
      "type":"object","additionalProperties":false,
      "required":["text","start","next","end","dropped","has_more","eof","incomplete"],
      "properties":{
        "text":{"type":"string","maxLength":16384},"start":{"$ref":"#/$defs/Offset"},
        "next":{"$ref":"#/$defs/Offset"},"end":{"$ref":"#/$defs/Offset"},"dropped":{"$ref":"#/$defs/Offset"},
        "has_more":{"type":"boolean"},"eof":{"type":"boolean"},"incomplete":{"type":"boolean"}
      }
    },
    "Screen": {
      "type":"object","additionalProperties":false,
      "required":["revision","end","rows","cols","cursor_row","cursor_col","alternate","text","truncated"],
      "properties":{
        "revision":{"$ref":"#/$defs/Offset"},"end":{"$ref":"#/$defs/Offset"},
        "rows":{"type":"integer","minimum":2,"maximum":120},"cols":{"type":"integer","minimum":2,"maximum":300},
        "cursor_row":{"type":"integer","minimum":0},"cursor_col":{"type":"integer","minimum":0},
        "alternate":{"type":"boolean"},"text":{"type":"string","maxLength":32768},"truncated":{"type":"boolean"}
      }
    },
    "Wait": {
      "type":"object","additionalProperties":false,"required":["status","next","incomplete"],
      "properties":{
        "status":{"type":"string","enum":["matched","timeout","gap","eof"]},
        "next":{"$ref":"#/$defs/Offset"},"incomplete":{"type":"boolean"}
      }
    },
    "Receipt": {
      "type":"object","additionalProperties":false,"required":["seq","written_bytes","before"],
      "properties":{
        "seq":{"$ref":"#/$defs/Seq"},"written_bytes":{"type":"integer","minimum":1,"maximum":4096},
        "before":{"$ref":"#/$defs/Offset"}
      }
    },
    "Failure": {
      "type":"object","additionalProperties":false,"required":["code","message"],
      "properties":{"code":{"type":"string","minLength":1},"message":{"type":"string","maxLength":256}}
    },
    "ReadResult": {
      "type":"object","additionalProperties":false,"oneOf":[{"required":["data"]},{"required":["error"]}],
      "properties":{"data":{"$ref":"#/$defs/Page"},"error":{"$ref":"#/$defs/Failure"}}
    }
  }
}
```

**Runtime checks.** JSON Schema length counts code points. Also enforce UTF-8 byte caps, checked `u64` parsing, allowed aliases, live IDs, authorization and sequence validity in Rust. End a lease before a sequence would overflow. Omit an unavailable exit code or absent lease. The screen response keeps the last complete rows within 32 KiB and sets `truncated` if necessary. Its cursor position always refers to the original grid. Use `#[serde(deny_unknown_fields)]` and set serde defaults explicitly. A JSON Schema `default` alone does not populate missing fields.

### Example conversation at the tool boundary

The following records show arguments and structured payloads. MCP envelopes are left to the SDK. Assume the user handed over a clean SSH prompt and the child echoed `uname -a` followed by CRLF and `Linux`. The write includes exactly nine bytes. A wait does not consume the subsequent read.

```jsonl
{"tool":"list_sessions","arguments":{},"result":{"data":{"bridge_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","sessions":[{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","name":"board","state":"running","oldest":"500","end":"500","screen_allowed":false,"incomplete":false,"lease":{"lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","next_seq":1,"remaining_ms":59000}}]}}}
{"tool":"send_input","arguments":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","seq":1,"text":"uname -a","ending":"cr"},"result":{"data":{"seq":1,"written_bytes":9,"before":"500"}}}
{"tool":"wait_for","arguments":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","cursor":"500","literal":"Linux","timeout_ms":5000},"result":{"data":{"status":"matched","next":"515","incomplete":false}}}
{"tool":"read_output","arguments":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","cursor":"500"},"result":{"data":{"start":"500","next":"515","end":"515","text":"uname -a\r\nLinux","dropped":"0","has_more":false,"eof":false,"incomplete":false}}}
{"tool":"read_screen","arguments":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc"},"result":{"error":{"code":"screen_denied","message":"Screen sharing is disabled."}}}
{"tool":"send_key","arguments":{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","seq":2,"key":"Space"},"result":{"error":{"code":"lease_expired","message":"The operator has reclaimed input."}}}
```

| Condition | Client action |
|---|---|
| `not_found`, `screen_denied`, `write_denied`, `lease_expired` | Refresh the visible list. Only the operator can grant access. |
| `before_grant`, `cursor_ahead`, `bad_cursor` | Recheck the session ID and readable range. Select a valid position. |
| `timeout`, `gap`, `eof` as wait results | Resume from `next`, disclose missing history on a gap, finish after EOF. Inspect `incomplete`. |
| `busy`, `in_progress`, `sequence_conflict` | Back off, inspect the pending action or refresh the lease. Never guess a new sequence for an uncertain write. |
| `invalid_argument`, `session_exited`, `daemon_unavailable`, `outcome_unknown` | Correct the input, inspect final output, start the daemon or confirm the device state with the owner as appropriate. |


## 11. Milestones and acceptance criteria

Build a working end-to-end slice before adding write permissions. A single maintainer can keep each milestone reviewable as a pull request. Estimates are planning ranges in focused developer days, assuming access to the target machines, serial loopback hardware and a test SSH account.

| Milestone | Work and exit test | Estimate |
|---|---|---:|
| M0 — platform spike | One Rust fixture under `portable-pty` on each OS. Capture first input, spawn without a viewer, report resize, emit a final burst and exit. On Windows check startup queries with zero stray characters. On Unix verify no writer drop on detach. Resolve startup and shutdown issues before committing to the backend. | 1–3 |
| M1 — core | Implement ring, cursor validation, bounded wait matcher, session lifecycle and grant model with a fake clock. Prove the ten-byte regression and eviction semantics. | 1–2 |
| M2 — daemon | Private local endpoints, startup lock, process supervisor, bounded reader/writer, `run --detached`, `list`, `log` and `stop`. Kill a client and prove that the fixture PID and state survive. Verify process cleanup. | 2–4 |
| M3 — human attach | Raw-mode client, live grid, keyboard, resize, snapshot, detach, takeover and terminal restoration. Verify ordinary SSH and one serial client on Windows and Unix. | 2–4 |
| M4 — read-only MCP | Stdio bridge, `agents`, `share`, `revoke` and the four read tools. Two live bridges read and wait independently. Restart one, confirm the child survives, grant the new bridge explicitly. **First useful embedded-debugging release.** | 1–3 |
| M5 — controlled input | `give`, `take`, expiry, generation checks, write receipts and the two input tools. Exercise takeover, duplicate request and partial-write tests. Verify the actual board sees one complete action. | 2–3 |
| M6 — release checks | Native CI, WSL interop, real adapters, slow clients, cleanup, default limits, version compatibility and packaging. Publish a tested platform/client matrix with known exceptions. | 2–4 |

**Budget.** Roughly 7–16 days through M4 and 11–23 days through M6. These are estimates, with Windows input and close behavior the largest uncertainties. If time is tight, ship M4 first. It already lets an agent analyze a UART boot log while the operator controls the device.

### Required automated tests

| Test family | Observable assertion |
|---|---|
| Deterministic child | Rust fixture supports synchronized output, raw input as hex, echo suppression, resize reporting, held-open descendants, artificial slow reads and controlled exit. Use handshakes and timeouts in place of fixed sleeps. |
| Paging and Unicode | Randomly partition output across chunks. Concatenating pages for each reader reproduces the retained projection. Exercise split emoji, CJK, Ukrainian text, partial CSI/OSC, CR-only progress, an oversized append and offsets above 2^53. |
| Wait correctness | A prompt arrives before a wait, during registration, across two chunks, across a timeout and after eviction. Ensure matches without LF, no false matches over gaps and independent concurrent reads. |
| Ownership | A human disconnect, Ctrl+] d, a crashed viewer, MCP EOF and a cancelled wait each leave the same child and serial handle alive. Daemon shutdown explicitly reaps it. Alias reuse never revives old IDs or permissions. |
| Policy | Two agents use the same label. Grant only one. Try unseen IDs, history below floor, screen without permission, owner operations on the agent pipe, stale credentials, revocation during a wait and a blocked outbound response. |
| Write races | Race a lease expiry, owner takeover, human paste and two duplicate sends. Assert that pending revoked actions do not start, in-flight bytes remain contiguous, and the same sequence never executes twice. Force a partial write and exercise the unknown-outcome path. |
| Viewer behavior | Reattach during UTF-8/escape decoding, resize through alternate screen, toggle application cursor mode, use multiline paste. Simulate a missing diff base, a slow display and an attempted clipboard operation. Check normal and disconnected terminal restoration. |
| IPC and SDK | Fragment and coalesce frames, reject oversized lengths before allocation, cancel while listing, inject invalid fields, check both MCP revisions, validate every structured result against its exported schema and ensure stdout contains protocol messages only. |
| Resource limits | Run a 64 MiB numbered stream with one deliberately stalled reader. With a fast enough reader verify continuous numbering. For lagging readers verify exact dropped counts, bounded memory and responsive control requests. Check for leaked threads, handles, orphan processes and unbounded OSC strings over repeated starts. |

### Manual validation matrix

| Environment | Minimum proof |
|---|---|
| Windows 11 + Windows Terminal | Native `pwsh.exe` and `ssh.exe` work with Unicode paths, Space, control keys, resize, attach and detach. Close the tab during output. If supporting pre-24H2 builds, include an older build in close tests. |
| Windows COM + external client | Use a second adapter or a loopback fixture to record wire bytes. Verify startup, detach, reattach and Codex restart send zero bytes. Check Space, CR, LF, CRLF and Ctrl+C for each client. Record any interception. Unplug, stop and reopen the same port. |
| Windows host + WSL2 Codex | Launch `termshare.exe mcp` from Linux with redirected stdio. Confirm access to the Windows daemon, one shared COM handle, predictable EOF and successful new pairing. |
| Linux native | Run OpenSSH into a controlled host, `tio` against a real USB UART, and a shell with job control. Test SIGWINCH, stop/reap, Ctrl+C and disconnect. |
| macOS native | Verify the runtime socket path length, peer credentials, raw-mode restoration and `/dev/cu.*` serial operation. Run on Apple Silicon and include Intel in the matrix only when tested. |
| Embedded Linux target | Start SSH and UART as independent sessions on the same board. In SSH set an unsaved shell variable. Confirm the attached human and the granted agent can read it in that shell. Reset the board manually. SSH may exit while the UART continues. Observe boot messages through U-Boot and BusyBox without assuming a Bash prompt. |

For a simple human-to-agent continuity test in an already authenticated POSIX shell, have the operator enter the first line and the agent submit the second as one text action ending in CR.

```sh
shared_probe=board_session_42
printf '%s\n' "$shared_probe"
```

The operator and agent should both see `board_session_42`. Verify the fixture PID or process identity as well. A fresh SSH login would lack the unsaved variable. This checks the central requirement directly.

### CI and release

- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked` on native Windows, Linux and macOS runners. Include the interactive fixture as an explicit build target. Use independent temporary runtime directories so tests can run in parallel.
- Keep a real terminal and USB hardware checklist alongside CI. A successful cross-compile does not exercise console mode transitions. Store OS build, client version, adapter, firmware and observed key mappings in the release notes.
- Produce one native executable per supported architecture with checksums, license notices, sample Codex config and a short troubleshooting guide. Test a clean install with no Rust toolchain on the target workstation.
- **Release gate.** Leave a serial session active, close every viewer, reconnect a human and pair two agents. Verify independent reads, no unsolicited UART bytes, explicit handoff and takeover, then stop the session and immediately reopen its port. If any step fails, document the affected backend and keep agent writes disabled for that configuration until fixed.

## 12. What can wait

| Later feature | Add it when |
|---|---|
| Native serial backend | Measurements show an external client intercepting required bytes, or the project needs BREAK, DTR/RTS, arbitrary baud changes or binary capture. Keep grant, transcript and writer code shared. Give serial its own close and device-status semantics. |
| Approval per action | A timed lease proves too broad. Add owner-only approval bound to the exact pending action, grant generation, sequence and expiration, with deny on disconnect. |
| Raw PTY recording | A debugging session requires byte-level analysis. Use explicit owner opt-in, a separate cursor space and retention controls. PTY capture still differs from wire capture. |
| Local one-shot trigger | Repeated U-Boot timing tests require an immediate key. Let the human arm an exact match and one permitted key with a short deadline. Do not retry on reconnect. |
| Wider sharing | A real need arises for cross-account or remote access. Design its authentication, encryption and isolation separately before adding any network service. |

**First implementation task.** Create the workspace and a small native fixture that prints a prompt without LF, records received bytes, reports terminal dimensions and produces a large final output. Prove startup without a viewer and clean shutdown on all three platforms. That one experiment determines whether the chosen PTY backend is safe enough for the rest of the build.

