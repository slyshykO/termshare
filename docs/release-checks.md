# Termshare release checks

The [native CI runs](https://github.com/slyshykO/termshare/actions/workflows/ci.yml) are the per-commit record. Check the exact revision and runner architecture before using an archive. CI artifacts are candidates. A green build alone does not qualify a serial or SSH combination.

## Managed serial verification (S6)

[CI run 52986866247](https://github.com/slyshykO/termshare/actions/runs/52986866247) passed for [`ac6cfba`](https://github.com/slyshykO/termshare/commit/ac6cfba140d7e5a69fa7458d8dd39379c3f725b6).
The [Ubuntu x64](https://github.com/slyshykO/termshare/actions/runs/52986866247/job/164059426943),
[Windows x64](https://github.com/slyshykO/termshare/actions/runs/52986866247/job/164059426756) and
[macOS ARM64](https://github.com/slyshykO/termshare/actions/runs/52986866247/job/164059426678)
jobs passed formatting, Clippy, the PTY fixture build, `xtask test` and `xtask check-release`.
All three uploaded native packages. The [RP2040-Zero job](https://github.com/slyshykO/termshare/actions/runs/52986866247/job/164059426281) passed host tests and built the firmware. CI uses simulated devices. The managed PTY handoff tests run only on Linux.

### Local Windows checks on 2027-01-02

Windows 11 Pro 26H2 build 26300.10253, Rust 1.101.0, `x86_64-pc-windows-msvc`, revision `ac6cfba`.

- Formatting and Clippy passed for the workspace and xtask. The serial protocol, helper, interactive and MCP tests passed, as did `cargo +stable xtask test`. The RP2040-Zero host tests, formatting, Clippy and Thumbv6-M release build also passed.
- `cargo +stable xtask check-wsl` passed with one Windows bridge launched through WLinux on WSL2 and one launched natively. The test used simulated board output.
- `cargo +stable xtask check-release` passed the extracted ZIP checks, including a closed managed session and rejection of missing and incompatible helpers. The ZIP matched its SHA-256 file. Three batches of eight PTY children each left six daemon threads and 111 handles after cleanup.
- In eight separate managed sessions, `serial start --closed`, `serial close` and `serial status` preserved the session UUID, helper PID and revision 0. Every helper exited within five seconds of `stop`. These cleanup checks kept the port closed.

Two timeouts occurred during testing. The sandboxed Ctrl+C check timed out interrupting loopback ping. It passed outside the sandbox both alone and in the full suite. During a concurrent WSL2 run, `queued_replies_cannot_cross_grant_generations` timed out waiting for PTY cleanup. It passed in isolation and on the next full run. The cause of the cleanup timeout is unknown.

### Port and adapter results

The local Linux checks on 2026-12-31 used Rust 1.101.0 and the S6 working tree based on `5b0c319`. Earlier Plink and session manager checks cover different builds.

| OS and CPU | Driver and adapter | Exclusive access and reuse | Unplug | DTR / RTS |
| --- | --- | --- | --- | --- |
| Ubuntu 24.04.5 x64, kernel 7.0.0-56-generic | Linux devpts, private PTY pair | Competing monitor refused. Standalone access after close and stop passed. Eight cycles showed one helper descriptor while open and zero after close. | Dropping the PTY master ended the lease. Session and controller survived. Stale input failed and replaying the old close left the port disconnected. | No electrical lines |
| Linux, physical device | Driver and adapter pending | Pending | Pending | Unmeasured |
| Windows 11 Pro 26H2 x64, build 26300.10253 | Microsoft USB Serial Device (`usbser.inf` 10.0.26100.10248), Waveshare RP2040-Zero USB CDC, `16c0:27dd`, `TS-RP2040-TEST`, COM3, 115200 8N1, no flow control | Competing monitor refused. Independent access after close and immediately after stop passed with native and WSL2 bridges. | Physical USB unplug ended the lease. Explicit reopen recovered the same session, helper and controller. | Unmeasured. USB CDC cannot establish UART line behavior. |
| macOS ARM64 | Hosted CI only. No physical adapter available. | Pending | Pending | Unmeasured |

On Linux, the two MCP observers and controller saw fresh simulated boot output after reopening. Only one bridge could control the port. An independent monitor claimed and released the device between close and open. A separate virtual run of `check-board --managed` used the host build of the RP2040-Zero protocol. The first byte after the new keyboard grant was Space (`20` hex). The fixture itself emits no boot banner.

### Windows board checks on 2027-01-02

The [RP2040-Zero fixture](https://github.com/slyshykO/termshare/tree/main/hardware/rp2040-zero) ran the local UF2 with SHA-256 `ab8b44537a0ef066146c31207ad68a7b271fe36d5d0225e7888ec043472747b9`. The application used the source from `ac6cfba`.

- Both `check-board COM3 --managed` and `check-board COM3 --managed --wsl` passed. Only the authorized bridge could close the port. The duplicate close returned its original receipt, including after reopen. The old keyboard lease failed. Both observers and the controller saw Space (`byte=20`) as the first byte after menu use and a fresh grant.
- A separate supervised run extended the managed test for a physical unplug during a live keyboard turn. The port went from open at revision 6 to disconnected at 7. Both the session and controller survived. The lease ended, stale input returned `port_changed`, and replaying the old close left the revision unchanged. After reconnect, the test verified the USB identifiers on COM3 and explicitly reopened at revision 9 with the same session UUID and helper PID. A fresh keyboard grant allowed `count`, and both observers received `count=0`. Immediate reuse after stop passed.
- The legacy `check-board COM3 --wsl` run with Plink 0.85 x64 passed. The duplicate ping left the counter at 1. Space arrived as `20` hex and Enter as `0d`. Ctrl+C interrupted Plink. Delivery of ETX to the device remains unconfirmed.

The subsequent LED firmware (UF2 SHA-256 `25d5605fd419da5da246ca7281cdf68564444e822d617ee0cea129fe4919ddb1`) was flashed with the Cargo runner. The operator confirmed a white blink about once a second. The fixture returned on COM3 and passed `check-board COM3 --managed` again, including the first Space byte and immediate port reuse. The unplug and Plink results above apply to the earlier image.

Use the [hardware checklist](https://github.com/slyshykO/termshare/blob/main/docs/hardware-checklist.md#managed-serial-ports) to complete one row per physical combination. Include OS build, driver version, adapter identifiers, actual port, competing open result, recovery after unplug and any measured line pulses or reset. Keep physical tests opt-in.

## Session manager verification (M5)

[GitHub Actions run 52804031667](https://github.com/slyshykO/termshare/actions/runs/52804031667)
passed all four jobs for [`8d5469c`](https://github.com/slyshykO/termshare/commit/8d5469c561b9711079a32b61fb33dc76780ca9df).
Each native job passed formatting, Clippy, the fixture build, `xtask test`
and `xtask check-release`, including extracted archive tests and PTY cleanup.
All three uploaded native packages. The local Linux measurements below used
Rust 1.101.0 on 2026-12-30.

| Target | Evidence | Remaining checks |
| --- | --- | --- |
| [Ubuntu x64](https://github.com/slyshykO/termshare/actions/runs/52804031667/job/163448562965) | Native CI passed. Local checks on Ubuntu 24.04.5 also passed, including the private OpenSSH fixture. | Physical serial hardware. |
| [Windows x64](https://github.com/slyshykO/termshare/actions/runs/52804031667/job/163448562579) | Native CI passed, including the ConPTY tests. | Manual Windows Terminal closure, WSL interop and physical serial checks. |
| [macOS ARM64](https://github.com/slyshykO/termshare/actions/runs/52804031667/job/163448562584) | Native CI passed, including the interactive PTY tests. | Intel macOS and physical `/dev/cu.*` checks. |
| [RP2040-Zero](https://github.com/slyshykO/termshare/actions/runs/52804031667/job/163448562263) | Firmware host tests, formatting, release Clippy and the locked Thumbv6-M firmware build passed. | No dedicated board was available. The physical next-byte, counter and port-reuse checks remain open. |

### What the Linux checks established

- The standalone panel shared future output with a live MCP bridge. The attached menu granted 15 seconds, returned to the same shell and displayed the bridge's command result. The controller reclaimed input, revoked access and ran another command with the same PID and shell variable. A separate test checked the 3-hour limit.
- A nested PTY run initially timed out during confirmation. The harness now waits for the displayed countdown to advance before sending `y`. The interactive and MCP suites passed with that change. The tests also exercise duplicate labels, stale grants, a lost reply, a stalled refresh, resize, exit, late diffs and an incomplete restore.
- The extracted Linux executables ran twice against the same private PTY used as a virtual serial port. A host build of the [RP2040 protocol](https://github.com/slyshykO/termshare/blob/b47088d/hardware/rp2040-zero/src/lib.rs) handled the device side. After a counted ping, the test armed `key`, opened the menu, viewed help, pasted text and closed the panel. No menu bytes arrived. Space was next (`byte=20`) and the count stayed at 1 on the first run and 2 on the second. Ctrl+X closed the monitor and the port reopened immediately. This tests the software path only.
- In the clean package check, three batches of eight children each left three threads and twelve file descriptors after cleanup. The extracted executables passed the install test and the archive checksum verified.

### Binary and dependency impact

With `cargo +stable build --release --locked -p termshare` on
`x86_64-unknown-linux-gnu`, the clean application grew from 5,072,336 bytes
at `0a5e91a` to 5,461,608 bytes at `9a2a1df` (+389,272 bytes, 7.67%).
This measures the complete change since M0. The packaging process builds both
executables with an explicit host target and reported 6,667,880 bytes
combined for the clean candidate.

The workspace lockfile gained 28 packages and retained all previous
versions. Only `termshare` depends on Ratatui 0.30.2. The manager and
attachment share Crossterm 0.29.0. IPC remains at v1. The MCP lease schema
now permits `remaining_ms` up to 10,800,000. Upgrade the daemon, clients
and bridge together to use the longer turns.

## Earlier platform and client results

These observations predate the M5 checks. They do not qualify the new menu
on the listed hosts or devices.

| Host and client | Observed result | Scope and exceptions |
|---|---|---|
| Windows 11 build 26300, x86-64, ConPTY | Native fixture, interactive attach, resize, controller loss and recovery passed. Ctrl+C interrupted loopback ping in cmd.exe. | Tests use a second PTY. Earlier Windows builds and manual Windows Terminal tab closure still need verification. |
| Windows, Plink 0.85 x64, Waveshare RP2040-Zero | Passed the COM3 gate at 115200 8N1 with no flow control. USB CDC fixture from commit 880046e, serial TS-RP2040-TEST. | Space reported 20 hex, Enter 0d. Human Ctrl+C stopped Plink. No ETX was confirmed. Windows serial MCP rejects Ctrl+C for plink.exe. |
| Windows, raw ConPTY child | CR reached the child. LF disappeared and CRLF became CR. | Windows serial MCP rejects LF and CRLF endings before any payload bytes are sent. Use CR only if the device accepts it. |
| WLinux, WSL2 kernel 6.18.58.1, Windows executable | Passed redirected stdio, Windows daemon pairing, EOF, restart and fresh grants alongside a native bridge on the same COM session. | The test drives MCP JSON-RPC directly. A configured Codex conversation and a second Windows user are separate checks. |
| Linux x86-64 under WSL2 | Linux binary, Unix sockets, native PTYs, raw CR, LF and CRLF passed. | A physical USB UART with tio still needs a Linux host with device access. |
| Linux x86-64, `termshare-serial` | Virtual ports passed input, output, detach, reattach, Ctrl+X, immediate reopen and disconnect checks. | Physical UART and USB CDC checks are pending. The Plink result applies only to Plink. |
| Linux, OpenSSH 10.6p2 | The MCP bridge read a variable set by the human in the same shell after detach and reattach. The client PID stayed constant. | Local ssh and sshd over private stdio with disposable keys. A networked board is a separate check. |
| macOS | Check the native job for the exact revision and CPU. | No local physical /dev/cu.* test or Intel qualification. |
| Embedded Linux target | Pending hardware and a test SSH account. | Check the same shell through handoff and independent boot output during reset. |

The legacy Plink board check closes every viewer, reconnects the human client, pairs two independent bridges, checks a counted action and its duplicate, takes back control, stops the child and immediately reopens the port. It arms the fixture's next-byte probe across reconnect and again across port reopen. The USB fixture treats LF immediately after CR as part of CRLF. It cannot certify electrical UART timing, BREAK, control lines or unplug recovery. Keep input unshared on unverified combinations. See the [hardware checklist](https://github.com/slyshykO/termshare/blob/main/docs/hardware-checklist.md) for the remaining manual gates.

## MCP board bring-up

The [simulated board test](https://github.com/slyshykO/termshare/blob/main/crates/termshare/tests/mcp/bringup.rs) uses two bridges and a private PTY. It exercises DHCP, transfer errors, split prompts, boot outcomes, silence and duplicate writes. Physical UART verification of the extended wait tools is pending.

## Compatibility and defaults

- Match client, daemon and bridge builds for deployment. `daemon status` shows the client and daemon versions and IPC revision. Version 1 accepts the original v1 record layout. Clients refuse explicitly incompatible records. MCP tests exercise both 2025-11-25 initialization and 2026-07-28 discovery.
- Up to eight live sessions, eight retained for up to ten minutes, 32 owner connections and eight bridges. Each bridge has 16 calls including four waits. A timed input lease lasts from 1 second to 3 hours.
- Each session has a 4 MiB transcript, a 16-slot reader queue with chunks up to 16 KiB, and a grid up to 300×120. One human paste is at most 64 KiB with delimiters. Agent writes are at most 4096 bytes including the ending.
- IPC accepts 4 KiB before authentication and 1 MiB afterwards. A stalled transport write has ten seconds. Agent queues hold request descriptors and materialize one response at dispatch. Viewers retain one baseline and coalesce revisions.
- The load test injects 4096 numbered 16 KiB chunks at the PTY reader boundary with a blocked display. It checks every fast read, exact 60 MiB eviction at cursor zero, control requests and cleanup. This measures the projection and ring independently of platform redraws.

## Reproduce

Run `cargo xtask audit` from the repository root with `cargo-audit` on PATH.
The [setup instructions](https://github.com/slyshykO/termshare#audit-dependencies)
use the same tool version as the release workflow. Publication requires a
successful scan of the application, xtask and RP2040-Zero lockfiles.

Run `cargo xtask test` to test the application and the release tooling. Use `cargo xtask check-wsl` on Windows with WSL2 interop or `cargo xtask check-ssh` on Linux with OpenSSH client and server tools. For `cargo xtask check-board COM3 --wsl` use only the [dedicated firmware](https://github.com/slyshykO/termshare/tree/main/hardware/rp2040-zero) and verify its port first. Use `cargo xtask check-board COM3 --managed` to test managed access separately. Both commands write to the fixture.

Run `cargo xtask publish` to build a native ZIP on Windows or a gzip-compressed tar archive on Linux and macOS. It prints the combined executable size, dependency count, startup time and SHA-256, then publishes the tested archive and checksum under `target/dist`. The install check runs both extracted executables with a private runtime and only the install directory on PATH. It launches `termshare-serial --version` in a serial PTY session, then verifies a managed `--closed` start, status and stop. In a separate installation it checks missing and incompatible helpers and, on Unix, denied execute permission. Each failure must leave the session list empty. These checks never request a device open. Confirm the archive on a clean workstation before distribution.

Run `cargo xtask check-release` for the native package checks on Windows, Linux or macOS. Before writing the archive and checksum to `target/dist`, xtask runs the extracted executable with a fresh daemon. Each of three batches starts eight shells, checks that the ninth is refused, stops the shells and verifies that the processes exited. The retained session count must return to eight or fewer within five seconds.

The check reports idle CPU time over one second and peak memory after each batch. It fails if the third batch leaves more than four additional threads or eight additional handles compared with the first batch. On Unix the handle count measures open file descriptors. Compare growth within a run because absolute values vary by machine.

Record manual exceptions with the OS build, client, adapter, firmware and measured bytes. Never grant a turn on a configuration that failed the gate.
