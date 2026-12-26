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
cargo test --locked --test mcp -- --rp2040-zero COM3
```

The test starts an isolated daemon and a detached Plink session at 115200 baud, 8N1 with no flow control. It shares the session with a real MCP bridge, grants a short lease and checks the initial count. It sends a uniquely tagged ping, waits for the matching response, then repeats the acknowledged sequence. The receipt must be identical and the board counter must increase by exactly one. Finally it requests a raw key, checks that Space produces `byte=20`, takes back input, revokes access and closes the serial session.

## Manual protocol

Send printable ASCII lines up to 64 bytes with CR, LF or CRLF. Each response ends in CRLF except the key prompt. Unknown, malformed and oversized lines produce `error`. Empty lines are ignored.

| Input | Response |
| --- | --- |
| `ping check-1` | `pong check-1 count=1` on the first ping |
| `ping` | `pong count=2` on the next ping |
| `count` | `count=2` without changing the count |
| `key` | `key> ` followed by `byte=XX` when the next byte arrives |

Use `send_input` with `ending` set to `cr` for line commands. For the key check, wait for `key>` and use `send_key` with `Space`. Enter sends CR. A CRLF terminator is consumed as one line ending.
