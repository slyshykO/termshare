# Termshare

Termshare runs local programs in daemon-owned pseudoterminals. You can close the launching terminal, follow a transcript from another client and stop the program later.

Start with the [Termshare usage manual](docs/usage.md) for a first shell session, a persistent serial console and step-by-step MCP access.

**Current status** — Multiple MCP clients can independently read output, wait for one of several prompts or detect a quiet interval. All access starts disabled. The owner can share a session for observation and grant one bridge a timed turn at the keyboard. Review the [tested combinations and known exceptions](docs/release-checks.md) before sharing a device.

For board bring-up, see [MCP examples](docs/mcp-v1.md#watch-a-boot) and the [implementation plan](docs/blueprints/mcp-improvements.md).

## Install a native build

Download the archive for your OS and CPU and its matching `.sha256` file from [GitHub Releases](https://github.com/slyshykO/termshare/releases). For an unreleased commit, download the artifact from a successful [CI run](https://github.com/slyshykO/termshare/actions/workflows/ci.yml) and unpack it to get the same pair of files.

Verify the archive's SHA-256 before extracting it. Put `termshare` and `termshare-serial` on PATH. Neither needs a Rust toolchain. See the [installation guide](docs/troubleshooting.md) and [sample Codex configuration](docs/codex.toml).

## Attach and detach

After building, put `target/debug` on your PATH or use the full path to the binary. Start the daemon and a shell. On Windows replace `sh` with `cmd.exe`.

```sh
termshare daemon start
termshare run --name demo -- sh
```

The first line before the interactive screen contains the session UUID. Press **Ctrl+]**, release it, then press **d**. The primary terminal returns and the shell stays alive. To reconnect, run `termshare attach demo`. If initial attachment fails, use the printed UUID to reconnect without launching another program.

One controller sets the PTY size and sends keys. A second controller gets `busy`. Use `termshare attach demo --view` to watch from another terminal. A smaller viewer sees a cropped grid. The last row shows local controls and stays out of the transcript.

| After Ctrl+] | Local action |
|---|---|
| `d` | Detach without sending bytes or EOF |
| `x` | Stop the session for everyone (controller only). Press `y` to confirm within 10 seconds or Escape to cancel. |
| `m` | Open the access manager for this session (controller only) |
| `?` | Show help |
| Escape | Cancel the pending prefix |
| Ctrl+] again | Send one literal Ctrl+] |
| `t` | Reclaim input, equivalent to `termshare take demo`. This leaves the current human controller attached. |

Use `--prefix a` on `run` or `attach` to choose Ctrl+A for that client. Ctrl+C normally goes to the child. Enter sends CR. Paste events use the application's bracketed-paste mode and are limited to 64 KiB including delimiters. Some terminals deliver pasted text as individual keystrokes.

The client restores the primary screen, cursor, paste setting and input flags on exit or disconnect. If an uncatchable kill leaves a Unix terminal in raw mode, type `stty sane` followed by Ctrl+J, then run `reset`. On Windows open a fresh terminal tab and reattach. A lost display client does not require restarting the daemon.

## Try a detached session

Use a different alias if `demo` is still running. Detached sessions start at 100×30. An attached controller uses the available space up to 300×120, reserving a row for status. The PTY keeps its last size on detach.

```sh
termshare daemon start
termshare daemon status
termshare run --name demo --detached -- sh
termshare list --json
termshare info demo
termshare log demo --tail 20
termshare log demo --follow
```

Press Ctrl+C to leave the log follower. From any terminal in the same login session, check that the PID is unchanged, then clean up.

```sh
termshare info demo
termshare stop demo
termshare daemon stop
```

- `daemon serve` runs in the foreground. Normal shutdown refuses live sessions. `daemon stop --force` stops them first. Termshare waits for its direct children and PTY workers. Descendants that detach can outlive their parent. A daemon crash loses in-memory sessions and logs.
- `run` prints a UUID. Use that ID, an unambiguous prefix of at least eight hex digits or the alias. Sessions start private. A reused alias replaces its finished session. Up to eight live sessions and eight finished sessions are retained, the latter for up to ten minutes.
- `log` prints the last 100 lines by default, bounded by the 4 MiB transcript. `--tail 0 --follow` starts with future output. Follow resumes at each returned byte offset and reports gaps and incomplete capture on stderr. Redraws can repeat text. Treat child output as untrusted.
- The caller resolves the executable and `--cwd`. Pass UTF-8 arguments after `--` and explicitly select a shell for shell syntax. Windows launches `.exe` files. The [environment allowlist](crates/termshare/src/pty/mod.rs) includes PATH, home, locale, system and temporary directories. TERM is `xterm-256color`. Add `--ssh-auth-sock` to forward SSH_AUTH_SOCK.
- Use `--serial` for external serial clients. It suppresses automatic cursor replies except the initial Windows ConPTY handshake. For ordinary shells the daemon answers up to eight position requests per second. Stopping a serial client does not stop the attached board.

