# Install and troubleshoot Termshare

See the [usage manual](usage.md) for a walkthrough of shell sessions, serial ports and MCP access.

Compare the archive SHA-256 with the adjacent `.sha256` file before extracting it. Use `Get-FileHash` in PowerShell, `sha256sum` on Linux or `shasum -a 256` on macOS. Put both executables in a trusted directory on PATH. The archive includes third-party notices and a sample Codex configuration. Install other child programs such as SSH or Plink separately.

Run `termshare-serial --list` to identify your port. With the daemon running, try `termshare run --name uart --serial -- termshare-serial --port COM3`, replacing COM3 with your port. Ctrl+] then d detaches. Ctrl+X closes the monitor.

Run `termshare --version`, `termshare daemon start` and `termshare daemon status`. Start a private shell with `termshare run --name demo -- sh` or substitute `cmd.exe` on Windows. Press Ctrl+] then d to detach. Run `termshare attach demo` to reconnect. Exit the shell, then use `termshare daemon stop` when all sessions are finished.

| Symptom | Action |
|---|---|
| Old daemon or IPC mismatch | Compare the daemon and client versions in status. Finish live work and use the old executable to stop its daemon before replacing the binary. Restart MCP clients and pair fresh IDs. Stopping loses in-memory history. |
| Cannot start or connect | Run `termshare daemon serve` in the foreground for diagnostics. Check the same login and runtime directory. On Unix choose a short private absolute `TERMSHARE_RUNTIME_DIR` with mode 0700. Never copy credentials between runtimes. |
| Manager shows **STALE** or a lost reply | Check `termshare daemon status`, `termshare doctor demo` and `termshare agents --json`. Verify the actual grant and holder before repeating a change. See [manager recovery](usage.md#recover-access-from-the-cli). |
| Attached screen cannot be restored | Check `termshare info demo`. If the child is running, use `termshare attach demo`. Check for partial input before typing. |
| MCP reports `unsupported_operation` | Run `termshare doctor` to compare builds. Check daemon support for managed serial tools and extended waits. Finish live sessions before upgrading the daemon and reconnecting clients. |
| Codex sees no sessions | Run `termshare doctor demo` to check for a live bridge. A saved MCP entry alone cannot establish a connection. If the bridge appears, compare the UUID from `list_sessions` and run `termshare share demo BRIDGE_ID`. A bridge in WSL using a Windows port must launch the Windows executable. Check executable access and WSL interop. |
| Input refused or uncertain | Inspect the prompt, then run `termshare take demo`. Never replay an uncertain command. Use a short `give` only with a trusted bridge. Windows serial PTY commands support CR or no ending. Keep writes disabled on unverified adapters. |
| Port busy | Detach keeps the child running. Use `termshare serial close SESSION` for managed ports. Stop a legacy session with `termshare stop SESSION`. Check the port identity again after unplugging. |
| Terminal stuck after a killed viewer | On Unix type `stty sane`, press Ctrl+J and run `reset`. On Windows open a fresh tab. Reattach to the existing session. |

## Managed serial recovery

Run `termshare serial status board --json` with the name or UUID from
`serial start`. A running session can have a closed port. **Ctrl+X**
is sent to the device in managed mode. Use `serial close` to release it.

| Symptom | Action |
|---|---|
| `helper_unavailable` or `version_mismatch` | Install the matching `termshare-serial` beside the running daemon executable. Check execute permissions and local application restrictions. The daemon uses its sibling even if another copy is on PATH. A failed handshake creates no session. |
| `not_managed_serial` | A standalone monitor or `run --serial` child has its own lifetime. Finish that work before starting a new managed session. |
| `permission_denied`, `port_busy` or `open_failed` | Check the owner's device permissions, driver and other clients. Exit the external program. If start returned a session UUID, use `termshare serial open UUID` once the cause is fixed. |
| `disconnected`, `device_missing` or `identity_mismatch` | Verify the cable, device path and USB identity. No automatic reconnect occurs. A replacement node or missing USB serial number after unplug can prevent reuse. Verify the hardware before starting a new session. |
| `control_denied` or `control_expired` | Check the live bridge UUID, observer access and attached controller. A hardware grant lasts at most 300 seconds. A keyboard turn alone cannot operate the port. |
| `revision_conflict`, `in_progress` or a lost reply | Inspect current status before acting. A cached receipt can describe an earlier state. Wait for confirmed release before starting an independent tool. |
| `port_changed`, `port_closed` or an old lease | Check the port and prompt. After reopening, grant a fresh turn and refresh `list_sessions`. Discard buffered input. |
| `outcome_unknown` or `uncertain_write` | Stop sending. Check the device and wait for pending writes to finish before owner takeover with `termshare take board`. Never replay an uncertain write. |
| Missing boot text or a wait returns `gap` | Observe from the new `stream_start`. Bytes emitted while closed are lost. Opening and closing can change DTR/RTS and reset the board. |

See [the project](https://github.com/slyshykO/termshare) for the full guide and current test matrix.
