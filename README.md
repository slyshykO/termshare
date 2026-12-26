# Termshare

Termshare runs local programs in daemon-owned pseudoterminals. You can close the launching terminal, follow a transcript from another client and stop the program later.

**Current status (M2)** — Detached sessions and local daemon control work. Interactive attachment, keyboard input, sharing and MCP are pending. The CLI requires `run --detached` so it cannot accidentally launch a program when an interactive session was expected.

## Try a detached session

After building, put `target/debug` on your PATH or use the full path to the binary. This example starts a shell that will wait for input. On Windows replace `sh` with `cmd.exe`.

```sh
termshare daemon start
termshare daemon status
termshare run --name demo --detached -- sh
termshare list --json
termshare info demo
termshare log demo --tail 20
termshare log demo --follow
```

Press Ctrl+C to leave the log follower. From any terminal in the same login session, check that the PID is unchanged, then clean up.

```sh
termshare info demo
termshare stop demo
termshare daemon stop
```

- `daemon serve` runs in the foreground. Normal shutdown refuses live sessions. `daemon stop --force` stops them first. Termshare waits for its direct children and PTY workers. Descendants that detach can outlive their parent. A daemon crash loses in-memory sessions and logs.
- `run` prints a UUID. Use that ID, an unambiguous prefix of at least eight hex digits or the alias. Sessions start private at 100×30. A reused alias replaces its finished session. Up to eight live sessions and eight finished sessions are retained, the latter for up to ten minutes.
- `log` prints the last 100 lines by default, bounded by the 4 MiB transcript. `--tail 0 --follow` starts with future output. Follow resumes at each returned byte offset and reports gaps and incomplete capture on stderr. Redraws can repeat text. Treat child output as untrusted.
- The caller resolves the executable and `--cwd`. Pass UTF-8 arguments after `--` and explicitly select a shell for shell syntax. Windows launches `.exe` files. The [environment allowlist](crates/termshare/src/pty/mod.rs) includes PATH, home, locale, system and temporary directories. TERM is `xterm-256color`. Add `--ssh-auth-sock` to forward SSH_AUTH_SOCK.
- `--serial` marks a session as a serial client. M2 sends no application input in either mode. On Windows it answers only a leading ConPTY startup cursor query. Stopping a serial client does not stop the attached board.

## Core model

Each `Session` owns one UTF-8 transcript. Readers supply absolute byte offsets and resume at the returned `next` position. A page reports evicted bytes in `dropped`. Requests before the grant's privacy floor fail even when the ring has already evicted that history.

The caller supplies monotonic elapsed time through `Session::advance_to`. Tests advance directly to lease, wait, drain and retention deadlines. A wait checks one page per poll. Poll again on `More`, wait for a change or deadline on `Pending`, and use the returned offset on `Ready`. Revalidate the grant before sending a response.

The [streaming parser](crates/termshare/src/terminal/projection.rs) feeds projected text to the core. It strips terminal escape sequences and preserves tabs, carriage returns and newlines.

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

The [detached integration test](crates/termshare/tests/detached.rs) uses a private temporary runtime. It recovers from a killed daemon, rejects the wrong endpoint token, kills a real log follower, checks the child's PID and counter, drains final output and verifies that the fixture releases a file lock on shutdown.

The test suite also includes the PTY fixture. Run it on its own with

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
