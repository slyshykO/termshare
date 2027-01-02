# MCP v1

For step-by-step setup, see [Connect Claude Code to Termshare](claude-code.md).

The [bridge](../crates/termshare/src/mcp) runs as `termshare mcp --label codex`. Launch one process per client with stdin and stdout piped. Each line on stdout is a JSON-RPC message. Diagnostics go to stderr. The Rust MCP SDK handles discovery and request metadata for 2026-07-28 and initialization for 2025-11-25.

## Grant access

1. Start the daemon and the target session. Ask the client to call `list_sessions` with `{}`. Compare its `bridge_id` with `termshare doctor SESSION` or `termshare agents --json`. A label is untrusted display text.
2. Run `termshare share SESSION BRIDGE`. This exposes output published from that moment, including future echoes and redraws. Add `--history` to include up to 4 MiB of retained output. Add `--screen` separately to expose the live screen, including older text.
3. List sessions again to get the full `session_id` and visible `oldest` and `end` offsets. Repeating `share` replaces all options and sets a new floor.
4. Run `termshare revoke SESSION BRIDGE` before sensitive work. Closing the bridge also releases access. Restarting it or reconnecting to the daemon requires sharing with its new ID. None of these actions stops the child.

These grants limit the MCP interface. Programs with unrestricted access to the owner's account can invoke owner commands directly. Treat all output as untrusted data. A fresh session gives stronger separation when a program can redisplay secrets.

Run `termshare doctor [SESSION] [--json]` as the owner to check daemon reachability, versions, live bridge UUIDs, grants and input state. Omit the session to see all sessions. The report excludes transcript content and endpoint tokens. An offline daemon gives `"reachable":false`. A saved MCP registration is visible only in the client. The diagnostic leaves the session and grants unchanged.

## Read-only tools