## Connect to a serial device

`termshare-serial` is a separate terminal program adapted from Dave Hylands'
[serial-monitor](https://github.com/dhylands/serial-monitor/tree/a43047e55b8069a482370cf3d8cc9f1a822075dc)
under the [MIT license](crates/termshare-serial/LICENSE). Run it directly for a quick console.
Replace the example path with your device, such as `COM3` on Windows or a `/dev/cu.*` device on macOS.

```sh
termshare-serial --list
termshare-serial --port /dev/ttyACM0 --baud 115200
```

Press **Ctrl+X** to close the port. Use `-y` to make Ctrl+Y the exit key instead.
The default settings are 115200 baud, 8 data bits, no parity, 1 stop bit, no flow control and no local echo.
Enter sends CR. Use `--enter lf` or `--enter crlf` to translate each incoming CR, including those from MCP.
Use `--echo` if the device doesn't echo input. See `termshare-serial --help` for all line settings.

To keep the port open across detach and reattach, close the standalone console first.
To release the port for another program while keeping your session, use
[managed serial mode](docs/usage.md#release-a-port-without-ending-the-session)
(unreleased). Start with `termshare serial start --name uart --port /dev/ttyACM0`.
Press **Ctrl+]** then **m**, or run `termshare ui` separately. Press `p`
for port status, close, reopen and hardware permissions. An observer can use
`serial_status`. A separate [hardware grant](docs/mcp-v1.md#managed-serial-ports)
allows `serial_close` and `serial_open` for the approved device. Either action
may pulse DTR/RTS and reset the board. Keep both executables together.
Wait for confirmed release before using another tool, then exit that tool before
reopening. A new keyboard turn is required. **Ctrl+X goes to the device in
managed mode.** See the [two-observer handoff](docs/usage.md#share-a-port-with-an-external-tool).

For a PTY session with the standalone monitor, start it as a serial child.

```sh
termshare run --name uart --serial -- termshare-serial --port /dev/ttyACM0
```

Press **Ctrl+]** then **d** to detach and run `termshare attach uart` to reconnect.
Use `termshare stop uart` to close it from another terminal. A disconnect ends the monitor without an automatic reconnect.

Use `--list` to inspect devices or `--find` to print one matching port name for a script.
USB filters (`--vid`, `--pid`, `--serial`, `--manufacturer`, `--product`) combine and match substrings
or quoted patterns with `*` and `?`. Port names are exact unless you use a wildcard.
If several ports match, narrow the filters or use `--index 0` for the first name in sorted order.
An exact `--port` alone can also open a stable Linux `/dev/serial/by-id/…` path directly.

```sh
termshare-serial --list --product '*Serial*'
termshare-serial --find --serial TS-RP2040-TEST
```

## Share a session with an MCP client

For Claude Code, follow the [Claude Code MCP setup guide](docs/claude-code.md).

Start a session as above. Configure the client to launch `termshare mcp --label codex` over stdio. With the executable on PATH, the Codex CLI registration command is

```sh
codex mcp add termshare -- termshare mcp --label codex
```

Ask the client to call `list_sessions`. A new connection should return an empty list and a bridge UUID. Multiple clients can use the same label.

### Use the session manager

1. Press **Ctrl+]** then **m** in the controller to manage the attached session. To manage all sessions, run `termshare ui` in another terminal and choose a session with Up/Down.
2. Select the bridge with Left/Right. Match its full UUID to `list_sessions`. Press `s`, review both IDs and press `y` within ten seconds to share future output.
3. To delegate input at a clean prompt, choose a duration with `[` or `]`, press `g` and confirm with `y`. The attached menu closes on a confirmed handoff. Press **Ctrl+]** then **t** to reclaim input. In either panel, `t` takes input back immediately and `r` then `y` removes the selected bridge's access.

