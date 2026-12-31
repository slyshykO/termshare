# Native and hardware checks

Record the OS build, client version, adapter, firmware and observed bytes for each run. See the [manual validation matrix](blueprints/Termshare_Implementation_Plan.md#manual-validation-matrix) for the full release criteria.

Record results in the [release matrix](release-checks.md) for the candidate being tested. Start with `cargo xtask check-release`. Use `cargo xtask check-ssh` on Linux and `cargo xtask check-wsl` on Windows. For an identified RP2040-Zero fixture, run `cargo xtask check-board COM3 --wsl` with the actual port. This writes to the selected device.

## PTY fixture

- [ ] Run `cargo run --locked -p termshare --example fixture` on native Windows, Linux and macOS.
- [ ] Verify the prompt appears without a newline, the first byte is Space, resize changes the reported dimensions and final output drains before EOF.
- [ ] Check Windows startup queries and shutdown with an idle reader.
- [ ] Check Unix detach and reattach while keeping the writer open.

## Managed serial ports

Run on a dedicated test device only. Verify its identity and record the application revision, OS build, CPU, driver version, adapter, USB identifiers, port and line settings. Keep separate records for each host and adapter.

- [ ] Run `cargo xtask check-board PORT --managed` on the [USB CDC fixture](../hardware/rp2040-zero/README.md). Record the competing open result, access after close, first byte after a fresh grant and immediate reuse after stop. Run the legacy Plink check separately.
- [ ] On a UART with a known boot banner, follow the [handoff example](usage.md#share-a-port-with-an-external-tool). Compare UUID, helper PID and handle counts before and after repeated cycles. Wait from the open receipt's `stream_start` for a fresh banner. Verify the first deliberate byte independently on the wire.
- [ ] In a separate run, disconnect the test device during an active keyboard turn. Check that the session stays running, the lease ends and stale input is rejected. Repeat the original close request while its grant remains valid. Confirm no new transition. Reconnect and inspect identity before any explicit open. Record the OS error or recovery and whether a new session was needed.
- [ ] With suitable instrumentation on a physical adapter, record DTR and RTS transitions, pulse widths and any reset at first open, close, external access, reopen, stop and unplug. Mark unavailable lines and unmeasured behavior explicitly. A USB CDC reply or virtual port cannot establish electrical behavior.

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
