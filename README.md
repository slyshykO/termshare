# Termshare

Termshare is a planned shared PTY runner. A local daemon will keep a terminal session alive while a human and authorized MCP clients connect and disconnect.

**Current status** — The Rust workspace, CLI parser and headless PTY fixture are ready. The CLI supports help, version and argument validation. Session commands and the MCP bridge exit with a diagnostic until their backends are implemented.

## Build and check

Use stable Rust with Cargo, rustfmt and Clippy. From the workspace root, run

```sh
cargo build --workspace --locked
cargo run --locked -p termshare -- --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The test suite includes the PTY fixture. Run it on its own with

```sh
cargo run --locked -p termshare --example fixture
```

The fixture launches a copy of itself in a native PTY. It waits for a prompt without a newline, sends Space, resizes the PTY from 100×30 to 110×35, then sends `z` and `q`. It checks the child's numbered input reports, 2,048 lines of final output, successful exit and EOF. It needs no serial hardware or SSH account.

To interact with the child directly, append `-- --child` to the fixture command. Each byte prints in hex. Press `q` to emit the final burst and quit.

## Workspace

- [termshare-core](crates/termshare-core/src/lib.rs) holds platform-independent validation and the module boundaries for transcript reads, matching, policy and session state.
- [termshare](crates/termshare/src/main.rs) is the single application binary. It contains the [CLI](crates/termshare/src/cli/mod.rs) and modules for the daemon, PTY, terminal, IPC and MCP adapters.
- [Implementation plan](Termshare_Implementation_Plan.md) covers milestones and acceptance criteria. The initial workspace locks only the dependencies used by this build.
- [Local IPC](docs/ipc-v1.md), [MCP tools](docs/mcp-v1.md) and [hardware checklist](docs/hardware-checklist.md) describe the planned interfaces and manual checks.
