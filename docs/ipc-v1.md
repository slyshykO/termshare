# Local IPC v1

The [IPC design](../Termshare_Implementation_Plan.md#9-ipc-v1) defines the proposed handshake, frames, operations and limits. No listeners are implemented yet.

- The daemon will expose separate local owner and agent endpoints. A connection authenticates before sending requests. Its endpoint determines which operations it can use.
- Each frame holds a four-byte big-endian payload length and one UTF-8 JSON object. The first frame must be a version 1 hello. Limit unauthenticated payloads to 4 KiB and authenticated payloads to 1 MiB.
- A reply echoes the outstanding request ID and carries either `ok` or `error`. Events omit the request ID.
- A bridge disconnect releases that connection's grants and leases. The daemon keeps the child and its PTY alive.

Keep the wire types in [ipc/wire.rs](../crates/termshare/src/ipc/wire.rs) and platform-specific endpoint setup in the adjacent Unix and Windows modules.
