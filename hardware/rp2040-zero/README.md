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

## Run the physical MCP check

Install Plink on PATH and close other clients of the fixture port. From the Termshare repository root, replace `COM3` with the fixture's port. This writes to the selected device. Use only a board running this firmware.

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
