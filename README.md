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

## Make scripts

The optional F# driver requires the .NET SDK, Git and Rust. Use `make.bat` on Windows,
`bash ./make.sh` on Linux or macOS, or `dotnet fsi --exec make.fsx --` on any platform.
The launchers resolve the project directory from their own path.

```powershell
.\make.bat --help
.\make.bat tools
.\make.bat build --release
.\make.bat run -- --version
.\make.bat test
.\make.bat version
```

`build`, `run` and `test` default to debug mode and accept `--release`. For `run`,
put application arguments after `--`. The test command runs the Cargo suite and tests
the release workflow using a temporary local Git remote. Use `clean` to remove Cargo outputs.

### Release a version

**`set-version X.Y.Z` commits, tags and pushes.** Run it on a clean `main` branch with
its upstream configured. Fetch the latest tags and run tests first. The version must
be three decimal numbers without leading zeros, greater than every local release tag.
Both `0.1.0` and `v0.1.0` count. Pass the new version without the `v` prefix.

```powershell
.\make.bat set-version 0.2.0
```

This example updates the shared version in `Cargo.toml` and the workspace entries in
`Cargo.lock`, commits `Release v0.2.0`, and tags that commit `v0.2.0`. It runs
`git push` followed by `git push --tags`, which publishes **all local tags**.
If a push fails, the release commit and tag stay local. Resolve the Git error and
retry the two push commands without running `set-version` again.

## Workspace

- [termshare-core](crates/termshare-core/src/lib.rs) holds platform-independent state. Its [tests](crates/termshare-core/tests) cover concurrent reads, Unicode paging, incremental matching, grants and lifecycle deadlines.
- [termshare](crates/termshare/src/main.rs) is the single application binary. It contains the [CLI](crates/termshare/src/cli/mod.rs) and modules for the daemon, PTY, terminal, IPC and MCP adapters.
- [Implementation plan](Termshare_Implementation_Plan.md) covers milestones and acceptance criteria. The initial workspace locks only the dependencies used by this build.
- [Local IPC](docs/ipc-v1.md), [MCP tools](docs/mcp-v1.md) and [hardware checklist](docs/hardware-checklist.md) describe the planned interfaces and manual checks.
