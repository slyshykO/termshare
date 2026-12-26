# Termshare

Termshare is a planned shared PTY runner. A local daemon will keep a terminal session alive while a human and authorized MCP clients connect and disconnect.

**Current status (M1)** — The core library implements bounded transcript reads, independent waits, session lifecycle and per-bridge grants. The CLI supports help, version and argument validation. Session commands and the MCP bridge exit with a diagnostic until their backends are implemented.

## Core model

Each `Session` owns one UTF-8 transcript. Readers supply absolute byte offsets and resume at the returned `next` position. A page reports evicted bytes in `dropped`. Requests before the grant's privacy floor fail even when the ring has already evicted that history.

The caller supplies monotonic elapsed time through `Session::advance_to`. Tests advance directly to lease, wait, drain and retention deadlines. A wait checks one page per poll. Poll again on `More`, wait for a change or deadline on `Pending`, and use the returned offset on `Ready`. Revalidate the grant before sending a response.

The core accepts already projected text. Terminal decoding, the daemon, IPC and actual input dispatch belong to later milestones.

## Build and check

Use stable Rust with Cargo, rustfmt and Clippy. From the workspace root, run

```sh
cargo build --workspace --locked
cargo run --locked -p termshare -- --version
cargo run --locked -p termshare -- --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The binary embeds the output of `git describe --tags --dirty=+ --always` at build time.
Both `-V` and `--version` show the tag on a tagged commit, a description such as
`0.1.0-3-gabcdef0` after three more commits, or a short commit hash when no tag is
reachable. Changes to tracked files add a trailing `+`. Builds without Git or a
checkout use the Cargo package version.

The test suite includes the PTY fixture. Run it on its own with

```sh
cargo run --locked -p termshare --example fixture
```

The fixture launches a copy of itself in a native PTY. It waits for a prompt without a newline, sends Space, resizes the PTY from 100×30 to 110×35, then sends `z` and `q`. It checks the child's numbered input reports, 2,048 lines of final output, successful exit and EOF. It needs no serial hardware or SSH account.

To interact with the child directly, append `-- --child` to the fixture command. Each byte prints in hex. Press `q` to emit the final burst and quit.

## Workspace

- [termshare-core](crates/termshare-core/src/lib.rs) holds platform-independent state. Its [tests](crates/termshare-core/tests) cover concurrent reads, Unicode paging, incremental matching, grants and lifecycle deadlines.
- [termshare](crates/termshare/src/main.rs) is the single application binary. It contains the [CLI](crates/termshare/src/cli/mod.rs) and modules for the daemon, PTY, terminal, IPC and MCP adapters.
- [Implementation plan](Termshare_Implementation_Plan.md) covers milestones and acceptance criteria. The initial workspace locks only the dependencies used by this build.
- [Local IPC](docs/ipc-v1.md), [MCP tools](docs/mcp-v1.md) and [hardware checklist](docs/hardware-checklist.md) describe the planned interfaces and manual checks.
