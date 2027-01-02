# Managed serial ports for Termshare

**Status** — S0–S5 complete. S6 native software checks passed on Linux x64, Windows x64 and macOS ARM64. Windows USB CDC handoff and physical unplug recovery passed. Other adapters, physical Linux and macOS checks and electrical measurements remain open in the [release matrix](../release-checks.md#managed-serial-verification-s6). Companion to the [Ratatui session manager](ratatui-manager.md).

## 1. Release the port, keep the session

An engineer is watching a board through a USB UART. A firmware utility needs exclusive access to the same port. The engineer or an authorized MCP client closes the port, waits for confirmed release, runs the utility independently, then opens the port again. The original session UUID, helper PID, viewers, controller, transcript, observation grants and independent read cursors survive a normal close/open cycle. No new agent connection or terminal attachment is required. A fresh keyboard turn is required before the agent can type again.

**A closed port is a normal state of a running session.** `termshare stop uart` remains the command that ends the session. Neither a port operation nor the manager sends a command to the board. A board can still reset due to electrical line changes. Output produced while the port is closed cannot be recovered.

### Owner workflow

```sh
termshare daemon start
termshare serial start --name uart --port COM5 --baud 115200 --detached
termshare attach uart
```

Press **Ctrl+]** then **m** and `p` for port controls, or use the following commands from a second terminal. On Linux prefer an identified adapter such as a stable `/dev/serial/by-id/…` path. On macOS use the chosen `/dev/cu.…` device.

```sh
termshare serial status uart --json
termshare serial close uart
# Wait for success. Run the external utility and let it release the port.
termshare serial open uart
termshare serial status uart
```

A script should stop if close fails. A successful close means Termshare has relinquished its own handles. Another process can still win the race for the device. If the utility is using it, open returns a useful error and leaves the session available for another explicit attempt.

| Command | Contract |
|---|---|
| `serial start --name NAME --port PORT [line options] [--closed] [--detached]` | Create one private managed session. Open by default after the handshake. `--closed` resolves configuration without acquiring the device. Reuse current line defaults. |
| `serial status SESSION [--json]` | Get confirmed state, target, settings, revision, current control grant and last sanitized error. Owner sees device details. |
| `serial close SESSION [--json]` | Fence input and release the device. Wait for the release acknowledgement. |
| `serial open SESSION [--json]` | Reacquire only the original approved target with the saved settings. |
| `serial grant SESSION BRIDGE --for 120s` | Delegate open and close to one observing bridge for a bounded period. |
| `serial revoke SESSION BRIDGE` | Withdraw hardware control and retain ordinary read access. |
| `stop SESSION` | Close if necessary, stop the helper and end the session through normal supervision. |

Return the managed session UUID even if the first open fails after creation. Make that failure visible with a nonzero CLI exit and a message explaining how to retry. On a failed handshake, reap the child and leave no half-created session. Support a bounded operation timeout and return machine-readable error codes under `--json`.

## 2. Preserve existing modes

The current [main program](../../crates/termshare-serial/src/main.rs) selects a port once and passes an open stream to [monitor.rs](../../crates/termshare-serial/src/monitor.rs). The monitor splits the stream, reads terminal input on a dedicated thread and finishes when one direction stops. The [daemon supervisor](../../crates/termshare/src/daemon/supervisor.rs) runs arbitrary programs inside a PTY. The existing `serial` flag also applies to unrelated executables.

| Launch path | Behavior after this work |
|---|---|
| `termshare-serial --port COM5` | Existing standalone terminal. Keep raw mode, Ctrl+X or Ctrl+Y, filtering, list/find and existing exit behavior. |
| `termshare run --name uart --serial -- termshare-serial --port COM5` | Existing PTY mode, as for Plink or tio. The flag selects conservative terminal behavior. No port control. |
| `termshare serial start …` | Daemon launches its packaged `termshare-serial --managed` sibling with private pipes and an explicit protocol. Only this mode advertises port control. |

Do not infer permission or capability from a process name, alias, `--serial`, terminal banner or output from the device. Do not silently convert an existing PTY session. Migration is an explicit one-time stop and new managed start.

## 3. Architecture

Keep OS serial ownership and all device configuration inside `termshare-serial`. The daemon owns session identity, access policy, ordering and observation. In managed mode the two processes communicate over inherited stdin and stdout pipes. Frame both control messages and serial data on that connection. This gives writes a device generation and avoids stale bytes trapped in a PTY input buffer. Managed sessions need no ConPTY, pseudo-terminal or new listening socket.

