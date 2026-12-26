# Local IPC v1

The [IPC design](../Termshare_Implementation_Plan.md#9-ipc-v1) describes the full protocol. M2 implements the following subset.

- The daemon holds a singleton file lock and publishes separate 256-bit credentials in `owner.json` and `agent.json` after binding both listeners. A restart rotates the instance and both tokens. Keep these records private. The endpoints distinguish roles within a trusted user account. Programs running as that user can read both records.
- On Unix the runtime lives under a private `$XDG_RUNTIME_DIR/termshare` or `$HOME/.termshare`. The directory must have mode 0700, sockets and records 0600. Both sides check peer UID. Windows uses a user-only `%LOCALAPPDATA%\termshare` directory and local named pipes restricted to the logon SID. The client matches the pipe server PID against its record. Set `TERMSHARE_RUNTIME_DIR` to an absolute private directory to isolate a test instance.
- Each frame holds a four-byte big-endian payload length and one UTF-8 JSON object. The first frame must be a version 1 hello. Limit unauthenticated payloads to 4 KiB and authenticated payloads to 1 MiB.
- Send `hello` with the endpoint token within three seconds. A malformed frame, wrong version or bad credential closes the connection. Requests run sequentially per connection. Each reply echoes the request ID and carries either `ok` or `error`.
- Both endpoints support `ping`. Only the owner accepts `create`, `list`, `info`, `log`, `stop` and `shutdown`. The agent endpoint has no session access. The daemon keeps the child and its PTY alive when clients disconnect.
- A log request uses `session_id` and either a line count in `tail` or a decimal byte offset in `cursor`. Each reply carries up to 16 KiB of projected text. A follower polls with the UUID and the previous page's `next` cursor until `eof`. Terminal events, concurrent waits and agent operations belong to later milestones.

Keep the wire types in [ipc/wire.rs](../crates/termshare/src/ipc/wire.rs) and platform-specific endpoint setup in the adjacent Unix and Windows modules.
