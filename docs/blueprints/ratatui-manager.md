# Termshare session manager with Ratatui

Implementation plan for Codex • M0–M6 implemented • Target repository [slyshykO/termshare](https://github.com/slyshykO/termshare)

**Starting point** — [v0.4.3, commit b47088d](https://github.com/slyshykO/termshare/tree/b47088d86e6eb149a9d886e8741e850a97277580). The checkboxes track implementation. The companion plan covers MCP serial commands.

## 1. User experience and scope

An engineer watches a board boot over UART and has a second SSH session on the same board. Two MCP clients are connected, both labelled `codex`. The engineer wants to identify the right client, let it see new boot messages, give it a short turn at the keyboard, then take the keyboard back. The board connection must survive every menu and access transition. Opening or closing a menu must send zero bytes to the board.

Build one Ratatui screen with two entry points.

| Entry point | Scope | On close |
|---|---|---|
| `termshare ui` | Standalone owner client. Manage all current sessions and live MCP bridges from a separate terminal. | Return to the invoking shell. Leave sessions, grants and existing controllers alone. |
| `Ctrl+]`, release, then `m` | Local menu inside an attached controller. Pin the session by UUID. Honor a custom `--prefix`. | Restore the current PTY screen and resume the same attachment. A successful input handoff also closes the menu. |

**Related work.** [Managed serial ports](managed-serial.md) specifies how to release a UART for a flasher and reconnect from the owner CLI, Ratatui or MCP without ending the session. The base manager and the serial backend can be developed independently. Integrate them at M6 after the backend supports owner operations. The helper and MCP milestones in that document belong to the serial workstream.

**Release boundary for M0–M5.** Ship the manager, access controls, live input status, help, recovery and tests in milestones M0–M5. Preserve the existing CLI, MCP tools, IPC v1, daemon policy, PTY viewer and serial helper. Keep the manager out of `attach --view`. Session launching, log browsing, saved profiles and individual input approvals have separate follow-up milestones in section 10.

**Starting tree.** Start from the repository's current code. Compare it with the pinned sources before editing. If another branch already contains a manager, reuse its behavior and tests. Move all menu rendering to Ratatui and remove any custom ANSI table and row-diff implementation. Keep the existing PTY screen renderer.

## 2. Dependencies and ownership

Add one workspace dependency and inherit it only in the `termshare` application. Keep the existing direct Crossterm dependency and its Serde feature for key types.

```toml
# Root Cargo.toml, append to this existing table
[workspace.dependencies]
ratatui = { version = "0.30.2", default-features = false, features = ["crossterm_0_29", "layout-cache"] }
```

```toml
# crates/termshare/Cargo.toml, append to this existing table
[dependencies]
ratatui.workspace = true
```

The [Ratatui feature list](https://docs.rs/crate/ratatui/0.30.2/features) documents the Crossterm 0.29 backend and layout cache. The baseline lockfile contains Crossterm 0.29.0. Use the single existing Cargo workspace and build the manager into the normal binary. Keep `termshare-core`, `termshare-serial`, `xtask` and board firmware free of Ratatui.

Run `cargo check -p termshare` once to update the root lockfile. Review the dependency diff and check the actual resolution with `cargo tree -p termshare -i crossterm` and `cargo tree -p termshare -d`. Investigate duplicate Crossterm versions before proceeding. Use locked builds after that. Record the effect on release binary size on the same target and toolchain.

| Responsibility | Owner | Implementation rule |
|---|---|---|
| Physical terminal lifecycle | Existing [Console](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/src/cli/console.rs) | Enter raw mode and alternate screen once, manage bracketed paste, Windows console modes and cleanup. |
| Keyboard and resize | Existing `Console.events` | Retain its single timestamped reader. Route each event to exactly one active mode. |
| Management screen | Ratatui | Use layouts, stateful tables, styled text, dialogs and buffer diffing. |
| Live PTY display | Existing [attachment client](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/src/cli/attach.rs) | Keep the current snapshot/diff protocol, key encoding and status row. |
| Authorization and process lifetime | Daemon | Send typed requests through the owner endpoint. The UI presents observed state and requests changes. |

Construct the [Ratatui terminal](https://docs.rs/ratatui/0.30.2/ratatui/struct.Terminal.html) manually after `Console::enter()` has prepared the host. In the controller menu borrow the existing console. Use a full-screen viewport in both cases.

```rust
// Illustrative setup inside a manager view. Console is already active.
use ratatui::{Terminal, backend::{Backend, CrosstermBackend}};

let mut backend = CrosstermBackend::new(std::io::stdout());
backend.clear()?; // Terminal::clear would query the cursor and compete with Console.events.
let mut terminal = Terminal::new(backend)?;
terminal.draw(|frame| render(frame, &model, &mut view_state, now))?;
```

Use `terminal.draw` for a complete logical frame when the view changes. Let Ratatui compute which cells need writing. Keep the same terminal object throughout one visit to the manager. Drop it before the existing PTY renderer resumes. A fresh visit must invalidate any old screen cache.

Do not call `ratatui::init`, `ratatui::restore`, or a second `Console::enter` inside an attachment. Do not add another event thread, an `EventStream` or a cursor-position query. Crossterm documents the [single-reader constraint](https://docs.rs/crossterm/0.29.0/crossterm/event/). Keep signal handling and cleanup in the outer owner client. Preserve terminal restoration on ordinary errors, unwind and supported termination signals.

## 3. Screen and keyboard contract

Use two vertically stacked tables. The upper selection determines the grant information in the lower table. Each row in the lower table represents a live bridge, including those with no grant for this session. Keep both selections visible and mark the active column or table with text or a selection symbol as well as color.

| Region | Data | Ratatui building blocks |
|---|---|---|
| Header | Termshare, standalone or attached mode, daemon status, stale indicator | `Layout`, `Line`, `Span` |
| Sessions | Alias, Serial or PTY, state, current writer, seconds left, viewer count | `Table`, `Row`, `Cell`, `TableState` |
| MCP bridges | Label, short UUID, access, history, screen, lease countdown | Second independent `TableState` |
| Selection details | Full session UUID, PID, full bridge UUID, current warnings | `Paragraph`, `Text` |
| Footer | Available actions, duration and contextual help | Styled `Line` and `Span` |
| Confirmation or help | Exact target, action, consequences, deadline and keys | Centered `Rect`, `Clear`, `Block`, `Paragraph` |

Use `Frame::area()` and `render_stateful_widget`. Each draw derives the selected table index from the corresponding UUID. Let [Table and TableState](https://docs.rs/ratatui/latest/ratatui/widgets/struct.Table.html) maintain scrolling. Avoid a separate pagination engine.

- **Normal, 96×24 or larger.** Show all columns and both full IDs. Give remaining rows to the tables according to their visible row counts. Use terminal palette colors and the default background.
- **Compact, down to 72×18.** Drop viewer count and optional metadata before hiding access, holder or time. In attached mode a single pinned session summary can replace the upper table. Keep full IDs and the active decision readable.
- **Smaller.** Cancel any open confirmation, show a resize message and retain close and safe takeover for a known target. Disable grant changes until the full confirmation can fit. Test shrinking and expanding while a dialog is open.
- **Empty and offline states.** Explain how to start the daemon, run a session or ask the MCP client to call `list_sessions`. Never start a child or grant access as a side effect of opening the panel.

| Key in the manager | Meaning |
|---|---|
| Up / Down | Select the previous or next session in standalone mode. |
| Left / Right | Select a bridge. Preserve selection by UUID through refreshes. |
| `s` | Ask to share future output with an unshared bridge. |
| `[` / `]` | Cycle through 15s, 30s, 60s, 2m, 5m, 10m, 15m, 30m, 1h, 2h and 3h. Default to 60s. |
| `g` | Ask to give the selected observing bridge a timed turn at a clean prompt. |
| `t` | Cancel any pending dialog and reclaim keyboard and hardware control immediately. Preserve observation rights. |
| `r` | Ask to revoke read, keyboard and hardware access for the selected bridge. |
| `p` | Open port controls for a managed session. Inside, use `c` to close, `o` to open, `g` to grant hardware control and `r` to revoke hardware control alone. |
| `y` / `n` | Confirm or cancel the displayed action. Enter never confirms. |
| `?` / Escape | Show help or dismiss the topmost dialog. Escape on the main screen closes the manager. |
| `q` | Close only the manager. Never stop a child or the daemon. |

Accept a fresh key press for actions. Ignore release events, bracketed pastes and repeats for actions. Navigation may repeat. Accept plain unmodified keys for confirmation. Never replay buffered input on a mode switch. Some terminals report paste as ordinary keys, so keyboard confirmation alone cannot prove human intent.

## 4. Code organization

Keep this feature inside `crates/termshare/src/cli/`. Split files when useful. Avoid creating a GUI framework or a new service.

| File | Change |
|---|---|
| `mod.rs`, `control.rs` | Add `Command::Ui`, dispatch to `ui::run`, update CLI help. Keep noninteractive commands and JSON output unchanged. |
| `console.rs` | Reuse the terminal guard. Factor out shared signal setup if needed. Distinguish physical size from the PTY viewport, which reserves the last row. |
| `attach.rs` | Add the controller-only prefix action, route modes, drain the attachment stream and restore the screen. |
| `ui/mod.rs` | Coordinate standalone and pinned entry, host events, owner results, timers and drawing. |
| `ui/model.rs` | Model, selection reconciliation, action eligibility, pending confirmations, notices and pure update logic. |
| `ui/owner.rs` | Typed snapshot queries and mutations over the existing IPC client. Include request IDs for correlating UI results. |
| `ui/view.rs` | Ratatui layout, tables, empty states, warnings and dialogs. No IPC or terminal lifecycle code. |
| `doctor.rs` | Optionally share a small read-only query helper. Preserve the existing `doctor --json` schema and offline behavior. |
| `tests/interactive.rs` under the application crate | Exercise the manager in the existing nested PTY fixture. Keep the original CLI tests. |

Prefer a small model/update/view loop. Make the clock an argument to update logic. Keep UUIDs, permissions, deadlines and connection state in the model. Keep Ratatui selection offsets and focus in view state. A reducer returns effects, and the outer loop executes them.

```rust
// Suggested boundaries, not a prescribed trait hierarchy.
enum Scope { All, Attached { session_id: String } }
enum Intent { Share, Give { seconds: u16 }, Take, Revoke }
enum Dialog { Help, Confirm(Pending) }

// Pending captures immutable full IDs, intent, relevant observed access,
// input generation, connection epoch and a monotonic deadline.
// Use existing Info, BridgeInfo, GrantInfo and InputStatus on the IPC side.
```

Treat row numbers, session names and agent labels as presentation data. A new connection called `codex` inherits no selection authority or grant from an older one. If a target disappears, clear the pending intent and require a deliberate selection before another mutation.

## 5. Owner IPC and refresh loop

Read the [owner protocol](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/src/ipc/wire.rs), [typed client](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/src/ipc/client.rs) and [doctor implementation](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/src/cli/doctor.rs). Reuse `Client::connect()` and `Client::call::<T>()`. Do not spawn CLI commands, scrape text, or connect to the MCP endpoint.

| Purpose | Owner operation | Expected result |
|---|---|---|
| All sessions | `Owner::List {}` | `Vec<Info>` |
| Pinned session or final target check | `Owner::Info { session_id }` | `Info` |
| Live bridges and grants | `Owner::Agents {}` | `Vec<BridgeInfo>` |
| New observation grant | `Owner::Share { session_id, bridge_id, history: false, screen: false }` | `InputStatus` |
| Timed keyboard handoff | `Owner::Give { session_id, bridge_id, ttl_ms, allow_detached: false }` | `()` |
| Immediate takeover | `Owner::Take { session_id }` | `InputStatus` |
| Remove access | `Owner::Revoke { session_id, bridge_id }` | `InputStatus` |

1. Fetch immediately on entry. Refresh healthy state about once per second with skipped missed ticks. Use one outstanding refresh and coalesce redundant requests. Refresh immediately after a mutation. Join each grant to the selected session by full UUID.
2. Keep owner I/O outside the render and keyboard path. A bounded worker with one owner connection can serialize normal reads and mutations. Tag replies with the connection epoch and request number. Discard stale replies. Never cancel an in-progress request and reuse its stream with a reply outstanding.
3. Keep takeover responsive during a slow refresh. Use an independent owner call for standalone takeover or the existing attachment takeover path when embedded. Cancel unsubmitted grants before takeover. If a handoff was already dispatched, reconcile its result and verify the holder again. Never claim the keyboard is back based on a local key press alone.
4. During normal operation derive the displayed countdown from the last server duration and local monotonic elapsed time. Repaint on meaningful changes. A zero countdown triggers a refresh. Only the daemon can confirm expiry. Avoid polling the transcript or screen in the manager.
5. On disconnect, mark state stale, cancel confirmations, disable new grants and reconnect read-only with bounded backoff. Discard the failed client after an exchange timeout. A lost mutation reply has an unknown outcome. Refresh and display the observed result. Never retry the mutation automatically.

The list and grant queries are separate RPCs. Show conflicting observations as updating and inhibit new handoffs until the next consistent result. The owner protocol has no transaction combining the guard check and a mutation. Document the race with other owner clients. Stronger atomic comparisons would require a separately versioned daemon change.

## 6. Controller menu without detaching

This is the main integration risk. The daemon [switches the connection to attachment mode](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/src/daemon/attachment.rs) after `Owner::Attach`. A second owner connection is required for management RPCs. The original attachment remains alive throughout.

| Mode | Host keyboard | Attachment data | Physical display |
|---|---|---|---|
| Attached | Existing local prefix handling, then normal PTY routing | Validate and apply snapshots and diffs | Existing `Console::draw` |
| Manager open | Manager actions only | Drain continuously, handle control events, suppress PTY drawing | Ratatui only |
| Restoring | Consume and discard pending keys and paste, remember latest size | Wait for the matching reply and a complete fresh snapshot | Local restoring notice, then PTY |
| Closed | Return to caller | Release client resources as usual | Restore the original terminal once |

### Enter

1. Recognize `m` only as a fresh local key after the configured prefix in controller mode. Preserve ordinary `m`, a repeated prefix, paste, help, takeover, detach and Escape. A view-only client cannot open access controls through the prefix.
2. Enter at a safe boundary after the outstanding attachment request has completed. Clear pending prefix state and invalidate any partial display frame. Pin the manager to `Attached.session_id`. Do not call detach, reacquire control, open a second input reader or change the PTY size just to fit widgets.
3. Keep the outer attachment task responsible for its stream and signals. While open, select between the manager future, attachment messages and shutdown. A slow owner RPC must never block consumption of device output. Continue to validate protocol version and attachment ID. Process `Change::Input`, exit events and any outstanding control replies. Discard snapshot and diff payloads intended for the covered screen.
4. Ensure all normal PTY writes to host stdout, including status messages, are suppressed while Ratatui owns the screen. The manager draws local metadata only. The daemon continues capturing transcript output independently.

### Return

1. Stop rendering, release the Ratatui terminal and restore local cursor/style state **before** the PTY draws again. Preserve raw mode, bracketed paste and the alternate screen until the outer `Console` guard exits.
2. Measure the current physical size. Use the existing `console::viewport` calculation, including its status row and bounds. If the final PTY size changed or a resize is pending, send one coalesced `Action::Resize`. Otherwise send `Action::Resync`. The current daemon invalidates its display baseline for either action.
3. Ignore pre-ack screen data. Validate the matching response, then assemble a complete new snapshot with the existing `Frames` logic. A diff with an old base cannot restore a screen. Continue handling input ownership and exit. Bound the entire recovery with a deadline covering both the acknowledgement and the full redraw. On failure report the problem and exit cleanly without sending any keystrokes.
4. Restore the local status line and reset the input acceptance timestamp after the first complete paint. Discard queued key and paste events captured before that moment. If the agent still holds input, preserve the existing typing suppression and local takeover shortcut. Never send Enter, Ctrl+C, a cursor reply or EOF on behalf of the menu.

If the child exits while the menu is visible, dismiss it and follow the existing exit path. If management IPC fails while the attachment remains healthy, show a local warning and allow safe return to the session. Keep `Ctrl+] t` available in the normal attachment throughout the feature's development.

## 7. Access decisions and safety

The panel controls who can read or type. A keyboard turn can execute arbitrary commands through the connected application. Confirming a turn delegates the keyboard for its entire duration. Termshare cannot infer the filesystem operations that a remote process will perform.

- **Share.** Offer future output only. Warn that echoed input can appear. If a grant already exists, show it and its history/screen flags. Avoid issuing another `Share` for the same grant because it replaces the previous grant and can change the privacy floor. Leave broader sharing to the CLI in v1.
- **Give.** Require a running session, a current grant for the exact bridge, a human controller, no lease holder and no uncertain or in-flight write. Require a clean prompt check by the operator. Show duration, alias, human-readable label and both full UUIDs. Send seconds converted to milliseconds. Leave detached access disabled.
- **Take.** Act on the selected session regardless of the highlighted bridge. Cancel pending confirmation. Show a clear warning for unresolved writes or partially typed input. The daemon's `take` can acknowledge an uncertain write, so the operator must inspect the device first. Never synthesize a corrective keystroke.
- **Revoke.** Explain that the selected bridge loses observation and input. Other bridges retain their grants. Takeover and revocation cannot undo input already dispatched.
- **Confirm.** Arm the dialog after drawing it, use a ten-second monotonic deadline, and accept one fresh `y`. Re-read the selected session and bridge grants immediately before dispatch. Recheck target IDs, connection epoch, relevant access flags, input holder, generation, availability and elapsed time. Invalidate the request on selection changes, disconnect, changed eligibility, a too-small terminal or timeout. A subsequent `y` must have no effect.
- **Data hygiene.** Treat labels, session metadata, errors and terminal output as untrusted. Strip or visibly escape control characters before rendering. Never inject raw device text into the manager, display owner tokens or persist command payloads. Keep the owner CLI and manager on the same existing local trust boundary.

## 8. Implementation milestones for Codex

Work in the order below. Keep the project buildable after each milestone. Add tests alongside the code they exercise. Use the checkboxes in this file to record completed work and any verified platform-specific limitations.

### M0 — Establish the baseline

- [x] Inspect the working tree, existing UI work, repository instructions, manifests, current CLI and [native PTY fixture](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/crates/termshare/tests/interactive.rs). Preserve unrelated changes.
- [x] Run the existing interactive test before edits. Record baseline failures separately.
- [x] Add Ratatui, review the lockfile, confirm the backend dependency and run a locked application check.

**Baseline.** The clean checkout at `0a5e91a` differed from `b47088d` only in documentation. The sandbox blocked the interactive fixture's daemon startup. The unchanged test passed outside the sandbox before edits.

**M0 verification.** On `x86_64-unknown-linux-gnu` with Rust 1.101.0, the locked check, release build, formatting, workspace Clippy, 25 application unit tests, interactive PTY test and MCP test passed. Only `termshare` depends on Ratatui 0.30.2. Both the CLI and Ratatui use Crossterm 0.29.0. The lockfile adds 28 packages and preserves all existing versions. Cargo reports Ratatui as unused until M1.

The release binary grew from 5,072,336 to 5,072,528 bytes (+192 bytes). The second build also includes the dirty-tree `+` version suffix. Recheck size at M5 with the manager linked.

**Exit criterion.** A normal build includes the requested dependency without changing daemon or MCP behavior.

### M1 — Build a deterministic read-only screen

- [x] Implement `Scope`, model, selection reconciliation, navigation, compact and normal layouts, help and status messages with fixture data.
- [x] Add [TestBackend](https://docs.rs/ratatui/latest/ratatui/backend/struct.TestBackend.html) render tests. Exercise zero sessions, the maximum retained list, repeated bridge labels, long names, expired turns and a disappearing selection.

**M1 verification.** All nine tests passed on Linux with `cargo +stable test -p termshare --locked --bin termshare cli::ui`. The fixtures cover 120×36, 96×24, 80×24, 72×18 and 60×15 without a terminal, daemon or network. The screen has no live entry point until M2.

**Exit criterion.** All navigation, rendering and selection tests run without a real terminal, network or daemon.

### M2 — Connect the standalone owner client

- [x] Add `termshare ui`, reuse console setup and implement the bounded refresh loop.
- [x] Display live grants, history/screen flags, agent holder, countdown, uncertain writes and offline recovery. Keep mutation keys disabled until M3.
- [x] Test that opening the manager does not change controller ownership, viewer count, PTY size or grants.

**M2 verification.** The Linux nested PTY test covered offline startup, daemon restart, resize, SIGTERM cleanup, reopening with an existing grant and live changes from another CLI. It checked session and bridge UUIDs, child PID, writer, viewer count, PTY size and grant flags. The first run exposed a cursor query in Ratatui's `Terminal::clear`. Clearing the backend before constructing the terminal fixed startup with the single console reader.

In a separate Linux smoke test, the operator monitored a physical UART at 115200 baud in the panel while an MCP bridge read output and ran shell commands during a timed keyboard turn. The Windows GNU target passed `cargo check`. Native Windows and macOS tests followed in M5.

**Exit criterion.** The operator can run the panel beside an existing UART session and see a second CLI change access within the next refresh.

### M3 — Add verified owner actions

- [x] Map `s`, `g`, `t` and `r` to typed IPC. Implement timed confirmations, fresh target checks, pending-operation feedback and recovery from uncertain replies.
- [x] Exercise duplicate labels, a disconnected bridge, bridge replacement, double confirmation, expiry, an attempted detached handoff and immediate takeover during a pending dialog.

**M3 verification.** On Linux, the nested PTY test exercised all four actions against a disposable daemon. It checked grant flags, a 15-second turn, cancellation on resize and takeover during a revoke dialog. A scripted Unix owner endpoint dropped a handoff reply, stalled a refresh and delayed a second handoff reply past takeover. The panel refreshed without resubmitting and reported the observed holder. All 41 application unit tests and the detached, interactive and MCP integration tests passed. Windows GNU passed an all-targets compile check. Native Windows and macOS tests followed in M5.

On a physical UART, the MCP bridge verified that a future-only grant started at the current transcript end with screen access disabled. The bridge then ran commands during two separately granted keyboard turns and read the device responses. Takeover and revocation were tested only with the PTY fixture.

**Exit criterion.** A user can share, give, take and revoke from the standalone panel. Repeated keys or a lost reply cannot trigger automatic re-submission.

### M4 — Embed the same screen in the controller

- [x] Add the prefix command and help. Reuse the manager with a pinned scope, a second owner connection and the same event receiver.
- [x] Implement the enter, drain and restore sequence from section 6. Cover resize, busy output, custom prefix, controller loss and child exit.
- [x] Extend the existing integration harness. Verify that no menu text reaches the child, shared display, transcript or agent output.

**M4 verification.** Linux nested PTYs exercised the default and custom prefixes, view-only rejection, a verified handoff with automatic return, takeover, resize, controller loss, child exit and normal detach. The fixture retained its PID and received the expected first byte. The viewer, transcript and MCP screen and output reads contained no manager text.

A scripted Unix endpoint verified the original attachment ID through takeover, resync and detach. It streamed over 3 MB while an owner refresh stalled, then dropped the management connection. The controller discarded pre-ack data and buffered input, restored a multipart snapshot, rejected a late diff and timed out on an incomplete snapshot. Windows GNU passed an all-targets compile check. Native Windows and macOS tests followed in M5. The physical UART check remains open.

**Exit criterion.** Open the menu in a live session, grant input, observe the same session immediately, reclaim input and detach normally. The child PID and attachment identity remain unchanged while the menu is open.

### M5 — Verify the release and document it

- [x] Run the section 9 commands on Linux and review the release size delta.
- [x] Verify the hosted native CI matrix on Ubuntu, Windows and macOS for the candidate revision.
- [x] Update `README.md`, `docs/usage.md` and relevant release checks. Document key bindings, privacy boundaries, offline handling, unknown outcomes and how to recover with the CLI.
- [x] Record which tests ran on Windows, Linux and macOS, and which used real serial hardware. Keep untested combinations explicit.

**M5 verification.** [GitHub Actions run 52804031667](https://github.com/slyshykO/termshare/actions/runs/52804031667) passed for `8d5469c` on Ubuntu x64, Windows x64 and macOS ARM64. All three native jobs passed the test suite, extracted archive checks and PTY cleanup. The RP2040-Zero firmware job also passed. No physical board was used for M5.

The local Linux checks included the two-panel shell smoke test in `tests/mcp/manager.rs`, the private SSH fixture and a virtual serial port with the extracted executables. The clean Linux application grew by 389,272 bytes (7.67%) from M0. See the [release matrix and size comparison](../release-checks.md#session-manager-verification-m5).

**Exit criterion.** Existing CLI and MCP tests remain green. Evidence for each tested platform is recorded. A missing board is reported separately from software test results.

### M6 — Connect the managed serial backend

**Prerequisites.** Complete M0–M5 here and S0–S3 in [Managed serial ports](managed-serial.md). Coordinate M6 with S4 as one integration change.

- [x] Detect `serial_control_v1` and `managed_serial`. Render the port state separately from the session state. A running helper with a closed port is a valid and useful combination.
- [x] Add a Ratatui `p` dialog for the selected managed session. Offer explicit **Close port** or **Open port** according to confirmed state. Require a fresh confirmation with full session ID, device and baud, warn about board resets, and bind it to the observed revision. Disable transitions when busy or uncertain.
- [x] Show who can operate the port and for how long. Add dedicated grant and revoke controls for hardware operations. Keep keyboard delegation independent. Show read-only access for observers and unsupported status for generic PTY serial clients.
- [x] Verify the same controller can watch the board, release the port, return from a programming tool, reopen it and see new output. Validate that menu keys never reach the board. Do not inject status text into the transcript.

**Exit criterion.** CLI, panel and MCP report the same confirmed state. Closing the dialog never changes the hardware. A serial transition never detaches the controller or stops the helper.

**M6 verification.** The owner CLI and both panel modes agreed in the [virtual serial tests](../../crates/termshare/tests/serial.rs). A private Linux PTY stood in for the board. The tests checked cancellation, independent port reuse, fresh output on the same controller and separate keyboard and hardware grants. [Manager tests](../../crates/termshare/src/cli/ui/tests.rs) cover the 72×18 layout, stale revisions, pending writes, grant replacement and expiry. The [S5 integration test](../../crates/termshare/tests/mcp/serial.rs) also confirmed that the CLI, panel and MCP agree on port state and revision during an agent-controlled close and reopen.

The Linux x64 release build of `termshare` grew from 6,000,904 bytes at S3 to 6,052,960 bytes at S4 (+52,056 bytes, 0.87%) using the same stable toolchain and `cargo build --release --locked -p termshare`. No new dependencies. Linux workspace tests, formatting, Clippy, release checks and the archive checksum passed. The initial Windows x64 GNU and macOS ARM64 checks covered compilation only. [S6 verification](../release-checks.md#managed-serial-verification-s6) records subsequent native Windows and macOS runs and tracks physical port and DTR/RTS checks separately.

## 9. Verification checklist

| Test layer | Scenario | Required observation |
|---|---|---|
| Model | Two bridges named `codex`, reordered results, deleted/reused session alias | Selection follows UUIDs. No grant migrates to a replacement. |
| Model with fake clock | Wait beyond the deadline, then press `y`. Simulate stale refresh and a delayed mutation reply. | No stale approval, duplicate request or false success. |
| Ratatui | Render at 120×36, 96×24, 80×24, 72×18 and 60×15. Shrink an open confirmation. | Selected rows remain visible. No overlapping controls or stale IDs. Small mode cannot grant access. |
| Owner integration | Start with one controller and one viewer. Launch `ui`, cancel a share, then confirm the correct target. | No new attachment or resize. Assert daemon state by UUID, not by matching a substring in a label. |
| Nested PTY | Send the configured prefix and `m`, navigate, paste, close, then send one sentinel byte. | The next byte seen by the fixture is exactly the sentinel. No extra bytes, no EOF, no second reader. |
| Restore | High-volume output, partial snapshot, late diff, resize while covered, stale frame before acknowledgement, missing post-ack frame. | A complete fresh screen or a bounded error. No stale output or premature forwarding. |
| MCP regression | Two live bridges, independent cursors, timed input, takeover and duplicate send retry. | Existing MCP schemas and idempotency behavior stay unchanged. Only one physical write reaches the PTY. |
| Native consoles | Windows Terminal / ConPTY, Linux PTY, macOS PTY. Interrupt, resize, disconnect and reopen. | Raw flags, paste mode, cursor, primary screen and Windows console modes are restored. |
| Hardware | Run the existing [RP2040-Zero fixture](https://github.com/slyshykO/termshare/tree/b47088d86e6eb149a9d886e8741e850a97277580/hardware/rp2040-zero) or an equivalent byte-counting serial fixture. | Compare counters before and after menu-only actions. Verify the next key byte and immediate port reuse after stopping the serial session. |

Run from the workspace root, using the existing stable toolchain and the project's [CI workflow](https://github.com/slyshykO/termshare/blob/b47088d86e6eb149a9d886e8741e850a97277580/.github/workflows/ci.yml).

```sh
cargo +stable fmt --all -- --check
cargo +stable check -p termshare --locked
cargo +stable test -p termshare --locked --bin termshare
cargo +stable test -p termshare --locked --test interactive
cargo +stable test -p termshare --locked --test mcp
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable build --locked -p termshare --example fixture
cargo +stable xtask test
cargo +stable xtask check-release
```

For a manual smoke test, start the daemon and run a controller in terminal A. Use `sh` on Unix or `cmd.exe` on Windows. In terminal B start `termshare ui`. Ask a configured MCP client to call `list_sessions` and verify the bridge UUID. Share the session, then close the standalone panel. In A open the manager with the prefix and `m`, grant 15 seconds, observe one harmless action, reclaim using the prefix and `t`, reopen the panel and revoke. Verify the original controller still handles ordinary keys.

## 10. Optional follow-up work

These are independent extensions. Keep the first release focused on managing existing sessions.

1. **Session navigation and logs.** Add a bounded, opt-in transcript view with `Owner::Log`, its own absolute cursor, a visible gap indicator and explicit follow/pause. Support entering a controller or viewer from the standalone manager, then returning to the same selected UUID after detach. Reuse the existing console and attachment loop. Never auto-steal control.
2. **Start and stop sessions.** Provide forms for local programs, system SSH and serial sessions. Reuse `Launch::capture` for PTY launches and the typed managed-serial create request for controllable devices. Show the exact port, require explicit disambiguation and never reopen a port automatically. A stop dialog identifies the affected session, active clients and direct child.
3. **Profiles.** Save named connection parameters only after agreeing on a format and storage location. Exclude credentials, bridge UUIDs, grants and prior input turns. A profile always launches a private session.
4. **Per-action approval.** Design a daemon-backed queue before adding a review screen. Cover every input-capable MCP operation, including `send_input`, `send_key` and `send_and_wait`. Bind approval to the exact bytes, session, bridge, authorization generation, sequence and expiry. Preserve retry semantics. Deny on cancellation, timeout, loss of the authorized approver or invalidation. A timed input turn and an individual approval are distinct policies.

## 11. Codex handoff

> Implement M0–M5 in this document against the current Termshare checkout. Read the repository instructions and inspect local changes first. Use Ratatui for the entire manager and the existing Console for terminal lifecycle and input. Preserve the native PTY viewer, daemon authorization, IPC v1 and MCP contracts during these milestones. Track M6 with S4 of the companion managed serial plan. Keep optional follow-up features out of the initial change. Work through each milestone and run the relevant tests. At the end report files changed, dependency and binary-size impact, test results, platform gaps and any change to the design. Do not mark an unrun test as passing.
