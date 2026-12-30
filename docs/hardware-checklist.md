# Native and hardware checks

Record the OS build, client version, adapter, firmware and observed bytes for each run. See the [manual validation matrix](blueprints/Termshare_Implementation_Plan.md#manual-validation-matrix) for the full release criteria.

Record results in the [release matrix](release-checks.md) for the candidate being tested. Start with `cargo xtask check-release`. Use `cargo xtask check-ssh` on Linux and `cargo xtask check-wsl` on Windows. For an identified RP2040-Zero fixture, run `cargo xtask check-board COM3 --wsl` with the actual port. This writes to the selected device.

## PTY fixture

- [ ] Run `cargo run --locked -p termshare --example fixture` on native Windows, Linux and macOS.
- [ ] Verify the prompt appears without a newline, the first byte is Space, resize changes the reported dimensions and final output drains before EOF.
- [ ] Check Windows startup queries and shutdown with an idle reader.
- [ ] Check Unix detach and reattach while keeping the writer open.

## Live sessions

For the [RP2040-Zero fixture](../hardware/rp2040-zero/README.md), use the opt-in counted ping and Space check. This exercises the USB CDC path. Electrical UART timing and control lines still need a separate adapter check.

- [ ] Run a shell and SSH session. Check Unicode, control keys, resize and terminal restoration.
- [ ] Use a second adapter or loopback to measure UART bytes during startup, detach, reattach and bridge restart. Expect no unsolicited input.
- [ ] Compare Space, CR, LF, CRLF and Ctrl+C on the wire for every supported client.
- [ ] Verify the same child and port survive closing all viewers and restarting a bridge. A new bridge needs a fresh grant.
- [ ] Check two independent readers, input handoff and takeover at a clean prompt.
- [ ] With the dedicated firmware's next-byte probe armed, open **Ctrl+]** then **m**, visit help and close with `q`. Check that Space is the first byte (`20` hex). Compare `count` before and after a second menu visit and verify the child PID is unchanged. The opt-in `check-board` test performs these checks.
- [ ] Check WSL2 launching the Windows bridge against the native daemon.
- [ ] Stop and reap the child, then immediately reopen the port. Repeat after unplugging the adapter.

Keep agent writes disabled on any configuration that fails the release checks.
