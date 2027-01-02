# Local IPC v1

The [IPC design](blueprints/Termshare_Implementation_Plan.md#9-ipc-v1) describes the full protocol. M6 implements the following subset.

Both endpoint records carry a numeric `protocol` field. An absent field means the original v1 format. Clients reject an explicit mismatch before sending the token. The daemon checks the version on each frame. The owner ping includes the daemon build and protocol. Use `daemon status` to compare builds, then finish the sessions and restart with matching binaries when upgrading. A common frame version alone does not guarantee that older builds implement newer operations.

- The daemon holds a singleton file lock and publishes separate 256-bit credentials in `owner.json` and `agent.json` after binding both listeners. A restart rotates the instance and both tokens. Keep these records private. The endpoints distinguish roles within a trusted user account. Programs running as that user can read both records.
- On Unix the runtime lives under a private `$XDG_RUNTIME_DIR/termshare` or `$HOME/.termshare`. The directory must have mode 0700, sockets and records 0600. Both sides check peer UID. Windows uses a user-only `%LOCALAPPDATA%\termshare` directory and local named pipes restricted to the logon SID. The client matches the pipe server PID against its record. Set `TERMSHARE_RUNTIME_DIR` to an absolute private directory to isolate a test instance.
- Each frame holds a four-byte big-endian payload length and one UTF-8 JSON object. The first frame must be a version 1 hello. Limit unauthenticated payloads to 4 KiB and authenticated payloads to 1 MiB.
- Send `hello` with the endpoint token within three seconds. A malformed frame, wrong version or bad credential closes the connection. Each reply echoes the request ID and carries either `ok` or `error`.
- Both endpoints support `ping`. Only the owner accepts `create`, `list`, `info`, `log`, `attach`, `take`, `agents`, `share`, `give`, `revoke`, `stop` and `shutdown`. The daemon keeps the child and its PTY alive when clients disconnect.
- A log request uses `session_id` and either a line count in `tail` or a decimal byte offset in `cursor`. Each reply carries up to 16 KiB of projected text. A follower polls with the UUID and the previous page's `next` cursor until `eof`.

## Managed serial owner operations

Probe the owner `ping` response for `"serial_control_v1":true` before using this extension.
A missing flag means `unsupported_operation`. The agent endpoint uses separate, grant-scoped arguments and results. A generic session with `serial:true` has no port controls.

| Owner operation | Arguments and result |
| --- | --- |
| `serial_start` | Supply `name`, one literal `target` and `settings` with baud, databits, stopbits, parity, flow, enter and echo. Registers a closed session after the helper handshake. The CLI issues a separate open by default so a rejected open still leaves the caller with a session UUID. |
| `serial_status` | Supply `session_id` as a name, UUID or unique prefix. Returns a full owner snapshot. |
| `serial_open`, `serial_close` | Supply the full `session_id` and `expected_revision`. The daemon checks the revision before accepting even a no-op. Wait for a confirmed result before relying on release. |
| `serial_grant`, `serial_revoke` | Supply the full `session_id`, `expected_revision` and `bridge_id`. Grant also requires `ttl_ms` from 1000 through 300000, a previously opened device, a live observation grant and an attached controller. |

A successful operation returns `session_id`, `name`, `pid`, `session_state`,
`managed_serial`, `controller_attached`, `target`, `settings`, pinned `identity` when available, port
`state`, `revision`, `stream_start`, `changed`, `uncertain_write`, `last_error`
and optional `control` with `bridge_id`, `control_id` and `remaining_ms`.
The owner panel checks `controller_attached` separately from the current
keyboard writer. If an older daemon omits it, the panel disables new hardware
grants. Revisions and offsets are canonical decimal strings. The port revision advances
at reservation and completion, including failed open attempts. Hardware grants
have their own IDs and do not advance the port revision.

Serial control survives an ordinary close. It ends on expiry, takeover,
revocation or replacement of observation, controller or bridge loss, stop or
device identity mismatch. Keyboard turns end on close. Closing, disconnecting
and reopening interrupt waits with `gap` and a resumable cursor. Managed write
receipts count device bytes after CR translation and require acknowledgement
from the helper. The existing list, info and original nine MCP schemas stay unchanged.

## Agent connection

An agent sends its display label with `hello` and receives a fresh `bridge_id`. The daemon binds this UUID to the connection. In addition to `ping` it accepts [seven observation, three leased input and two serial control operations](mcp-v1.md) and `cancel {request_id}` for this connection only. Use full session UUIDs. Requests can complete out of order. Match replies to the request ID. Each bridge can have 16 in-flight calls, including up to four waits. Excess work returns `busy`. A full reply queue or stalled write disconnects the bridge.

The agent hello advertises `"serial_control_v1":true` independently of extended waits. If absent or false, the bridge keeps all three serial tools discoverable and returns `unsupported_operation` locally. The [serial contract](mcp-v1.md#managed-serial-ports) uses full UUIDs and decimal revision strings. A serial mutation's `request_id` identifies an intent within a session and control grant. The IPC frame ID used for cancellation is separate. Both changes count against the normal call limit and follow write cancellation rules. They consume no keyboard sequences.

The agent hello reply advertises `"extended_waits":true`. If the flag is missing or false, the bridge returns `unsupported_operation` locally for `wait_for_any`, `wait_for_idle` and `send_and_wait`. It never translates a combined call into a separate write. The original six operations remain available.

The independent `"output_timestamps_v1":true` capability enables [timestamped output](mcp-v1.md#timestamped-output) on `read_output` and `send_and_wait`. Without it the bridge rejects `include_timestamps: true` locally with `unsupported_operation` before dispatch. When false or omitted, the bridge leaves the argument off the wire and the daemon omits `timestamps` from the page. Timing metadata follows the same grant, cursor and dispatch checks as the text.

All four wait operations share the same four slots. A combined request reserves one call and one wait slot before writing. It validates both phases, uses the original read grant for the entire request and builds the first output page at reply time. The bridge allows 40 seconds for a call, including up to three seconds for the PTY write and 30 seconds for observation.

The owner checks `agents` and sends `share {session_id, bridge_id, history, screen}` or `revoke {session_id, bridge_id}`. Replacing a grant invalidates the previous generation. The daemon wakes affected waits and checks the grant again before dispatching results. Connection loss removes every grant for that bridge. Bytes already sent cannot be recalled.

## Input leases

The owner sends `give {session_id, bridge_id, ttl_ms, allow_detached}` for a live grant. The daemon accepts `ttl_ms` from 1,000 to 10,800,000 inclusive. It requires a running session and a controlling attachment unless detached input is explicitly allowed. `take {session_id}` returns control to the human. An input grant never comes from an agent operation.

The agent sends `send_input`, `send_key` or `send_and_wait` with its session UUID, lease UUID and sequence. A single session writer checks the live grant, lease, time and sequence immediately before dispatch. It writes one entire action, including its ending, outside the session lock. The latest action and receipt live in memory only for that lease. A partial failure or loss of the request during dispatch freezes agent writes until the owner inspects the session and uses `take`. Check [the tool contract](mcp-v1.md#controlled-input) for the exact retry rules.

## Interactive connection

`attach` takes `session_id`, `view`, `cols` and `rows`. The last two describe the drawable viewport after reserving the local status row. The response carries the resolved session UUID and a new `attachment_id`. A second controller gets `busy`. The connection now accepts only `key`, `paste`, `resize`, `take`, `resync` and `detach` with that attachment ID. Read-only clients can resize their own viewport, resynchronize or detach. The daemon acknowledges input after the PTY write or confirmed managed device write. Never replay a write after a lost response.

A separate `input` event carries the holder, remaining seconds, generation, in-flight and uncertainty flags. Controller key and paste requests echo that generation. The writer discards stale requests across a grant change. A local status row displays these updates outside the PTY grid.

The daemon interleaves replies with `snapshot`, `diff` and `exit` events. A snapshot contains a formatted virtual screen, dimensions, a decimal `revision` and the transcript `end` captured together. Diffs identify the prior revision in `base`. Collect `data` for one revision in order from `part` 1 through `parts` before drawing. On a missing part or incorrect base, discard the update and send `resync`. Each viewer holds its own baseline. Disconnect releases the attachment and any controller rights.

Keep the wire types in [ipc/wire.rs](../crates/termshare/src/ipc/wire.rs) and platform-specific endpoint setup in the adjacent Unix and Windows modules.
