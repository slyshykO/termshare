# Termshare changelog

## Unreleased

## 0.4.5 - 2027-01-02

### Added

- MCP `read_output` and `send_and_wait` accept `include_timestamps: true` to show when the daemon published each range of output. Plain calls keep their existing text and cursor format.
- Controllers can press **Ctrl+]** then **x** and confirm with **y** to stop the attached session. Escape cancels the prompt. Plain **Ctrl+X** keeps its application-specific behavior.
- `cargo xtask publish` replaces the removed `cargo xtask package` command and builds a tested local archive and checksum. Use `-d DIR` or `--directory DIR` to also install or update the release in `DIR/termshare`.

- Added a private managed mode to `termshare-serial` that can release and reopen a serial port in the same process. Existing standalone and PTY sessions keep their current behavior.
- Added the internal managed serial session backend. Closing the port preserves the session and transcript, ends the keyboard turn and interrupts pending waits. Managed writes require helper acknowledgement.
- Use `termshare serial start`, `status`, `close` and `open` to release a port for another program and reattach it to the same session. The owner CLI supports JSON, revision checks and separate timed hardware grants through `serial grant` and `serial revoke`.
- Press `p` in `termshare ui` or the attached manager to inspect a managed serial port, close or reopen it, and manage hardware grants separately from keyboard turns. The panel checks the revision before applying a confirmed change.
- MCP observers can use `serial_status`. A separate timed hardware grant enables `serial_close` and `serial_open` for the pinned device. The daemon checks the revision and remembers up to 64 requests per grant to prevent duplicate transitions.
- Added `cargo xtask check-board PORT --managed` for the dedicated RP2040-Zero fixture. Release checks verify the extracted helper without opening a device.

### Fixed

- The attachment now waits for the daemon's keyboard state before displaying control, so the first keys after attaching to a managed port use the current input generation.

## 0.4.4 - 2026-12-30

### Added

- Press **Ctrl+]** then **m** in a controller to manage MCP access for the current session without detaching. The menu respects `--prefix` and returns to the live screen after a confirmed keyboard handoff.
- Run `termshare ui` in a separate terminal to monitor sessions, share future output, give timed keyboard turns, reclaim input and revoke MCP access. The panel keeps selections by UUID and rechecks access before applying confirmed changes.
- Run `cargo xtask run` or `cargo x run` to launch `termshare` from the workspace. Use `--release` for an optimized build, `-p` or `--package` to select another package and `--` to pass program arguments.

### Changed

- The maximum keyboard turn is now 3 hours in both the terminal manager and the CLI. The manager still defaults to 60 seconds. `termshare give --for` accepts whole seconds, minutes or hours, such as `90s`, `45m` or `3h`. Restart the daemon with the updated binary to use longer turns.

## 0.4.3 - 2026-12-29

### Added

- The repository now includes the [MIT license](LICENSE).

### Changed

- Release builds now optimize for size, use link-time optimization, strip debug information and trim build paths from object files.
- The MCP bridge now uses `rmcp` 3.17.1. Its integration tests validate schemas with `jsonschema` 0.68.0.

## 0.4.2 - 2026-12-28

### Changed

- The RP2040-Zero USB fixture now uses `pastey` and `critical-section` through local adapters in place of the unmaintained `paste` and `bare-metal` packages.

## 0.4.1 - 2026-12-28

### Added

- The [usage manual](docs/usage.md) covers terminal sessions, serial consoles and MCP access. Release archives include an offline copy.
- Run `cargo xtask audit` to check all three Cargo lockfiles against RustSec. Tagged releases require a successful audit before publication.

## 0.4.0 - 2026-12-28

### Added

- Inspect live MCP connections, grants and input leases with `termshare doctor [SESSION] [--json]`.
- Wait for the first of several prompts with `wait_for_any` or detect quiet output with `wait_for_idle`.
- Send a leased text action and collect its receipt, wait result and first output page with `send_and_wait`. The bridge blocks this operation on older daemons before sending input.

### Changed

- Releases can publish Windows and Linux packages even if the macOS build fails. Branch and pull request CI still require macOS.

## 0.3.0 - 2026-12-28

### Added

- Connect to serial devices with the bundled `termshare-serial` monitor, either directly or inside a detachable Termshare session.
- List ports with `--list` or use `--find` to get a single port name for scripts. Filter by USB identifiers, manufacturer, product or serial number. If several ports match, narrow the filters or choose one with `--index`.
- Configure baud rate, data bits, parity, stop bits, flow control, local echo and Enter line endings. Press Ctrl+X to close the monitor or use `-y` to reserve Ctrl+Y for exit.

## 0.2.0 - 2026-12-26

### Added

- Run programs in detached sessions, then reconnect to the same process, read its transcript or wait for output.
- Attach in read-only mode or take control of a session. Resize the terminal and detach without stopping the child.
- Share a session with MCP clients. Grant each connection separate read access or a time-limited turn at the keyboard.
- Test serial input and control handoff with the RP2040-Zero fixture.
- Download native Windows, Linux and macOS packages with SHA-256 checksums from GitHub Releases.

### Changed

- The CLI reports the Git tag or commit description in `termshare --version`.
- Build, test, package and release commands now run through `cargo xtask`. The release command updates this changelog.

### Fixed

- Ctrl+C reaches Windows console programs such as `ping` when you control an attached session.

## 0.1.0 - 2026-12-26

### Added

- The core library tracks session state, bounded UTF-8 transcripts, independent waits and per-client permissions.
- The initial CLI validates arguments and displays help and version information.
- A native PTY fixture exercises terminal input, resizing and output at process exit.
