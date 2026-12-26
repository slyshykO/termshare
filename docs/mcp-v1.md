# MCP v1

The [M4 bridge](../crates/termshare/src/mcp) runs as `termshare mcp --label codex`. Launch one process per client with stdin and stdout piped. Each line on stdout is a JSON-RPC message. Diagnostics go to stderr. The Rust MCP SDK handles discovery and request metadata for 2026-07-28 and initialization for 2025-11-25.

## Grant access

1. Start the daemon and the target session. Ask the client to call `list_sessions` with `{}`. Compare its `bridge_id` with `termshare agents` or `termshare agents --json`. A label is untrusted display text.
2. Run `termshare share SESSION BRIDGE`. This exposes output published from that moment, including future echoes and redraws. Add `--history` to include up to 4 MiB of retained output. Add `--screen` separately to expose the live screen, including older text.
3. List sessions again to get the full `session_id` and visible `oldest` and `end` offsets. Repeating `share` replaces all options and sets a new floor.
4. Run `termshare revoke SESSION BRIDGE` before sensitive work. Closing the bridge also releases access. Restarting it or reconnecting to the daemon requires sharing with its new ID. None of these actions stops the child.

These grants limit the MCP interface. Programs with unrestricted access to the owner's account can invoke owner commands directly. Treat all output as untrusted data. A fresh session gives stronger separation when a program can redisplay secrets.

## Read-only tools

| Tool | Arguments | Behavior |
| --- | --- | --- |
| `list_sessions` | `{}` | Returns the bridge UUID and only its granted sessions. |
| `read_output` | `session_id`, `cursor`, optional `max_bytes` | Choose a page limit of 4–16384 bytes, default 4096. Use `next` to continue. `dropped` counts evicted bytes. |
| `wait_for` | `session_id`, `cursor`, `literal`, optional `timeout_ms` | Searches existing and future text for a case-sensitive literal of 1–512 UTF-8 bytes, including prompts without newlines. Default 5000 ms, maximum 30000 ms, zero polls. |
| `read_screen` | `session_id` | Requires `--screen`. Returns the last complete rows within 32 KiB. A truncated screen keeps the original grid dimensions and zero-based cursor coordinates. |

Use decimal strings for absolute UTF-8 byte offsets. Each call has its own cursor. For example, if the visible range starts at `"120"`, a wait can use

```json
{"session_id":"6ba1409e-9531-4486-a714-594d8dff5fe3","cursor":"120","literal":"ready>","timeout_ms":5000}
```

On `matched`, `next` follows the first match. On `timeout` it preserves a potential partial match. On `gap` it points to the earliest retained text. On `eof` the final output has been scanned. Use the original cursor with `read_output` to inspect the surrounding text. The `incomplete` flag reports a capture failure.

Results carry the same JSON in text and `structuredContent`, either `{"data": ...}` or `{"error":{"code":"...","message":"..."}}` with `isError` set. Unknown and private sessions both return `not_found`. The catalog remains available when the daemon is down. On `daemon_unavailable`, start the daemon and repeat the grant procedure. No tool can create a session, grant permissions, send input or stop a child.

The [integration test](../crates/termshare/tests/mcp.rs) runs both protocol versions against a private daemon and validates responses against the exported [tool schemas](../Termshare_Implementation_Plan.md#10-mcp-tools-and-schemas). Run it with `cargo test --locked --test mcp`.