| Tool | Arguments | Behavior |
| --- | --- | --- |
| `list_sessions` | `{}` | Returns the bridge UUID and only its granted sessions. |
| `read_output` | `session_id`, `cursor`, optional `max_bytes` and `include_timestamps` | Choose a page limit of 4–16384 bytes, default 4096. Use `next` to continue. `dropped` counts evicted bytes. |
| `wait_for` | `session_id`, `cursor`, `literal`, optional `timeout_ms` | Searches existing and future text for a case-sensitive literal of 1–512 UTF-8 bytes, including prompts without newlines. Default 5000 ms, maximum 30000 ms, zero polls. |
| `wait_for_any` | `session_id`, `cursor`, `literals`, optional `timeout_ms` | Searches for 1–8 case-sensitive literals of 1–512 UTF-8 bytes each. The first completed match wins. Ties favor the lowest zero-based `matched_index`. |
| `wait_for_idle` | `session_id`, `cursor`, `idle_ms`, optional `timeout_ms` | Waits for 1–30000 ms without new transcript bytes. Returns `idle`, `timeout`, `gap` or `eof`. |
| `serial_status` | `session_id` | Read the [managed port state and your own control grant](#managed-serial-ports). |
| `read_screen` | `session_id` | Requires `--screen`. Returns the last complete rows within 32 KiB. A truncated screen keeps the original grid dimensions and zero-based cursor coordinates. |

Use decimal strings for absolute UTF-8 byte offsets. Each call has its own cursor. For example, if the visible range starts at `"120"`, a wait can use

```json
{"session_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","cursor":"120","literal":"ready>","timeout_ms":5000}
```

On `matched`, `next` follows the first match. On `timeout` it preserves a potential partial match. On `gap` it points to a resumable position after eviction or a managed stream change. On `eof` the final output has been scanned. Use the original cursor with `read_output` to inspect the surrounding text. The `incomplete` flag reports a capture failure.

### Timestamped output

Set `include_timestamps` to `true` on `read_output` or `send_and_wait` to see when the daemon published each part of the text. By default the page omits `timestamps`. For example, read a saved boot cursor with

```json
{"session_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","cursor":"120","include_timestamps":true}
```

The page appears in `data` for `read_output` and in `data.output` for `send_and_wait`. An example page is

```json
{
  "text": "Booting\nlogin:",
  "start": "120", "next": "134", "end": "134", "dropped": "0",
  "has_more": false, "eof": false, "incomplete": false,
  "timestamps": [
    {"start": "120", "unix_ms": 1798800000000},
    {"start": "128", "unix_ms": 1798800002350}
  ]
}
```

Here the daemon published `login:` 2.35 seconds after `Booting`. Each entry applies from its absolute UTF-8 byte offset up to the following entry or the page's `next`. The first entry always starts at the first returned byte, even when a grant or cursor starts partway through a chunk. An empty page has `timestamps: []`. The text and cursor units stay unchanged.

- Times are Unix milliseconds on the daemon host. Buffering and terminal redraws can group or split lines. Adjacent chunks in the same millisecond share an entry. Host clock changes can move timestamps backwards. Waits still use a monotonic clock.
- Each session keeps up to 16,384 timing entries alongside the 4 MiB transcript. If older text outlives its timing entry, its range has `"unix_ms":null`. Only lost text counts toward `dropped`.
- A timed page stops after 128 entries or at the normal byte limit, whichever comes first. While `has_more` is true, call `read_output` at `next` with `include_timestamps` enabled. This also continues a combined response without repeating the write.
- An older daemon without [timestamp support](ipc-v1.md#agent-connection) yields `unsupported_operation` before any input is sent. Plain calls still work.

### Watch a boot

Start at the last observed cursor to avoid matching an earlier boot. For example, call `wait_for_any` with

```json
{"session_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","cursor":"120","literals":["login:","Kernel panic","U-Boot ","TestBoard #"],"timeout_ms":30000}
```

A `matched_index` of 1 means `Kernel panic` completed first. Only a match includes an index. A timeout preserves the longest suffix that might complete any candidate. Resume at `next` with the same literals. A gap breaks all partial matches.

For a quiet board, call `wait_for_idle` with the same session and cursor and an `idle_ms` value such as 2000. Silence starts at registration or the last new transcript bytes, whichever is later. A resize or lease change leaves the clock alone. Once caught up, idle wins a tie with timeout. Silence alone cannot establish a successful boot or a hang.

All waits default to 5000 ms and accept `timeout_ms` from 0 to 30000. Each bridge can have 16 calls in progress, including up to four waits. `wait_for_any`, `wait_for_idle` and `send_and_wait` require a daemon that advertises [extended waits](ipc-v1.md#agent-connection). With an older daemon they return `unsupported_operation` before sending input.

Results carry the same JSON in text and `structuredContent`, either `{"data": ...}` or `{"error":{"code":"...","message":"..."}}` with `isError` set. Unknown and private sessions both return `not_found`. The catalog remains available when the daemon is down. On `daemon_unavailable`, start the daemon and repeat the grant procedure. No tool can create a session, grant permissions or stop a child.

## Managed serial ports

Use `termshare serial start` with the matching helper. The `--serial` flag on a PTY does not grant access to a device. Opening or closing a port can change DTR or RTS and reset the board. A hardware grant allows the bridge to interrupt output and end a keyboard turn.

The owner shares the session, keeps a controller attached and grants one bridge hardware control for 1–300 seconds. Use the full bridge UUID from `list_sessions`. The device must have opened successfully at least once.

```sh
termshare share board BRIDGE_ID
termshare serial grant board BRIDGE_ID --for 120s
```

1. Call `serial_status` with the full `session_id`. Every observer can see the port `state`, decimal `revision`, `stream_start`, `uncertain_write` and whether their own keyboard turn allows input (`input_available`). Only the hardware grant holder receives `control` with `control_id` and `remaining_ms`. Device paths, settings, hardware identifiers and other bridges' credentials stay private.
2. Call `serial_close` with the current revision and grant. Generate a fresh request UUID for this intent. For example, the arguments could be

   ```json
   {"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","control_id":"c1653b12-d6f0-48e6-a711-17366dbbf372","request_id":"19cad565-f1b7-4b5e-9f69-123456789abc","expected_revision":"12"}
   ```

3. Check the receipt for `state`, `revision`, `changed` and `uncertain_write`. Wait for confirmed release before using an independent tool. An ordinary close ends the keyboard turn and preserves observation and hardware control. Output while closed is lost. The bridge cannot run a programmer through these tools.
4. Once the other program releases the port, refresh `serial_status`. If authorized, call `serial_open` with the same four fields, a new request UUID and the latest revision. Only the pinned device can open. The receipt also includes `stream_start`. Use it immediately as the cursor for a boot wait. Offsets respect the current readable floor. Reopening never grants input.

The hardware grant does not renew on use. A different bridge holding the keyboard blocks port changes. Use `termshare serial revoke board BRIDGE_ID` to withdraw hardware control alone. Owner takeover reclaims both controls. Replacing or revoking observation, losing the bridge or controller, stopping the session or encountering an identity mismatch ends hardware control. Expiry leaves the port as it is. A previously dispatched operation can finish after revocation.

### Serial retries and errors

Each hardware grant accepts up to 64 distinct intents, including successful no-ops. The daemon checks a known request ID before the current revision. An exact duplicate returns the recorded result or `in_progress`. A cached result describes the original action. Query status for the current state. On cancellation, timeout, a lost reply or `outcome_unknown`, inspect status and consult the owner. Never generate a new request ID to repeat an uncertain operation automatically.

| Error | Meaning and recovery |
| --- | --- |
| `unsupported_operation`, `not_managed_serial`, `not_found` | The daemon lacks the capability, the visible session uses a PTY, or the UUID is unknown or unshared. |
| `control_denied`, `control_expired` | Check `serial_status` and ask the owner for a new grant if necessary. |
| `busy`, `in_progress` | Another operation or keyboard holder blocks the change, or the same request is pending. |
| `revision_conflict`, `request_conflict` | A new intent used a stale revision, or an existing ID was reused with a different action or revision. |
| `rate_limited` | The grant is full. Existing receipts remain protected. |
| `port_closed`, `port_changed` | Input is unavailable. Inspect the port and request a fresh keyboard turn after reopening. |
| `port_busy`, `device_missing`, `permission_denied`, `open_failed` | Have the owner check exclusive access, connection and OS permissions. |
| `identity_mismatch` | Have the owner verify the adapter and start a new session for a replacement device. |

## Controlled input

The owner first runs `termshare share SESSION BRIDGE`, then `termshare give SESSION BRIDGE --for 60s` at a clean prompt. A turn lasts from 1 second to 3 hours. The maximum `remaining_ms` is 10,800,000. The owner may explicitly add `--allow-detached` to allow a turn without a controller. During a turn only the holding bridge sees `lease` on its `list_sessions` entry. Use its `lease_id`, `next_seq` (initially 1) and `remaining_ms`. Use a fresh list after any handoff. Never infer permission from a label or terminal text.

| Tool | Additional fields | Effect |
| --- | --- | --- |
| `send_input` | `text`, optional `ending` | Nonempty UTF-8 text without C0, C1 or DEL. Choose `none` (default), `cr`, `lf` or `crlf`. The whole action must fit in 4096 bytes. |
| `send_and_wait` | `text`, `ending`, either `literals` or `idle_ms`, optional `timeout_ms`, `max_bytes` and `include_timestamps` | Sends one text action under the same limits as `send_input` and observes from the receipt's `before` offset. The ending is required. |
| `send_key` | `key` | One of `Enter`, `Space`, `Tab`, `Escape`, `Backspace`, `Up`, `Down`, `Left`, `Right`, `CtrlC` or `CtrlD`. Arrows follow the current cursor mode. CtrlC sends a keypress. |

**Windows serial exception.** ConPTY can drop LF. In a session marked `--serial`, `send_input` and `send_and_wait` accept only `none` or `cr` on Windows. The daemon also rejects `send_key` with `CtrlC` for a Windows serial executable named `plink.exe`, which intercepted Ctrl+C in the hardware check. Both refusals return `invalid_argument` before dispatch and preserve the sequence. Human keystrokes still go to the child. See the [matrix](release-checks.md) before granting input.

For example, at an authorized shell prompt the client could call `send_input` with

```json
{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","seq":1,"text":"echo ready","ending":"cr"}
```

A successful receipt such as `{"data":{"seq":1,"written_bytes":11,"before":"500"}}` confirms the PTY write or the managed helper’s acknowledged device write. Use `before` with `wait_for` or `read_output` to inspect fast replies. Device delivery and command execution need independent confirmation.

- Wait for a receipt before starting another action. An identical retry of the latest sequence on a valid lease returns the same receipt or `in_progress`. A different payload, a skipped number or an older sequence returns `sequence_conflict`.
- On `busy`, inspect outstanding work. On `write_denied` or `lease_expired`, refresh the list and contact the owner. Never guess a sequence to repeat an uncertain command.
- Cancelling a request sends no keystrokes. A write already dispatched may finish even after takeover. On `outcome_unknown` or a lost response, stop sending and have the owner inspect the device and command line. After a partial or timed-out write, run `termshare take SESSION` once the writer has returned, then explicitly grant a new turn if appropriate.
- The foreground daemon reports write metadata on stderr, including time, session and bridge IDs, byte count, sequence and result. It omits command contents.

### Send once and read the reply

At an authorized U-Boot prompt, a `send_and_wait` call might look like this. Substitute the current session ID, lease ID and sequence from `list_sessions`.

```json
{"session_id":"53cdfab5-469f-47a1-b74a-bc13777702bc","lease_id":"9c372c05-0846-45bc-9da4-f60b03d6a8ab","seq":1,"text":"printenv ipaddr","ending":"cr","literals":["TestBoard #","U-Boot "],"timeout_ms":5000,"max_bytes":4096}
```

The result contains three fields under `data`.

- `receipt` confirms the PTY or managed serial write. Its `before` cursor includes fast replies and may also include an echo or unrelated output.
- `wait` gives the observation status and `next` cursor. A timeout preserves the receipt. A managed port transition interrupts pending waits with `gap` and a resumable cursor, preserving any completed write receipt. Continue with a read-only wait at `wait.next`.
- `output` is the first `read_output` page from `before`, using the same page limits. Check `dropped` and follow `output.next` for further pages. The match may lie beyond the first page.

The wait starts after the write. Changing the wait condition on an otherwise valid duplicate can repeat observation from the original receipt. The daemon deduplicates the text and ending across `send_input` and `send_and_wait`. Lease expiry or takeover allows an existing wait to finish while the original read grant remains valid. Revoking or replacing that grant suppresses pending results. A missing result cannot tell you whether the action ran.

The [integration test](../crates/termshare/tests/mcp.rs) runs both protocol versions against a private daemon and validates responses against the exported [tool schemas](blueprints/Termshare_Implementation_Plan.md#10-mcp-tools-and-schemas). Run it with `cargo test --locked --test mcp`.