Press `?` for help or `q` to close the panel. Menu keys and text stay local. The child keeps running and shared output remains visible to observers. Closing the panel leaves grants intact.

If the panel shows **STALE** or loses a reply, check `termshare doctor demo` and `termshare agents` before acting again. A change may have taken effect. See the [manager recovery steps](docs/usage.md#recover-access-from-the-cli).

### Share from the CLI

Run `termshare doctor demo` and match the UUID. Use `termshare doctor --json` to inspect all sessions, live bridges, grants and input leases. Replace `BRIDGE_ID` below with the UUID or a unique prefix of at least eight hex digits. Skip this step if you already shared from the panel.

```sh
termshare share demo BRIDGE_ID
```

Run a command in the shared shell, such as `echo ready`. Ask the client to call `list_sessions` again, then `read_output` with that session's ID and `oldest` cursor. It can also use `wait_for` to find `ready`. To end access, run `termshare revoke demo BRIDGE_ID`. The child keeps running.

**Privacy**  By default a grant exposes future output, including echoed input. Add `--history` for the retained transcript or `--screen` for the current screen, which may contain older text. Repeating `share` replaces the grant. Reconnecting creates a new UUID and requires another grant. See [MCP tools and access](docs/mcp-v1.md) for examples and the trust boundary.

## Hand over input

At a clean prompt, verify the bridge ID and share the session as above. Keep the controlling terminal attached, then run this in another terminal.

```sh
termshare give demo BRIDGE_ID --for 60s
```

The status row shows the bridge ID prefix and time remaining. Ordinary typing and pastes are discarded during the turn. Press **Ctrl+]** then **t** in the controller, or run `termshare take demo` from another terminal, to reclaim input and keep the read grant. `termshare revoke demo BRIDGE_ID` removes both. Check the prompt for a partially typed command before continuing.

A turn lasts from 1 second to 3 hours. Use `--for 45m` or `--for 3h` for a longer turn. In the manager, press `[` or `]` to cycle through presets. The default is 60 seconds. Detaching the controller ends it unless you explicitly add `--allow-detached`. A bridge disconnect, session stop or replacement grant also ends it. `termshare agents` and `termshare info demo` show who holds input.

The `send_and_wait` tool sends one authorized text action and returns a write receipt, a wait result and a page of output. A timeout can follow a successful write. Continue reading with `read_output` at `output.next` without sending the action again.

