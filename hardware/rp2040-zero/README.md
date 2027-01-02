# RP2040-Zero USB serial fixture

This standalone Rust project targets a Waveshare RP2040-Zero with a 12 MHz crystal and 2 MiB of flash. It exposes a USB CDC serial port. No sensor, GPIO wiring or external UART is required. The ping counter lives in RAM and resets when the board reboots.

The onboard RGB LED on GPIO16 blinks white once a second. Red, green and
blue turn on together for 500 ms, then off for 500 ms. The blink indicates
that the firmware loop is running, even before a serial client connects.

## 1. Prepare the firmware tools

Run these commands from this directory. The firmware uses a separate Cargo workspace so the ARM target and linker script stay local to the fixture.

```sh
rustup target add thumbv6m-none-eabi
cargo install elf2uf2-rs --version "^2.2.0" --locked --target host-tuple
cargo test --locked --lib --target host-tuple
```

The [Cargo runner](.cargo/config.toml) needs `elf2uf2-rs -d`. The install
command accepts 2.2.0 or a newer 2.x release. We tested 2.2.0. If you already
have a compatible version, check that `elf2uf2-rs --help` lists `-d, --deploy`
and skip installation. Keep `--target host-tuple` on the test command to
run the protocol tests on your computer.

## 2. Flash the board over USB

**Flashing replaces the installed firmware.** Use a dedicated test board.
Hold **BOOT** while connecting it with a USB data cable, then release **BOOT**.
The bootloader appears as a drive named `RPI-RP2`. The fixture serial port
appears only after the board boots the new firmware.

Verify that the drive belongs to the test board. **Only one RP2040 boot
drive should be mounted** because the runner selects the destination
automatically. On Linux, open the drive in the file manager if it has
not mounted yet.

On Windows or Linux, run this from `hardware/rp2040-zero` on the host
where the drive is mounted.

```sh
cargo run --locked --release
```

Cargo builds the firmware and passes the ELF to `elf2uf2-rs -d`, which
converts it and copies the UF2 to the board. When the drive disappears,
[verify the serial port](#3-verify-the-serial-port).

### Manual alternative

To select the destination yourself, or if the runner cannot find the
mounted drive, create the UF2 locally and follow **one** copy procedure
below. These two commands leave the installed firmware unchanged.

```sh
cargo build --locked --release
elf2uf2-rs target/thumbv6m-none-eabi/release/termshare-rp2040-zero target/termshare-rp2040-zero.uf2
```

#### Windows (PowerShell)

Find the drive letter. If you built in WSL and Windows shows the USB drive,
run the copy from PowerShell in the same project directory.

```powershell
Get-Volume -FileSystemLabel RPI-RP2
```

Replace `E:\` with that drive, then copy the UF2 to its root.

```powershell
$board = 'E:\'
$info = Join-Path $board 'INFO_UF2.TXT'
if ((Get-Content -LiteralPath $info -ErrorAction Stop) -contains 'Board-ID: RPI-RP2') {
    Copy-Item -LiteralPath .\target\termshare-rp2040-zero.uf2 -Destination $board
} else {
    throw 'Check the RP2040 boot drive letter.'
}
```

#### Linux

Find the mount point for the row labelled `RPI-RP2`. If it is blank, open
the drive in your file manager to mount it, then check again.

```sh
lsblk -o NAME,LABEL,MOUNTPOINTS
```

Replace the example path with the actual mount point, such as
`/run/media/$USER/RPI-RP2`. Copy the file into that directory. Never
write the UF2 directly to a block device such as `/dev/sdb`.

```sh
board="/media/$USER/RPI-RP2"
if grep -q '^Board-ID: RPI-RP2' "$board/INFO_UF2.TXT"; then
    cp target/termshare-rp2040-zero.uf2 "$board/" && sync
else
    echo "Check the RP2040 mount point." >&2
fi
```

## 3. Verify the serial port

The board reboots automatically and the `RPI-RP2` drive disappears. From
the **Termshare repository root**, find the fixture by its USB identifiers.

```sh
cargo run --locked -p termshare-serial -- --find --vid 16c0 --pid 27dd --serial TS-RP2040-TEST
```

Use the returned port (for example `COM3` on Windows or `/dev/ttyACM0` on
Linux) in the [physical MCP check](#run-the-physical-mcp-check). Windows
may display a generic **USB Serial Device** name. If the boot drive is
still visible, check the copy destination and release **BOOT** before
reconnecting. If neither device appears, try another USB data cable.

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
