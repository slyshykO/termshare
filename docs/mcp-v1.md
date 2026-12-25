# MCP v1

The [tool contract and schemas](../Termshare_Implementation_Plan.md#10-mcp-tools-and-schemas) describe the planned stdio bridge. The current CLI reserves the command and sends diagnostics to stderr.

| Milestone | Tools | Access |
| --- | --- | --- |
| M4 | `list_sessions`, `read_output`, `wait_for` | Each bridge sees only its own grants. Reads and waits use independent transcript offsets. |
| M4 | `read_screen` | The owner grants screen access separately. |
| M5 | `send_input`, `send_key` | Require an active input lease and the next sequence number. |

Keep stdout for newline-delimited JSON-RPC. Use decimal strings for UTF-8 byte offsets. Reconnecting creates a fresh bridge identity with no grants. Session creation, shutdown and authorization stay on the owner endpoint.