To see when the daemon captured each part of a boot log or reply, set `include_timestamps: true` on `read_output` or `send_and_wait`. [Timestamps](docs/mcp-v1.md#timestamped-output) use host Unix milliseconds and leave the transcript text unchanged.

A bridge with input can execute commands through the connected program, including local escapes. Grant access only to a trusted client. See [controlled input](docs/mcp-v1.md#controlled-input) for receipt handling, retries and recovery after an uncertain write.

## Test on a board

The [RP2040-Zero fixture](hardware/rp2040-zero/README.md) is a standalone USB serial firmware project. It counts complete pings and reports the next key byte in hex. Its opt-in test checks two bridges, human takeover, exactly one physical action after retry and immediate port reuse. Normal host tests never open physical serial ports. The [managed PTY checks](crates/termshare-serial/tests/managed.rs) verify release, stale writes and open handle counts. The [Linux serial test](crates/termshare-serial/tests/terminal.rs) uses two private PTYs to check byte transfer, exit, port reuse and disconnect.

On Windows, use `cr` or `none` with `--serial`. The daemon rejects LF and CRLF endings for serial MCP input and blocks MCP Ctrl+C for serial `plink.exe`. Human Ctrl+C stopped Plink in our test.

## Core model

Each `Session` owns one UTF-8 transcript. Readers supply absolute byte offsets and resume at the returned `next` position. A page reports evicted bytes in `dropped`. Requests before the grant's privacy floor fail even when the ring has already evicted that history.

The caller supplies monotonic elapsed time through `Session::advance_to`. Tests advance directly to lease, wait, drain and retention deadlines. A literal wait checks one page per poll. An idle wait tracks when transcript bytes last arrived. Poll again on `More`, wait for a change or deadline on `Pending`, and use the returned offset on `Ready`. Revalidate the grant before sending a response.

The [streaming parser](crates/termshare/src/terminal/projection.rs) feeds projected text to the core. It strips terminal escape sequences and preserves tabs, carriage returns and newlines. A separate [virtual screen](crates/termshare/src/terminal/display.rs) processes the same output while detached. Each viewer receives a snapshot followed by coalesced screen changes. Use `log --follow` to see transient lines.

## Build and check

Use stable Rust with Cargo, rustfmt and Clippy. The release workflow tests also
require Git. From the workspace root, run

```sh
cargo xtask build
cargo xtask run -- --version
cargo xtask run -- --help
cargo xtask run -p termshare-serial -- --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo xtask test
```

The `termshare` binary embeds the output of `git describe --tags --dirty=+ --always` at build time.
Both `-V` and `--version` show the tag on a tagged commit, a description such as
`0.1.0-3-gabcdef0` after three more commits, or a short commit hash when no tag is
reachable. Changes to tracked files add a trailing `+`. Builds without Git or a
checkout use the Cargo package version.

The [detached integration test](crates/termshare/tests/detached.rs) uses a private temporary runtime. It recovers from a killed daemon, rejects the wrong endpoint token, kills a real log follower, checks the child's PID and counter, drains final output and verifies that the fixture releases a file lock on shutdown.

The [MCP test](crates/termshare/tests/mcp.rs) runs two live bridges, checks all twelve tool schemas and verifies that concurrent duplicate requests reach a raw PTY only once. The [writer tests](crates/termshare/src/daemon/session/input/tests.rs) force short writes, takeover, cancellation and partial failure.

The [interactive test](crates/termshare/tests/interactive.rs) drives the real client through a second native PTY. It exercises read-only viewing, exclusive control, keyboard input, resize, detach, client loss and reattachment.

The test suite also includes the PTY fixture. Run it on its own with

```sh
cargo run --locked -p termshare --example fixture
```

The fixture launches a copy of itself in a native PTY. It waits for a prompt without a newline, sends Space, resizes the PTY from 100×30 to 110×35, then sends `z` and `q`. It checks the child's numbered input reports, 2,048 lines of final output, successful exit and EOF. It needs no serial hardware or SSH account.

To interact with the child directly, append `-- --child` to the fixture command. Each byte prints in hex. Press `q` to emit the final burst and quit.

## Project tasks

Run `cargo xtask --help` from the repository root. The alias builds the tool for the host using its own [manifest](xtask/Cargo.toml) and [lockfile](xtask/Cargo.lock). Builds, tests and packaging use the application lockfile for Termshare. Only [`set-version`](#release-a-version) pushes to your Git remote.

| Task | What it does |
|---|---|
| `cargo xtask audit` | Check all three lockfiles against RustSec. See [Audit dependencies](#audit-dependencies) for setup. |
| `cargo xtask build [--release]` | Build the workspace, including both executables. The default profile is debug. |
| `cargo xtask run [--release] [-p PACKAGE] [-- ARGS...]` | Run `termshare` by default. Select another package with `-p` or `--package`. Pass program arguments after `--`. |
| `cargo xtask test [--release]` | Test the application and xtask. Release tests use disposable Git repositories and a local-only remote. |
| `cargo xtask set-version X.Y.Z` | Update the workspace version and [changelog](CHANGELOG.md). **Commits, tags and pushes** the release and all local tags. See [Release a version](#release-a-version). |
| `cargo xtask publish [-d DIR]` | Build and test a native release archive with dependency notices and a SHA-256 checksum. Optionally install or update `DIR/termshare`. |
| `cargo xtask check-release` | Package and test the extracted program with 24 real PTY children. Check session limits, process cleanup and daemon resource usage. |
| `cargo xtask check-wsl` | From Windows, launch a Windows MCP bridge under WSL2 alongside a native bridge. |
| `cargo xtask check-ssh` | Linux only. Use installed OpenSSH tools and disposable identities for an isolated stdio session. |
| `cargo xtask check-board COM3 [--wsl]` | **Writes to hardware.** Verify the fixture and port first. Test Plink with two bridges. Add `--wsl` on Windows for one WSL bridge. |
| `cargo xtask check-board COM3 --managed [--wsl]` | **Writes to hardware.** On the dedicated fixture, check exclusive access, duplicate close, independent access, reopen and the first byte after a fresh keyboard grant. |

For a local install, run `cargo xtask publish -d ~/bin` or use `--directory`
with the parent directory. Run `~/bin/termshare/termshare --version` to check it.
Both executables, the guides, sample `codex.toml` and notices are replaced on
update. Other files are left alone. Finish active sessions and stop the old
daemon before updating. Publishing is local and leaves Git and the version unchanged.

Archives and checksums go in `target/dist`. A package is a candidate until the [manual gates](docs/hardware-checklist.md) for the intended configuration have passed.

### Audit dependencies

Install [cargo-audit](https://github.com/rustsec/rustsec/tree/main/cargo-audit)
once with stable Rust. Keep Cargo's binary directory on `PATH`. From the
repository root, run

```sh
cargo install cargo-audit --locked --version 0.23.0 --no-default-features
cargo xtask audit
```

The audit checks `Cargo.lock`, `xtask/Cargo.lock` and
`hardware/rp2040-zero/Cargo.lock`. It needs network access to refresh the
[RustSec advisory database](https://rustsec.org/) on GitHub and the crates.io
index, plus a writable Cargo cache. After the first successful scan it reuses
the local database for the remaining lockfiles. No board or embedded Rust
target is required.

Review warnings such as unmaintained crates. Under the default policy these
remain advisory. A vulnerability or a failed scan makes the command fail.
The tag workflow runs this check once on Linux before publication. Local
builds, `publish` and `check-release` can run independently of the audit.

### Release a version

To write release notes, add them under `## Unreleased` in [CHANGELOG.md](CHANGELOG.md)
and commit them before running `set-version`. Use `###` headings to group changes.
If the section is empty, the command lists non-merge commit subjects since the
highest version tag reachable from `HEAD`. With no such tag it uses the full history.

Run `cargo xtask set-version` on a clean `main` branch with its upstream
configured. Fetch the latest tags and run `cargo xtask audit` and `cargo xtask test` first. The version must
be three decimal numbers without leading zeros, greater than every local release tag.
Both `0.1.0` and `v0.1.0` count. Pass the new version without the `v` prefix.

```sh
cargo xtask set-version 0.2.0
```

This example files the notes under `## 0.2.0 - YYYY-MM-DD` using the current UTC
date and leaves a fresh `## Unreleased` section. It commits `CHANGELOG.md` together
with the workspace version in `Cargo.toml` and `Cargo.lock` as `Release v0.2.0`
and tags that commit `v0.2.0`. The standalone xtask and RP2040-Zero projects
keep their own versions. The command runs
`git push` followed by `git push --tags`, which publishes **all local tags**.
If a push fails, the release commit and tag stay local. Resolve the Git error and
retry the two push commands without running `set-version` again.

Pushing a new `vX.Y.Z` or `X.Y.Z` tag starts the [Release workflow](.github/workflows/release.yml).
The dependency audit and the Windows, Linux and RP2040-Zero checks must pass. The workflow also runs
the macOS build and includes its tarball when available. If that build fails,
the workflow still creates a [GitHub Release](https://github.com/slyshykO/termshare/releases)
with the Windows ZIP and Linux tarball. It verifies each archive's name and
checksum before publishing it alongside its `.sha256` file and generated notes.
Branch and pull request CI still require macOS. Moving or deleting a tag does
not publish a release.

Check for other unpublished tags before running `set-version`.
[GitHub skips tag push events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#push)
when a single push sends more than three tags.

## Workspace

- [termshare-core](crates/termshare-core/src/lib.rs) holds platform-independent state. Its [tests](crates/termshare-core/tests) cover concurrent reads, Unicode paging, incremental matching, grants and lifecycle deadlines.
- [termshare](crates/termshare/src/main.rs) is the single application binary. It contains the [CLI](crates/termshare/src/cli/mod.rs) and modules for the daemon, PTY, terminal, IPC and MCP adapters.
- [xtask](xtask/src/main.rs) is a standalone workspace. Root `cargo test --workspace` covers the two application crates. Run `cargo test --manifest-path xtask/Cargo.toml --target host-tuple --locked` to test the tool separately.
- [Implementation plan](docs/blueprints/Termshare_Implementation_Plan.md) covers milestones and acceptance criteria. The initial workspace locks only the dependencies used by this build.
- [Local IPC](docs/ipc-v1.md), [MCP tools](docs/mcp-v1.md) and [hardware checklist](docs/hardware-checklist.md) describe the interfaces and manual checks.
