# RP2040-Zero USB serial fixture

This standalone Rust project targets a Waveshare RP2040-Zero with a 12 MHz crystal and 2 MiB of flash. It exposes a USB CDC serial port. No sensor, GPIO wiring or external UART is required. The ping counter lives in RAM and resets when the board reboots.

## Build and load

Run these commands from this directory. The firmware uses a separate Cargo workspace so the ARM target and linker script stay local to the fixture.

```sh
rustup target add thumbv6m-none-eabi
cargo test --locked --lib --target host-tuple
cargo build --locked --release
cargo install elf2uf2-rs --locked --target host-tuple
elf2uf2-rs target/thumbv6m-none-eabi/release/termshare-rp2040-zero target/termshare-rp2040-zero.uf2
```

**Flashing replaces the installed firmware.** Use a spare board. Hold BOOT while connecting USB, then release it. Verify the `RPI-RP2` volume belongs to that board and copy the generated UF2 to it. The disk should disappear and a serial port should appear. Look for USB product `RP2040-Zero serial fixture`, serial `TS-RP2040-TEST`. The test identifiers are for local development.

## Dependency compatibility

Two [Cargo patches](Cargo.toml) apply only to this firmware workspace.
The HAL and Cortex-M libraries require the original package names, so
`cargo tree` shows local paths and versions ending in `+termshare`.
The fixture no longer builds the unmaintained crates.io implementations.

- [`compat/paste`](compat/paste/src/lib.rs) re-exports the `pastey` macro
  for `rp2040-hal` and `pio`.
- [`compat/bare-metal`](compat/bare-metal/src/lib.rs) provides only the
  interrupt marker and legacy interrupt-number trait required by `cortex-m`
  0.7. Its mutex comes from `critical-section`. The HAL's USB driver uses
  `critical_section::with` to lock shared state across cores. Masking
  interrupts on one core cannot protect against access from the other core.

When upgrading dependencies, check `cargo tree --locked -i paste` and
`cargo tree --locked -i bare-metal` here. Remove each patch, workspace member
and adapter once its last upstream consumer has migrated. Rebuild the firmware
and run `cargo xtask audit` from the repository root.

## Run the physical MCP check

**Both modes write to the selected device.** Use only a dedicated board running this firmware. Close other clients. From the Termshare repository root, replace `COM3` with the verified COM name or absolute device path. Neither command flashes a board. On Windows, either command accepts `--wsl` for one Windows bridge launched through WSL2.

### Managed port

```sh
cargo xtask check-board COM3 --managed
```

This mode uses the sibling helper at 115200 8N1 without flow control. It needs no Plink installation. A second monitor must fail to open the busy port. A controller synchronizes the fixture with CR, CR and `count`. Two live MCP bridges observe it. Only one receives hardware control and a keyboard turn. It arms `key`, then the human visits the manager and returns.

The authorized bridge closes twice with the same request UUID. A standalone monitor must acquire and release the port without transmitting. The bridge reopens, repeats the old close and verifies the session UUID, helper PID and current open revision. Input with the old lease must fail. After a fresh keyboard grant, both bridges and the controller must see `byte=20` for Space. The standalone monitor must acquire the port again immediately after stop.

The next-byte check relies on the fixture retaining its probe across ordinary port closes. It ignores LF directly after CR. USB disconnect clears the probe, and this firmware emits no boot banner. A missing response is a failed check. Inspect the fixture before repeating it. On a separate run, follow the [unplug and signal checklist](../../docs/hardware-checklist.md#managed-serial-ports). Record OS, driver, adapter, exclusive access, unplug results and measured DTR/RTS behavior in the [release matrix](../../docs/release-checks.md#managed-serial-verification-s6).

### Legacy PTY

Install Plink on PATH for the original check.

```sh
cargo xtask check-board COM3
```

Add `--wsl` on Windows to run one bridge through WSL2. The test starts an isolated daemon and Plink at 115200 baud, 8N1 with no flow control. A real interactive client synchronizes the fixture, then a leased bridge arms a next-byte probe. The client detaches, the bridge restarts and a controller reattaches. Two fresh bridges must independently see the Space response and the same tagged ping. Retrying the ping must return the same receipt and leave the count unchanged.

The client reclaims input with Ctrl+] then t and verifies a stale write fails. The test stops Plink and immediately reopens the port. It expects Enter as the next byte and checks the retained count. A final human Ctrl+C probe reports whether ETX reached the board or the client exited. The fixture is left ready for line commands. See the [recorded exceptions](../../docs/release-checks.md).

## Manual protocol

Send printable ASCII lines up to 64 bytes with CR, LF or CRLF. Each response ends in CRLF except the key prompt. Unknown, malformed and oversized lines produce `error`. Empty lines are ignored.

| Input | Response |
| --- | --- |
| `ping check-1` | `pong check-1 count=1` on the first ping |
| `ping` | `pong count=2` on the next ping |
| `count` | `count=2` without changing the count |
| `key` | `key> ` followed by `byte=XX` when the next byte arrives |

Use `send_input` with `ending` set to `cr` for line commands. For the key check, wait for `key>` and use `send_key` with `Space`. Enter sends CR. A CRLF terminator is consumed as one line ending.