```mermaid
flowchart TD
    CLI["Owner CLI or Ratatui"] -->|Owner IPC| D["Daemon session"]
    MCP["MCP bridge"] -->|Agent IPC| D
    D -->|Authorized operation| W["Managed serial supervisor"]
    W -->|Framed requests| H["termshare-serial --managed"]
    H -->|Replies and RX frames| W
    W -->|State and output| D
    H <-->|Serial I/O| U["Selected UART"]
    D -->|Screen and transcript| V["Attached clients and readers"]
```

### Code boundaries

| Area | Implementation |
|---|---|
| Root workspace | Add a small private `crates/termshare-serial-protocol` crate shared by both binaries. Keep wire types and frame validation independent of terminal UI and hardware. Reuse workspace Serde and Tokio dependencies. |
| `crates/termshare-serial/src/main.rs`, `ports.rs`, `monitor.rs` | Separate reusable line settings, target matching and CR translation from the interactive keyboard loop. Preserve the original mode. Add `managed.rs` and a testable port state machine. |
| `crates/termshare/src/daemon/supervisor.rs`, `daemon/session.rs` | Introduce a managed worker path alongside PTY workers. Retain common session state, bounded output handling, lifecycle, grid, transcript and observation APIs. Handle resize in the virtual grid only. |
| `daemon/session/input.rs` | Reuse the authorization and reservation logic. Factor out the PTY-specific final write. Managed writes complete on a matching helper acknowledgement. Gate every human key, paste, MCP write and delayed dispatch. |
| `termshare-core/src/policy.rs` | Add scoped serial control, expiry, revocation and pure transition checks. Keep it independent of OS handles. |
| `ipc/wire.rs`, `ipc/agent.rs`, `daemon/mod.rs`, `daemon/agent.rs` | Add typed operations, capability negotiation, validation and daemon-side authorization. |
| `cli/mod.rs`, `cli/control.rs`, `cli/ui/`, `cli/doctor.rs` | Implement the owner commands, expose managed status, then integrate the Ratatui dialog. |
| `mcp/types.rs`, `mcp/tools.rs`, `mcp/errors.rs` | Add three schemas and tool handlers. Update instructions, receipt wording and error mappings. |

Use a dedicated spawn path with a trusted absolute sibling executable, including `.exe` on Windows. Keep the existing [launch environment allowlist](../../crates/termshare/src/pty/mod.rs). Never pass owner credentials, arbitrary executables or user-controlled shell strings to this path. Use a separate random launch ID because the current `Handle::from_workers` creates the session UUID after worker startup. Bind the launch to the resulting session once. Never reuse a previous helper's connection.

A supervised child with piped stdio can use `tokio::process` with the `process` feature enabled on the daemon crate, or the existing supervisor thread pattern. Prefer the former for asynchronous pipe handling. Use a single explicit serial owner task in the helper. Keep potentially blocking device discovery, open and teardown off the async executor. Give the managed mode its own input loop. Skip terminal raw mode, keyboard shortcuts, startup banners and all terminal queries. A literal Ctrl+X in authorized managed data is a payload byte, never a lifecycle operation.

## 4. Helper protocol and state machine

The private [v1 codec](../../crates/termshare-serial-protocol/src/codec.rs) uses a four-byte big-endian body length, a one-byte kind, a four-byte big-endian JSON header length, a UTF-8 JSON header and optional raw bytes. Body length covers kind, header length, header and payload. Kind 1 carries a request and kind 2 carries an event. The strict [header types](../../crates/termshare-serial-protocol/src/lib.rs) use a snake-case `type` tag and canonical decimal strings for 64-bit counters. The body limit is 128 KiB, the header limit is 8 KiB and each RX or TX payload must contain between one byte and 16 KiB. Only `write` and `rx` can carry a payload. Their `len` must match the exact number of raw bytes. A malformed or truncated frame ends the connection.

| Direction | Messages and required semantics |
|---|---|
| Daemon to helper | `Hello(version, launch_id, settings, target)`, `Open(op_id, epoch)`, `Close(op_id, epoch)`, `Status`, `Write(write_id, epoch, part, final, bytes)`, `Shutdown`. |
| Helper to daemon | `Ready(version, launch_id, capabilities)`, `Opened(op_id, epoch, identity)`, `Closed(op_id, epoch)`, `State`, `Written(write_id, epoch, part, count)`, `Rx(epoch, bytes)`, `Disconnected(epoch, reason)`, `Error(op_id, code, state)`. Correlate write failures by write ID and part. |

Reserve stdout exclusively for frames. Drain stderr separately with bounded, sanitized diagnostics. Process private pipe EOF as shutdown. Do not allow a child to outlive a dead daemon and retain the port indefinitely. Test parent loss, a blocked read, a stalled write and blocked output. Bound queues and keep control responsive. Process RX and terminal state changes in an ordered stream so that `Closed` acts as a barrier for the old epoch. Mark capture incomplete if any output is lost.

