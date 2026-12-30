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
| MCP reports `unsupported_operation` | Run `termshare doctor` to compare builds. The daemon lacks extended waits. No combined write was sent. Finish live sessions before upgrading the daemon and reconnecting clients. |
| Codex sees no sessions | Run `termshare doctor demo` to check for a live bridge. A saved MCP entry alone cannot establish a connection. If the bridge appears, compare the UUID from `list_sessions` and run `termshare share demo BRIDGE_ID`. A bridge in WSL using a Windows port must launch the Windows executable. Check executable access and WSL interop. |
| Input refused or uncertain | Inspect the prompt, then run `termshare take demo`. Never replay an uncertain command. Use a short `give` only with a trusted bridge. Windows serial commands support CR or no ending. Keep writes disabled on unverified adapters. |
| Port busy | Detach keeps the child running. Use `termshare stop SESSION` to close it. Check the port identity again after unplugging. |
| Terminal stuck after a killed viewer | On Unix type `stty sane`, press Ctrl+J and run `reset`. On Windows open a fresh tab. Reattach to the existing session. |

See [the project](https://github.com/slyshykO/termshare) for the full guide and current test matrix.