Track three independent counters. `revision` changes on every externally visible port transition, including a failed attempt. `epoch` identifies a single physical opening and is never reused. The existing input generation invalidates queued keyboard actions. Use monotonic counters with checked overflow and decimal strings for exposed 64-bit values.

| Port state | Allowed behavior |
|---|---|
| `closed` | Status and explicit open. A repeated close returns unchanged success. Type attempts fail immediately. |
| `opening` | One operation owns the transition. Reject conflicting operations as busy. Hold new RX until its opening is published. |
| `open` | Deliver RX, accept authorized input and permit close. A repeated open returns unchanged success without touching control lines. |
| `closing` | Block new writes and complete the release protocol. No automatic reopening. |
| `disconnected` | A previously open device disappeared. Release handles, invalidate old input, leave the helper alive and require explicit open after identity checks. |
| `unknown` | The daemon lacks a reliable outcome. Freeze writes and mutations, reconcile with the same helper or require owner intervention. Never report a confirmed release from a timeout. |

### Close and reopen invariants

1. At admission serialize lifecycle operations per session. Verify permission, deadline, expected revision and current state. Enter `closing`, fence all producers, advance input generation, revoke the keyboard lease and invalidate queued writes. Preserve valid observation and hardware grants on normal close. Reject new keyboard turns while closed.
2. Let a dispatched write reach a known result within a bounded deadline. A partial write must set the existing uncertain-input state. Never repeat it. A failed or cancelled [Tokio write](https://docs.rs/tokio/latest/tokio/io/trait.AsyncWriteExt.html#method.write_all) may have transmitted a prefix. Report uncertainty separately from whether the port handle has been released.
3. Cancel reads and join every task with a handle or split half. Drop the stream and all clones before acknowledging `Closed`. Preserve final old-epoch RX ordered before the acknowledgement. Reject later stale frames. Do not emit session EOF on port close. Successful release cannot guarantee delivery of bytes still buffered by a driver or device.
4. Keep observation cursors absolute. Finish any incomplete decoder state at the boundary and reset the serial projection and screen parser before the new stream. Do not splice a partial UTF-8 character, ANSI escape or prompt across two connections. Preserve historical transcript bytes. Mark the new stream's first offset in status and separate match windows at that offset. Wake outstanding waits with a documented boundary result or error. Preserve an already-issued write receipt when a combined wait is interrupted.
5. Revalidate the target and saved settings before a fresh open. Serialize the new epoch with the open acknowledgement, publish state, update input generation and discard stale events. Admit only new input. Never replay keys, queued pastes, terminal replies or agent work from an older epoch. Require a new keyboard lease and explicit owner recovery after an uncertain write.
6. Keep the device exclusive where supported. Do not let busy, missing or mismatched devices cause automatic fallback to a different adapter. A failed open releases partial resources and leaves a confirmed recoverable state when possible. A late open result after timeout must be reconciled or explicitly closed before permitting another attempt.

### Device identity and signal changes

Pin the initial selection. Never repeat a wildcard search or `--index` selection on open. Record the approved endpoint, line settings, and stable USB serial, VID/PID and interface information when available. Only permit a changed OS path if a unique, previously verified hardware identity matches and owner policy allows it. With weak identity, reject unattended rebinding after removal or re-enumeration. Require explicit owner confirmation. Agents cannot choose another device, path, speed or control line.

Opening a port can change DTR or RTS and reset a connected board. Surface the warning in CLI and Ratatui and document observed behavior for each adapter. Check the [serial port builder](https://docs.rs/serialport/latest/serialport/struct.SerialPortBuilder.html#method.dtr_on_open) and [SerialStream exclusivity](https://docs.rs/tokio-serial/latest/tokio_serial/struct.SerialStream.html#method.set_exclusive) for the locked versions. Test signal changes separately from zero-payload-byte guarantees.

## 5. Daemon authorization and compatibility

Use the existing owner and agent endpoints. Follow the [extended waits negotiation](../../crates/termshare/src/ipc/agent.rs) pattern. Add a `serial_control_v1` capability to the agent hello response and a backwards-compatible owner probe such as `Ping`. A new client checks support before sending new enum variants. For old daemons, expose unsupported status and preserve the original operations. Keep the nine existing tools usable. Never emulate a missing operation by typing into a PTY.

Add typed owner requests for managed creation, status, open, close, serial grant and serial revoke. Expose managed status in owner diagnostics and a capability in client views only when negotiated. Test decoding with old clients. If existing strict schemas reject new fields, provide a separate query instead of changing an old response. Keep the distinction between generic `serial` and controllable `managed_serial` explicit.

| Caller | Read serial status | Open or close | Send bytes |
|---|---|---|---|
| Owner | Yes | Yes, subject to transition guards | Existing controller rules while open |
| Unshared bridge | Same error as an unknown session | Denied | Denied |
| Observer | Sanitized status | Denied | Denied |
| Keyboard lease alone | Yes | Denied | Only while open and authorized |
| Serial control grant alone | Yes | Only the pinned target | Denied |
| Both grants | Yes | Yes | Existing input rules. Close terminates the keyboard lease. |

- Issue at most one serial control grant per session to a live observing bridge. Bind a random `control_id` to the session UUID, bridge connection, observation grant generation, pinned device and monotonic expiry. Start with a 1–300 second range for serial control. Do not renew on use. The owner explicitly delegates control. Require an attached controller by default, with no detached exception in the first release.
- A deliberate close preserves serial control until expiry, allowing the authorized open half of the cycle. A normal owner `take` reclaims both keyboard and serial control, including via the local prefix. Preserve observation. A serial-only revoke leaves other permissions unchanged. Full revoke, grant replacement, bridge loss, controller loss, session stop and device identity mismatch cancel hardware control. Expiry never automatically opens or closes a device.
- Use the daemon's existing full-ID lookup and authorization checks around [scoped agent work](../../crates/termshare/src/daemon/agent.rs). Recheck permission when committing a transition for dispatch and before returning sensitive results. Revoke cancels queued work. An already dispatched hardware action may finish. Publish the actual outcome to the owner even if the original caller disappeared.
- Reject an agent's lifecycle operation while a different bridge holds the keyboard. Explicit owner close may reclaim it after warning. Keep command text, raw payloads, credentials, hardware serial numbers and control IDs out of routine logs. Audit operation IDs, time, session, actor, outcome and state changes.
- Do not hold registry or session mutexes across OS I/O, helper waits or IPC sends. Reserve transitions atomically, perform I/O outside the lock, and commit only a matching launch, operation and epoch.

## 6. MCP contract

Expose exactly three additional tools. Generate input and output schemas from strict Rust types. Follow the existing `data` and `error` envelopes and reject unknown fields. Clients can discover the three tools even when an older daemon is connected. Return `unsupported_operation` locally in that case. For a visible unmanaged session return `not_managed_serial`.

| Tool | Required arguments | Successful result |
|---|---|---|
| `serial_status` | `session_id` | State, revision, input availability, current stream start and authorized control metadata, if any |
| `serial_close` | `session_id`, `control_id`, `request_id`, `expected_revision` | Confirmed release, resulting revision, whether a transition occurred and any previous write uncertainty |
| `serial_open` | Same fields as close, with a fresh request ID and latest confirmed revision | Confirmed open, resulting revision and the first readable offset for the new stream |

Use full UUID strings for IDs. Require a new client-generated UUID for each distinct intent. Use canonical unsigned decimal strings for revisions and offsets. Status is read-only. Mark open and close as potentially destructive, open-world mutations, with conservative non-idempotent tool hints. Some hardware reacts to the act of opening a port. No MCP argument may carry a port name, executable, shell string or serial setting.

### Example release and reacquisition

The owner has already shared the session and issued a serial grant. These examples show tool arguments and structured results. The bridge ID comes from the authenticated connection. An ordinary observer sees no `control` object. Clip any exposed transcript offset to the caller's current readable floor.

```json
{
  "tool": "serial_status",
  "arguments": {"session_id": "53cdfab5-469f-47a1-b74a-bc13777702bc"},
  "result": {
    "data": {
      "state": "open",
      "revision": "12",
      "stream_start": "500",
      "input_available": false,
      "uncertain_write": false,
      "control": {
        "control_id": "c1653b12-d6f0-48e6-a711-17366dbbf372",
        "remaining_ms": 110000
      }
    }
  }
}
```

`input_available` describes whether this caller may currently send bytes. A serial control grant alone leaves it false.

```json
{
  "tool": "serial_close",
  "arguments": {
    "session_id": "53cdfab5-469f-47a1-b74a-bc13777702bc",
    "control_id": "c1653b12-d6f0-48e6-a711-17366dbbf372",
    "request_id": "19cad565-f1b7-4b5f-b4e8-6f569fc5aa67",
    "expected_revision": "12"
  },
  "result": {
    "data": {
      "state": "closed",
      "revision": "14",
      "changed": true,
      "uncertain_write": false
    }
  }
}
```

Wait for the independent programmer to finish and release the device. Call `serial_status` again to verify state, current revision and remaining authorization. If the grant expired, request a new owner grant.

```json
{
  "tool": "serial_open",
  "arguments": {
    "session_id": "53cdfab5-469f-47a1-b74a-bc13777702bc",
    "control_id": "c1653b12-d6f0-48e6-a711-17366dbbf372",
    "request_id": "32acf622-523c-4067-a1fb-ae49556e670e",
    "expected_revision": "14"
  },
  "result": {
    "data": {
      "state": "open",
      "revision": "16",
      "changed": true,
      "stream_start": "824",
      "uncertain_write": false
    }
  }
}
```

Use the returned `stream_start` for a new boot-log wait. Capture that offset before admitting the first new RX byte so even an immediate boot prompt can be found. Existing readers can still page through earlier history within their original permissions.

### Retries and failures

- Use a dedicated lifecycle request ledger, separate from [byte-write sequences](../../crates/termshare-core/src/policy.rs). After authentication and scope checks, look up `(session_id, control_id, request_id)` before checking the current revision. Bind each entry to the operation and expected revision. Cache only bounded receipts and terminal errors, never payloads.
- Concurrent identical requests reserve a single operation. Return `in_progress` while pending or the recorded receipt afterwards. An ID reused with different arguments returns `request_conflict`. For a new ID verify the current revision before deciding whether the action is already satisfied. Reject stale requests with `revision_conflict`. Keep at most 64 accepted intents per short grant. Refuse additional intents when full instead of evicting protection against delayed duplicates.
- A cached receipt describes a past action. It cannot assert the device is still in that state. After a timeout, lost acknowledgement or cancellation after dispatch, surface `outcome_unknown` and query status. Never synthesize a fresh ID to retry blindly. Do not reopen a device as automatic compensation.
- Define and test `not_found`, `unsupported_operation`, `not_managed_serial`, `control_denied`, `control_expired`, `busy`, `port_busy`, `port_closed`, `device_missing`, `identity_mismatch`, `permission_denied`, `port_changed`, `in_progress`, `request_conflict`, `revision_conflict`, `rate_limited` and `outcome_unknown`. Keep platform error details on the owner side and avoid over-specific diagnosis if the OS error is ambiguous.
- Route new mutations through the bridge's write cancellation path and concurrency limits. Do not treat lifecycle requests as keyboard payloads. Existing `send_input`, `send_key` and `send_and_wait` must reject closed or changing ports before reserving new writes. For a combined call interrupted after transmission, preserve its receipt and report the observation boundary separately.

## 7. Implementation order

Each milestone ends in a testable change. S0–S3 and S5 can be implemented before Ratatui is available. S4 and [manager M6](ratatui-manager.md) are the same integration step.

### S0 — Pin current behavior

- [x] Inspect the current tree and project instructions. Run the existing serial, interactive and MCP tests. Preserve ordinary PTY, Plink and standalone monitor behavior.
- [x] Introduce a fake port with counters for opens, closes, outstanding handles, writes and received bytes. It must support partial writes, delayed release, identity replacement and late acknowledgements.

**S0 verification.** The Linux baseline at v0.4.4 (`93abe9c`) passed the standalone serial, interactive and MCP suites. The [fake port tests](../../crates/termshare-serial/src/fake.rs) verify that either split half retains the port and that release can precede acknowledgement. The [daemon input tests](../../crates/termshare/src/daemon/session/input/tests.rs) cover legacy serial line endings and simulate the Windows Plink flag for Ctrl+C. Both sets passed on Linux and compiled for Windows x64 and macOS ARM64. Native Windows and macOS execution, real Plink and physical adapters remain untested for S0.

### S1 — Implement the helper and codec

- [x] Add the shared protocol crate, fixed frame bounds, handshake, managed entry point and port state machine. Implement typed failures, bounded shutdown and control-line warnings.
- [x] Drive a managed helper through pipes in an integration test. Open, transmit, close, verify that no task retains the port, then reopen without changing PID. Test arbitrary binary payloads, fragmented frames and parent EOF.

**S1 handoff to the daemon.** Launch [the helper](../../crates/termshare-serial/src/managed.rs) with only `--managed` and private pipes. Send a v1 `Hello` with a non-nil launch UUID, one literal absolute device path or Windows COM name and all line settings. Verify the UUID, version and `managed_serial` flag in `Ready`. Show the DTR/RTS reset warning before opening. The helper starts closed at epoch zero. The first open attempt pins the resolved device when identifiable, even when acquisition fails because it is busy.

- Allocate a strictly increasing epoch for each fresh open attempt, including retries after failure. Use the current epoch for close and write. An open at the already-open epoch leaves the hardware alone.
- Send one write part at a time. Write IDs increase within an epoch. Parts start at zero, increase by one and end with `final: true`. The helper applies CR translation once. `Written.count` counts bytes accepted by the serial stream after translation. Optional echo returns those bytes in RX frames after the receipt. Firmware processing remains unconfirmed.
- Keep draining events while waiting for replies. A device write or pipe output has a two-second deadline. The handshake and device transitions have five-second deadlines. Treat a lost reply as uncertain. A partial or stalled serial write reports `outcome_unknown` and releases the stream. Parent EOF and `Shutdown` terminate the helper. Only a matching `Closed` confirms an explicit release.

**S1 verification.** The [Linux pipe tests](../../crates/termshare-serial/tests/managed.rs) passed with private PTYs, all 256 byte values, fragmented frames, a separate process holding the port, same-PID reopen, rejected stale input, symlink replacement, unplug and parent EOF. Codec and fake-port tests cover size limits, malformed frames, multipart writes, partial writes and stalled I/O. The tests compiled for Windows x64 and macOS ARM64. Native execution on those platforms and physical control-line behavior remain unverified.

### S2 — Add the managed session backend

- [x] Connect the helper to the existing daemon supervisor, transcript, screen, input and lifetime machinery. Separate physical close from worker EOF. Keep stream boundaries out of the transcript.
- [x] Account for the Windows PTY-specific LF and Plink restrictions in [input.rs](../../crates/termshare/src/daemon/session/input.rs). Retain them for affected legacy clients. Test managed line endings explicitly. Translate CR exactly once and document how echo and byte counts are reported.
- [x] Confirm that only acknowledged device writes produce successful managed receipts. A successful OS write cannot prove that firmware processed a command. Test disconnect, bounded teardown, controller resize and stale queued input.

**S2 handoff to the owner API.** The [session backend](../../crates/termshare/src/daemon/session/managed.rs) exposes internal entry points to the owner endpoint. `Handle::start_managed` verifies the private helper handshake and returns a running session with the port closed. S3 registers the handle under the startup gate and uses a separate revision-checked owner request for the initial open. A failed first open leaves a registered session.

- Only the [managed supervisor](../../crates/termshare/src/daemon/supervisor/managed.rs) talks to the helper. It uses a new epoch for every open attempt and checks each reply against the pending operation. Close, disconnect and reopen invalidate queued input and keyboard turns. The controller, viewers, observation grants, PID, session ID and absolute transcript offsets survive. Controller resize updates the virtual grid only. Reopening starts a fresh screen at the current size.
- Direct reads retain historical bytes. A literal or idle wait interrupted by a stream boundary returns `gap` with `next` at the current stream start or the oldest retained offset, whichever is later. The same applies to a wait starting before the current stream. A combined call retains its confirmed write receipt. No separator or port status is appended to the transcript.
- The daemon sends original input bytes. The helper translates each CR once according to the saved Enter setting and leaves explicit LF bytes intact. With Enter set to CRLF, a CR yields CRLF and an explicit CRLF yields CRLF followed by LF. Use CR for one configured Enter. Managed input bypasses ConPTY LF and Plink Ctrl+C restrictions. Optional echo arrives as ordinary RX after the matching acknowledgement and may duplicate a device echo.
- `written_bytes` counts device bytes after translation. An agent action must fit the 4096-byte limit both before and after translation. Human pastes use ordered parts of at most 16 KiB. Each part needs a matching ID, epoch, part number and count. A receipt confirms serial stream acceptance only. Partial, missing or mismatched replies leave input uncertain and are never retried automatically.

**S2 verification.** Formatting, workspace Clippy, `cargo xtask test` and `cargo xtask check-release` passed on Linux x64. The workspace and tests also passed `cargo check` for Windows x64 and macOS ARM64. [Linux virtual-port tests](../../crates/termshare/src/daemon/session/managed/tests.rs) cover release, same-process reopen, echo, line endings, resize, unplug and bounded shutdown. [Pipe tests](../../crates/termshare/src/daemon/supervisor/managed/tests.rs) exercise delayed and invalid acknowledgements, queued input, multipart pastes, cancelled close and split UTF-8. Normal close and stop allow immediate port reuse. After a forced kill, the Linux PTY master reported hangup and the helper was reaped, but the slave could remain busy because the kernel retained the exclusive flag. Treat forced termination as incomplete. Native Windows and macOS execution and physical UART behavior remain unverified.

### S3 — Deliver the owner CLI and policy

- [x] Add the owner commands and IPC capability. Pin device identity, implement status and timed authority, and enforce revision checks in the daemon. Add JSON contract tests.
- [x] Demonstrate that an independent process can open the device after close. While it owns the device exclusively, a rejected reopen must leave the helper alive and the external process undisturbed. Release the external handle and explicitly retry.

**S3 handoff.** The [owner CLI](../../crates/termshare/src/cli/serial.rs) probes `serial_control_v1` on owner ping. [IPC v1](../ipc-v1.md#managed-serial-owner-operations) documents the six operations. Use the UUID and decimal revision from status for mutations. CLI commands resolve aliases once and support `--expected-revision`. With `--json`, start is detached. An error returns a nonzero exit and an `error.code` field. If the session was created, the initial open error also includes its UUID.

- The helper pins the resolved endpoint on its first identifiable open attempt. It compares the Unix device node where applicable and USB VID, PID, serial and interface when available. The daemon retains the first confirmed identity. A replacement adapter requires a new owner-approved session.
- The [core policy](../../crates/termshare-core/src/policy.rs) binds one 1–300 second hardware turn to the live observation grant. Granting requires a controller and a previously opened device. Ordinary close preserves the turn. Serial-only revoke preserves observation and keyboard access. `take` reclaims both controls. See S5 for the agent endpoint and driver checks.

**S3 verification.** The [owner CLI tests](../../crates/termshare/tests/serial.rs) used a private Linux PTY and a separate standalone monitor. A busy reopen left that monitor able to write and the closed helper alive. Explicit retry restored the same UUID and PID. The tests also cover failed first open, stale revisions, adapter replacement, controller loss, takeover and expiry while closed. The old-daemon fixture saw only the capability probe after hello. Linux formatting, Clippy, workspace tests, release checks and archive checksum passed. Extracted binaries found the sibling outside the build tree, failed cleanly with the helper missing and passed close/reopen after restoration. Windows x64 and macOS ARM64 passed cross-checks only. Physical serial devices, signal changes and native execution on those two platforms remain unverified.

### S4 — Integrate the Ratatui manager

- [x] Complete [manager M6](ratatui-manager.md). Show session and hardware states separately, a targeted port dialog and distinct serial-control permissions. Disable unsafe actions when stale or unconfirmed.
- [x] Cover both `termshare ui` and the attached menu. Confirm that menu entry, cancellation, navigation and return send no bytes and never change the port by themselves.

**S4 handoff.** The [manager](../../crates/termshare/src/cli/ui/) checks owner capabilities and reads serial status by UUID. In `p`, use `c` or `o` for port changes and `g` or `r` for hardware grants. Each confirmation includes the device, baud and revision. The panel rechecks the selection, grant ID and port status before sending a single owner request. A target that cannot fit in the dialog requires the serial CLI. See the [usage guide](../usage.md#release-a-port-without-ending-the-session).

**S4 verification.** The [Linux virtual port tests](../../crates/termshare/tests/serial.rs) exercised both panels. The controller stayed attached while an independent monitor acquired the released port. Reopening preserved the UUID and PID, delivered new output and left the transcript free of panel text. Hardware-only revoke preserved keyboard and observation access. See [M6](ratatui-manager.md#m6--connect-the-managed-serial-backend) for scope and platform limits. S5 extends the comparison to MCP.

### S5 — Expose MCP and test retry behavior

- [x] Extend agent negotiation, operation validation, scoped work dispatch and authorization at the actual dispatch point. Publish the three tools and update [MCP documentation](../mcp-v1.md). Regenerate schemas from Rust.
- [x] Update [the MCP test](../../crates/termshare/tests/mcp.rs) from nine to twelve tools and three to five mutations in the full configuration. Test both supported MCP protocol versions, an older daemon, duplicate calls and two bridges with the same display label.
- [x] Test read-only, keyboard-only, control-only and combined rights. Cover expiry while closed, revocation before dispatch, owner takeover, authenticated reconnect and an old request arriving after a subsequent reopen. Assert exactly one hardware transition per accepted intent.

**S5 handoff.** The [MCP bridge](../../crates/termshare/src/mcp/tools.rs) exposes twelve tools, including five mutations. Both MCP versions generate schemas from the [Rust types](../../crates/termshare/src/mcp/types.rs) at discovery. The [agent endpoint](../../crates/termshare/src/daemon/agent.rs) advertises `serial_control_v1` independently of extended waits. Device paths, line settings and adapter identifiers stay in the owner view. See the [serial contract](../mcp-v1.md#managed-serial-ports).

The [session ledger](../../crates/termshare/src/daemon/session/managed/agent.rs) keeps up to 64 accepted intents per hardware grant. Admission checks authority before looking up a duplicate and checks the revision before accepting a new intent. The driver checks the live grant, keyboard holder, revision and cancellation immediately before committing a change. A dispatched transition finishes independently of caller lifetime. The session rechecks rights before returning results.

**S5 verification.** The [Linux virtual port test](../../crates/termshare/tests/mcp/serial.rs) used two same-label bridges, an attached controller and a standalone panel. CLI, MCP and panel agreed on the closed and reopened states. Duplicate close, late replay after open, grant exhaustion, expiry while closed, takeover, reconnect and fresh input all passed. [Driver tests](../../crates/termshare/src/daemon/supervisor/managed/tests.rs) exercised pre-dispatch revocation, cancellation, lost acknowledgement and terminal device errors. The packaged bridge also ran against the S4 daemon built from `2580d20` on both MCP versions. Serial requests returned `unsupported_operation` while listing sessions and extended waits continued to work. Linux workspace tests, formatting, Clippy, release checks and archive checksum passed. Windows x64 GNU and macOS ARM64 were cross-checked only. Native platform and physical device checks remain in S6.

### S6 — Verify native targets and document limitations

- [x] Extend the [managed Linux PTY tests](../../crates/termshare-serial/tests/managed.rs), retain the [standalone test](../../crates/termshare-serial/tests/terminal.rs) and add platform-independent fake-port tests for all CI runners.
- [x] Run native Linux checks. Add managed mode to the opt-in [RP2040-Zero checks](../../hardware/rp2040-zero/README.md) alongside legacy coverage.
- [x] Run native Windows and macOS checks for this revision. [CI run 52986866247](https://github.com/slyshykO/termshare/actions/runs/52986866247) passed for `ac6cfba`.
- [x] Verify managed release, reuse and physical unplug recovery on the [Windows RP2040-Zero USB CDC fixture](../release-checks.md#windows-board-checks-on-2027-01-02).
- [ ] Run physical tests on each supported host and adapter. Record driver, adapter, OS, exclusive-open result, unplug behavior and any DTR/RTS pulse in the [release matrix](../release-checks.md#managed-serial-verification-s6). Never infer electrical behavior from a PTY.
- [x] Verify packaged binaries can find each other outside the build tree. Check helper mismatch, permission errors and missing helper with no accidental hardware access.
- [x] Update the README, [usage guide](../usage.md#share-a-port-with-an-external-tool), troubleshooting, release checks and CLI help. Include a complete observe → delegate → close → external use → open → new keyboard turn example.

```sh
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable test --locked -p termshare-serial-protocol
cargo +stable test --locked -p termshare-serial
cargo +stable test --locked -p termshare --test interactive
cargo +stable test --locked -p termshare --test mcp
cargo +stable xtask test
cargo +stable xtask check-release
```

Run the lockfile update after changing manifests and before locked checks. Keep physical hardware tests opt-in.

**Final acceptance.** Connect two observers and a human controller. Authorize only one bridge to operate the port. Have it close the UART twice with the same request ID. Verify a single close, unchanged session identity and no leaked handles. Let an independent tool claim and release the device. Reopen, verify a fresh boot message and prove the first device input is the one new byte deliberately sent after reauthorization. Then stop the session and immediately reuse the port. Repeat with unplug, stale input and a duplicate old close request.

**Linux verification on 2026-12-31.** All commands above passed on Ubuntu x64, including the archive checksum check after packaging. The [MCP tests](../../crates/termshare/tests/mcp/serial.rs) exercised duplicate close, external access, fresh simulated boot output, new input, simulated unplug and late replay. Eight helper cycles showed no device descriptors after close. The [managed fixture check](../../crates/termshare/tests/mcp/board.rs) also passed on a private PTY with the host build of the fixture protocol. The first byte after reopening was Space. This exposed an attachment startup race, fixed by waiting for the first daemon update before showing control.

The [package checks](../../xtask/src/package/smoke.rs) verified a closed start and clean rejection of missing, incompatible and non-executable helpers. A separate extracted Linux run with the install directory off PATH returned `permission_denied` on an inaccessible PTY path, then recovered in the same session and released the device for an independent process three times. The Windows x64 GNU and macOS ARM64 targets passed compile checks only. The RP2040-Zero host tests and Thumbv6-M firmware build passed. No physical device was available.

**Native verification for `ac6cfba`.** The Windows x64, Ubuntu x64 and macOS ARM64 CI jobs passed. On 2027-01-02 the Windows x64 MSVC checks above also passed locally, along with WSL2 interop and eight closed-session cleanup cycles. See the [release checks](../release-checks.md#managed-serial-verification-s6) for the initial timeouts, reruns and hardware coverage.

## 8. Codex handoff

> Implement the managed serial workstream in this document. Read current repository instructions and inspect the existing supervisor, session actor, serial monitor and MCP contracts first. Preserve all legacy modes. Deliver S0–S3 as a working owner-controlled path, then S5 for MCP and S4 when the Ratatui manager is available. Finish with S6. Keep hardware tests separate from software verification. Report any untested platform or signal behavior. Do not add automatic flashing, arbitrary agent-selected ports, a network listener or shell-based control commands.
