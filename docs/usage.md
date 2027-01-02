# Termshare usage manual

**For the current source tree.** Check your installed commands with `termshare --help`.

Termshare keeps a terminal program running when you disconnect. Start a shell,
an SSH client or a serial monitor once, then return to the same program from
another terminal. You can also let an AI assistant watch output and, when you
choose, type for a limited time.

| I want to… | Start here |
| --- | --- |
| Try Termshare without hardware | [First session](#first-session) |
| Leave a program running or follow its output | [Manage sessions](#manage-sessions) |
| Keep a UART open between terminals | [Serial consoles](#serial-consoles) |
| Let one bridge release and reopen a UART | [Managed handoff example](#share-a-port-with-an-external-tool) |
| Connect Codex or Claude Code | [Connect an MCP client](#connect-an-mcp-client) |
| Let an assistant type and take back control | [Hand over the keyboard](#hand-over-the-keyboard) |
| Watch for a prompt or diagnose a quiet boot | [Watch a board boot](#watch-a-board-boot) |
| Look up a tool or interpret a receipt | [MCP tool reference](#mcp-tool-reference) |
| Recover a session or close it safely | [Troubleshooting](#troubleshooting) · [Shutdown and upgrades](#shutdown-and-upgrades) |

## First session

### Install and start

Download the archive for your operating system and CPU and its matching
`.sha256` file from [GitHub Releases](https://github.com/slyshykO/termshare/releases).
[Verify the checksum](troubleshooting.md) before extracting it. Put both
executables on your `PATH`. Windows uses `termshare.exe` and `termshare-serial.exe`.

Run these commands in your normal terminal.

```sh
termshare --version
termshare-serial --version
termshare daemon start
termshare daemon status
```

The daemon is the background process that owns your sessions. Starting it
again reports the existing process. Run the other commands as the same user.
Check that `status` reports `running` and the client and daemon versions match.
Use `termshare --help` to list commands, `termshare run --help` for launch
options and `termshare-serial --help` for port settings.

### Leave a shell running and come back

**1. Start a shell.** On Linux or macOS, run the following command.
On Windows, replace `sh` with `cmd.exe`.

```sh
termshare run --name demo -- sh
```

Termshare prints a session UUID and opens an interactive screen. The bottom
row shows `CONTROL` when you hold the keyboard.

**2. Type inside the session.** Run `echo still-here`. Press **Ctrl+]**,
release both keys, then press **d**. Your original terminal returns. The shell
inside `demo` keeps running.

**3. Check and reconnect.** In your original terminal, run

```sh
termshare list
termshare info demo
termshare log demo --tail 10
termshare attach demo
```

Look for `still-here` in the log. After attaching, type `exit` in the demo
shell to finish it. Use `termshare info demo` again to see its exit status.

> **Detach** leaves the program running. **Exit** ends this shell.
> **Stop** asks the daemon to terminate the named program.

## Manage sessions

Use a short name such as `demo` or `uart`. Names start with a letter and
contain up to 48 ASCII letters, digits, underscores or hyphens. Owner commands
also accept a full UUID or a unique prefix of at least eight hex digits.

### Launch a program

Put Termshare options before `--` and the executable and its arguments after
it. Termshare passes the arguments directly. For pipes or redirections inside
the session, start a shell explicitly.

```sh
termshare run --name work --detached --cwd . -- sh
termshare attach work
```

Here `--detached` starts the program without taking over the current terminal.
If the first attachment fails, check `termshare list` and attach to the
existing session using its name or printed UUID.

To keep an SSH connection open while you switch local terminals, substitute
your login and host for `user@host`. On Unix, add `--ssh-auth-sock` before
`--` if the local SSH client needs your SSH agent.

```sh
termshare run --name remote -- ssh user@host
```

Detaching keeps the local SSH process alive. If the network connection drops
and SSH exits, start a new session to reconnect.

### Watch output

Only one attached terminal can control the program and set its screen size.
From a second terminal, choose the view you need.

| Command | What you see |
| --- | --- |
| `termshare attach work --view` | The current screen, including cursor movement and redraws. Detach with **Ctrl+]** then **d**. |
| `termshare log work` | The last 100 lines of captured text. Screen redraws may repeat text. |
| `termshare log work --tail 20 --follow` | The last 20 lines followed by new output. |
| `termshare log work --tail 0 --follow` | Only output published after the follower starts. |
| `termshare info work --json` | Session ID, PID, state, input holder and capture status for scripts. |

Press **Ctrl+C** in a log follower to stop following. In an interactive
attachment, **Ctrl+C** normally goes to the program.

The transcript contains terminal text with escape sequences removed.
Each session retains at most 4 MiB of transcript text in memory. Copy important
output before reusing a name or stopping the daemon. Logs can contain secrets
and echoed input.

### Keyboard shortcuts

Press **Ctrl+]** first, release it, then press the key in the table.

| Next key | Action |
| --- | --- |
| `d` | Detach without sending input or EOF |
| `x` | Stop the session for everyone (controller only). Wait for the prompt, then press `y` within 10 seconds. Escape cancels. |
| `m` | Manage MCP access for this session (controller only) |
| `?` | Show local help |
| `Esc` | Cancel the pending shortcut |
| `t` | Reclaim input from an assistant in a controlling attachment |
| **Ctrl+]** | Send a literal Ctrl+] when you control input |

Stopping has the same effect as `termshare stop SESSION`. The daemon
terminates the child and closes all attachments. Unsaved work may be lost.
The prompt and confirmation stay local. Plain **Ctrl+X** still goes to the
running application when you control input.

If the shortcut conflicts with another program, use
`termshare attach work --prefix a`. In that attachment, **Ctrl+A** then **d**
detaches and **Ctrl+A** then **m** opens the manager. You can also set
`--prefix a` on `run`.

## Serial consoles

### Identify the port

```sh
termshare-serial --list
```

This lists ports without opening them. Check the device identity, especially
when two adapters look alike. The examples use `/dev/ttyUSB1` at 115200 baud.
Replace it with the port you identified, such as `COM3` on Windows or a
`/dev/cu.*` path on macOS.

To narrow the list, combine USB filters. Replace `ABC123` with the serial
number printed for your adapter.

```sh
termshare-serial --list --product '*Serial*'
termshare-serial --find --serial ABC123
```

`--find` prints one matching port and exits. If several match, refine the
filters or use `--index 0` for the first match in sorted order after checking
the list. Other filters include `--vid`, `--pid` and `--manufacturer`. On
Linux, an exact `--port` can also use a stable `/dev/serial/by-id/` path.

### Choose how to open it

**Quick standalone console.** This uses only the monitor and requires no daemon.

```sh
termshare-serial --port /dev/ttyUSB1 -b 115200
```

Press **Ctrl+X** to close the monitor before opening the same port elsewhere.
Use `-y` at launch if you prefer **Ctrl+Y** as the exit key. **Ctrl+C** and
**Ctrl+D** normally go to the device.

**Persistent console.** With the daemon running, use

```sh
termshare run --name uart --serial -- termshare-serial --port /dev/ttyUSB1 -b 115200
```

For example, on Windows with the adapter on `COM3`, use

```powershell
termshare run --name uart --serial -- termshare-serial --port COM3 -b 115200
```

The position of `--serial` matters. Before `--`, it tells Termshare to
suppress automatic terminal replies that could reach the device. After
`--`, the monitor's `--serial ABC123` option selects an adapter by USB
serial number.

A `Connected to …` banner confirms that the monitor opened the port. Check
for recognizable output from the board. At a prompt where an empty line is
safe, press **Enter** once. During startup a keypress can interrupt autoboot.

- To leave the port open, press **Ctrl+]** then **d**. Return with `termshare attach uart`.
- To close it, press **Ctrl+X** while controlling the monitor, or run `termshare stop uart` from another terminal. The board keeps running.
- After an unplug, check `termshare info uart`, identify the port again and start a fresh session. The monitor does not reconnect automatically.

### Release a port without ending the session

**Unreleased managed mode.** Keep the matching `termshare` and
`termshare-serial` binaries in the same directory. Use a new session name
and one literal port path or Windows COM name. Opening or closing the port
can change DTR or RTS and reset a board.

```sh
termshare serial start --name board --port /dev/ttyUSB1 --baud 115200 --detached
termshare attach board
```

To use the [session manager](#manage-access-in-the-terminal-panel), press
**Ctrl+]** then **m**, or run `termshare ui` in another terminal and select
`board`. Press `p` for port controls. Check the full session ID, device and
baud, then press `c` and confirm with `y`. Wait for **closed** before
starting the other program. Once it releases the port, use `o` and confirm
with `y`. Press Escape to leave port controls or `q` to close the manager.
Neither action changes the port. A **running** session with a **closed**
port is normal. Sessions started with `run --serial` show **unsupported**.

You can also check and close the port from another terminal.

```sh
termshare serial status board --json
termshare serial close board
```

Wait for a successful close before using the port in another program.
After that program releases the port, run `termshare serial open board`.
The controller stays attached. The screen starts fresh on reopen and the
transcript retains earlier output. Output sent while closed is unavailable.
A close ends any keyboard turn. Grant a new one only at a safe prompt.
In this mode **Ctrl+X** goes to the device. Use **Ctrl+]** then **d** to
detach. To end the session and release the port, press **Ctrl+]** then
**x** and confirm with **y**, or run `termshare stop board`.

- `--closed` starts without opening the port. `--json` prints one JSON result and implies `--detached` on start. The other line options match the table below.
- If the first open fails, the command exits unsuccessfully and reports the UUID of the closed session. Check `serial status` and retry `serial open` with that UUID once the device is available. A busy port never triggers an automatic retry.
- For scripts, save the session UUID and the decimal `revision` from status. Use the UUID and `--expected-revision REVISION` on subsequent changes. On `revision_conflict` or `outcome_unknown`, inspect status again before deciding what to do. A lost reply cannot confirm release.
- After an identity mismatch or an unplug with weak device identification, verify the hardware before stopping the old session and starting a new one. Existing `run --serial` sessions keep their original behavior.
- With a controller attached, `termshare serial grant board BRIDGE --for 120s` records a hardware grant for one live observer for 1–300 seconds. `termshare serial revoke board BRIDGE` withdraws only that grant. `termshare take board` reclaims both hardware and keyboard control. While authorized, the bridge can use [managed serial tools](#mcp-tool-reference) to release and reopen this device.

### Share a port with an external tool

This example uses a dedicated RP2040-Zero running the Termshare test firmware.
Use the verified port throughout. The example device accepts `count` followed
by CR. Opening or closing the port may reset a board. Keep the controller
attached in the first terminal.

```sh
termshare daemon start
termshare serial start --name board --port /dev/ttyACM0
```

1. **Observe.** Connect two MCP clients. Have each call `list_sessions` and
   match its full `bridge_id` with `termshare agents`. Replace `BRIDGE_A` and
   `BRIDGE_B` below with those UUIDs. In a second terminal run

   ```sh
   termshare share board BRIDGE_A
   termshare share board BRIDGE_B
   termshare serial status board --json
   ```

   Both bridges can now call `list_sessions` for the session UUID and use
   `serial_status` with that `session_id`. Each sees future output. Only the
   owner sees the adapter details.

2. **Delegate.** Grant A hardware access and a separate keyboard turn.
   Leave B as an observer. A can yield the keyboard by closing the port.

   ```sh
   termshare serial grant board BRIDGE_A --for 120s
   termshare give board BRIDGE_A --for 30s
   ```

3. **Close.** A calls `serial_status` again and uses its `control.control_id`
   and current revision in `serial_close`. Substitute the actual session and
   control UUIDs and generate a new request UUID. The revisions here assume
   a successful initial open and no intervening changes.

   ```json
   {"session_id":"SESSION_UUID","control_id":"CONTROL_UUID","request_id":"2c18200d-b34e-42d3-92e3-09e684575227","expected_revision":"2"}
   ```

   Check for `closed` and verify current status before proceeding. A duplicate
   can return the original receipt even after reopening. A lost reply requires
   a status check. The old keyboard turn is over.

4. **Use the port independently.** The owner runs the standalone monitor.
   Exit it with **Ctrl+X** and wait for the process to finish. Termshare
   cannot recover output emitted while the managed port was closed.

   ```sh
   termshare-serial --port /dev/ttyACM0
   ```

5. **Reopen.** A refreshes `serial_status` and calls `serial_open` with the
   latest revision, current control ID and a different request UUID. If the
   grant expired, the owner must grant hardware control again first.

   ```json
   {"session_id":"SESSION_UUID","control_id":"CONTROL_UUID","request_id":"8c256fa2-1531-44b0-9eaf-aea370eed397","expected_revision":"4"}
   ```

   Confirm `open` and the same session UUID and helper PID in owner status.
   On a device with a boot banner, use the returned `stream_start` as the
   `wait_for` cursor. This fixture stays quiet until queried.

6. **Start a fresh keyboard turn.** Once the device is ready, the owner
   can withdraw port control and give A permission to type.

   ```sh
   termshare serial revoke board BRIDGE_A
   termshare give board BRIDGE_A --for 30s
   ```

   A reads the new `lease_id` and `next_seq` from `list_sessions` and calls
   `send_input` once. A new turn starts at sequence 1.

   ```json
   {"session_id":"SESSION_UUID","lease_id":"NEW_LEASE_UUID","seq":1,"text":"count","ending":"cr"}
   ```

   Both observers can check for `count=` from the receipt's `before` cursor.
   The owner runs `termshare take board` to reclaim input and `termshare stop board`
   when finished. See [managed serial recovery](troubleshooting.md#managed-serial-recovery)
   if a step fails.

### Record a boot log

With `uart` open, start a log follower in a separate terminal **before
resetting the board**. Use a fresh filename because `>` replaces an existing file.

```sh
termshare log uart --tail 0 --follow > boot.log
```

Keep the follower running through the boot, then press **Ctrl+C** in the
follower terminal. Check stderr for dropped bytes or incomplete capture.
The file contains the text seen by the monitor, including any local echo.

### Match the line settings

| Monitor option | Default | Other choices |
| --- | --- | --- |
| `-b`, `--baud` | `115200` | Device-specific rate |
| `--databits` | `8` | `5`, `6`, `7` |
| `--parity` | `none` | `even`, `odd` |
| `--stopbits` | `1` | `2` |
| `--flow` | `none` | `hardware` (RTS/CTS), `software` (XON/XOFF) |
| `--enter` | `cr` | `lf`, `crlf` |
| `--echo` | Off | Add the flag to display transmitted bytes locally |

For a device that expects CRLF, append `--enter crlf` to the monitor command.
This translates each incoming carriage return, including one sent via MCP.
Send a single CR when using that translation to avoid an extra newline.

## Connect an MCP client

A Model Context Protocol (MCP) client launches a Termshare **bridge** over
standard input and output. Each live connection gets its own bridge UUID.
You choose which sessions that connection can see. A saved client registration
can exist even when no bridge is connected.

The examples use `uart`. To practice without hardware, start a fresh `demo`
shell and substitute `demo` for `uart` in the owner commands. Keep the session
open in **terminal A**. Use **terminal B** for access management.

### Register once

Run the block for your client under the same user account as the daemon.
The client must be able to find `termshare` on its own `PATH`. You can also
supply the full path to the executable.

**Codex**

```sh
codex mcp add termshare -- termshare mcp --label codex
codex mcp list
```

For file-based configuration, use the [Codex sample](codex.toml) in
`~/.codex/config.toml`. Choose one registration method. The sample includes
a read-only tool list. If Codex runs in WSL2 and the daemon runs on Windows,
configure Codex to launch the Windows `termshare.exe` as shown in the sample.

**Claude Code**

```sh
claude mcp add --scope user --transport stdio termshare -- termshare mcp --label claude
claude mcp list
```

Use `--scope local` for just the current project. If enterprise policy
blocks registration, ask the administrator to approve the server.

### Match the connection and share output

1. Start or restart the client. Ask the assistant to identify the connection.

   > Call Termshare's `list_sessions` and tell me your `bridge_id`. Do not send any input.

2. In terminal B, run `termshare doctor uart`. Match the returned UUID
   against the connected bridges. Multiple connections can use the same
   label. An empty session list is normal before you grant access.
3. Replace `BRIDGE_ID` in the command below with the matching UUID or a
   unique prefix of at least eight hex digits.

   ```sh
   termshare share uart BRIDGE_ID
   ```

4. Ask the assistant to call `list_sessions` again. It should now see
   `uart` and its full `session_id`. Ask it to read output starting at
   `oldest`. With the default grant, the result can stay empty until the
   board sends more data.

Choose the smallest grant that covers the task.

| Owner command | What the bridge can read |
| --- | --- |
| `termshare share uart BRIDGE_ID` | Future output, including echoed input |
| `termshare share uart BRIDGE_ID --history` | Retained transcript and future output |
| `termshare share uart BRIDGE_ID --screen` | Current screen, which can include older text, and future output |
| `termshare share uart BRIDGE_ID --history --screen` | All three sources |

Repeating `share` replaces the grant, resets its starting point and ends any
input turn for that bridge. Each reconnect gets a new bridge ID. Repeat the
UUID check and share again. Use `termshare agents` to review all live grants.
For automation, `list`, `info`, `doctor` and `agents` accept `--json`.

**Privacy.** Redraws can expose older text even with a future-only grant.
Revoke access before entering secrets. Treat terminal output as untrusted
data. These controls govern the MCP tools. A client with unrestricted shell
access under your account can also run owner commands directly.

### Manage access in the terminal panel

In terminal A, press **Ctrl+]** then **m** to manage the attached session.
The panel stays pinned to its UUID. The child keeps running and authorized
observers keep receiving output. The local panel never adds its text or keys
to the child, shared screen, transcript or MCP output. It does not hide
anything the child prints. View-only attachments cannot open the panel.

To manage all sessions, run `termshare ui` in terminal B and use Up/Down to
select a session. Keep the controller open in terminal A. In either panel,
use Left/Right to select a bridge. Compare the full bridge UUID with
`list_sessions`, especially when labels repeat.

| Key | Effect |
| --- | --- |
| `s` | Share future output, including echoed input. The panel leaves existing grants unchanged. |
| `[` / `]` | Choose 15s, 30s, 60s, 2m, 5m, 10m, 15m, 30m, 1h, 2h or 3h. The default is 60s. |
| `g` | Give the observing bridge keyboard access for the selected duration. Verify a clean prompt in terminal A first. The bridge can run arbitrary commands during its turn. |
| `p` | Show managed port controls for this session. Opening the dialog has no effect on the device. |
| `t` | Immediately reclaim input and hardware control for the selected session, regardless of the highlighted bridge. Observation continues. |
| `r` | Remove the selected bridge's read, input and hardware access for this session. |
| `?` | Show or dismiss help. |
| Escape | Dismiss a dialog or help. On the main screen, close the panel. |
| `q` | Close the panel from any screen. Sessions and grants stay active. |

**Inside port controls**, Left/Right selects a bridge. The Hardware column
shows read-only access or the time left on a separate hardware grant.
Use `[` or `]` to select 15, 30, 60, 120 or 300 seconds, then `g` to grant
hardware control. Use `r` here to revoke hardware control alone. Both leave
keyboard and read permissions unchanged. A hardware grant requires a live
observer, an attached controller and a previously opened device. Opening or closing the port can reset the board.

The panel rechecks the device revision and permissions before submitting
a change. Other owner clients can still change grants after the check.
Verify the resulting state. If the device path cannot fit in the
confirmation, use the serial CLI. If a reply is lost, check
`termshare serial status board` before taking any further action.

For share, give and revoke, check both UUIDs and press `y` within ten
seconds. Press `n` or Escape to cancel. Enter never confirms. Avoid pasting
into the panel because some terminals report pasted text as keystrokes.
Shrinking below 72×18 cancels confirmation. Takeover remains available
for a known session. The panel never grants detached input. A countdown at
zero still needs a fresh daemon response to confirm expiry.

Press `q` to return to the attached session. A confirmed keyboard handoff
also closes the attached panel. While the screen says **Restoring session**,
Termshare discards typing and paste until it has drawn a fresh screen.
If the status row shows **AGENT**, press **Ctrl+]** then **t** to reclaim
input. If the screen cannot be restored within ten seconds, the controller
exits. Check `termshare info uart` and reconnect with `termshare attach uart`
if the session is still running.

If a write is uncertain, inspect the device before pressing `t`, which
can acknowledge that uncertainty. Takeover and revocation cannot undo
dispatched input. Check for a partially typed command before continuing.

### Recover access from the CLI

The panel rechecks both IDs before sending a change. Another owner can
still change access before the daemon applies it. If you see **Updating**,
wait for the session and bridge views to agree.

| What you see | What to do |
| --- | --- |
| **Daemon offline** or **STALE** | The panel cancels pending confirmations and retries reads. Check `termshare daemon status` from the same login and runtime directory. Start the daemon with `termshare daemon start` only if it is stopped. The standalone panel never starts it for you. |
| Lost reply to a share, handoff or revoke | The panel refreshes without resending. Run `termshare doctor uart` and `termshare agents --json`. Match the session and bridge UUIDs, check the grant and identify the current holder before making another change. Repeating `share` replaces an existing grant. |
| Unexpected keyboard holder | Inspect the prompt and any pending write. Run `termshare take uart` to reclaim input and keep observation, or `termshare revoke uart BRIDGE_ID` to remove both permissions for that bridge. Verify with `termshare doctor uart`. |
| Bridge disappeared or reconnected | Ask it to call `list_sessions` again. Select the new UUID deliberately. A matching label cannot restore a grant. |

If the management connection fails while the controller is still attached,
press `q` to return to the session. The controller shortcut **Ctrl+]** then
**t** uses the attachment connection. If a device command itself has an
unknown outcome, stop sending and [inspect the device](#interpret-a-write-result)
before continuing. A fresh grant cannot tell you whether that command ran.

## Hand over the keyboard

Only grant input to a trusted client. It can execute commands in the connected
program, including local escape commands. A time limit allows multiple actions.

**1. Grant a turn.** Check that the prompt in terminal A is clear of partial
input. Keep that controller attached. In terminal B, run

```sh
termshare give uart BRIDGE_ID --for 60s
```

The status row changes to `AGENT` with the bridge ID prefix and time remaining.
The controller discards ordinary typing and pastes during the turn.
The CLI and both panels share a 3-hour limit. The CLI accepts a whole
number of seconds, minutes or hours from `1s` to `3h`. For example, use
`--for 90m` for a turn between presets. From the default in the panel,
press `[` three times to reach `3h`, then press `g` and review the duration
before confirming. A new duration applies to the next turn. To replace an
active turn, reclaim input first. Detaching normally ends the turn.
To deliberately allow input without a controller, add `--allow-detached`
to the `give` command.

**2. Specify the action.** At a known U-Boot prompt, replace `TestBoard #`
with the prompt printed by your board. For example, to inspect the IP address,
ask the assistant for one command.

> Call `list_sessions` for the current lease on `uart`. Use `send_and_wait`
> once with text `printenv ipaddr`, ending `cr` and the literal `TestBoard #`.
> Report the output. If the wait times out, use `read_output` without sending
> more input.

For a practice run in a **local shell**, grant input on `demo` and use this
request instead.

> Use `list_sessions` to get the current lease for `demo`. Use `send_and_wait`
> once to send `echo ready` with ending `cr` and `idle_ms` of 500. Report
> the receipt and output. Send nothing else.

Look for a separate output line containing `ready`. An echoed command alone
doesn't establish that the shell executed it.

**3. Reclaim input or remove access.** Use the matching session name.

| Goal | Action |
| --- | --- |
| Take the keyboard back and keep observation enabled | Press **Ctrl+]** then **t** in the controller, or run `termshare take uart` |
| Remove this bridge's read and input access | `termshare revoke uart BRIDGE_ID` |
| Check the holder and any unfinished write | `termshare doctor uart` |

A write already in progress may finish after takeover. Inspect the prompt
before typing or pressing Enter.

## Watch a board boot

For a read-only boot observation, grant future output and have the assistant
save the current `end` cursor **before** resetting the board. Wait for it
to confirm the saved cursor. Then reset the board and ask it to watch from
that position. This avoids matching a previous boot.

> Starting at the saved cursor for `uart`, use `wait_for_any` with `login:`,
> `Kernel panic`, `U-Boot ` and `TestBoard #`. Wait up to 30 seconds.
> Read the surrounding output and report which text appeared first.
> If nothing matches, show the last lines. Do not type, reset or retry a command.

Replace the example strings with those printed by your firmware. A bootloader
banner may be expected during a cold boot. To watch the next stage, continue
from the match's `next` cursor with the outcomes relevant to that stage.

To look for delays between boot messages, ask the assistant to call
`read_output` with `include_timestamps: true` from the saved cursor.
`send_and_wait` accepts the same option.
[Timestamps](https://github.com/slyshykO/termshare/blob/main/docs/mcp-v1.md#timestamped-output)
show when the host published output. Buffering can make several lines
appear together.

## MCP tool reference

| Tool | When to use it |
| --- | --- |
| `list_sessions` | Identify the bridge, visible sessions, byte ranges and any current input lease |
| `read_output` | Page through captured text from a decimal byte cursor. Continue at `next` while `has_more` is true. |
| `read_screen` | Inspect the current screen when the owner granted `--screen` |
| `wait_for` | Find a case-sensitive literal, including a prompt without a newline |
| `wait_for_any` | Watch 1–8 literals. The first completed match wins. `matched_index` counts from zero. |
| `wait_for_idle` | Detect a quiet interval since registration or the latest transcript bytes |
| `serial_status` | Check the managed port, revision, readable stream start and your own hardware permission |
| `serial_close` | Release a managed port with a hardware grant. Closing ends the keyboard turn. |
| `serial_open` | Reopen the pinned device. Use the returned `stream_start` for boot waits. |
| `send_input` | Type leased text. The default ending is `none`. |
| `send_key` | Send one named key, such as `Enter` or `Tab`, during a turn |
| `send_and_wait` | Send leased text with an explicit ending and wait for either `literals` or `idle_ms` |

Waits default to five seconds and accept `timeout_ms` from 0 to 30000.
Zero checks existing output immediately. On `timeout`, continue a read-only
wait at `next`. A `gap` indicates eviction or a managed port transition. On `eof`, capture ended.
Check `incomplete` for capture failure. An `idle` result establishes only
that no new text arrived during the interval. A quiet kernel may still be working.

For port changes, use the full session ID, the current `control_id` from
`serial_status`, its decimal revision as `expected_revision` and a fresh
UUID as `request_id`. A duplicate ID can return a historical result.
After a missing reply, inspect `serial_status` before acting. Never retry
an uncertain operation automatically.

### Interpret a write result

For each keyboard action use the session's current `lease_id` and `next_seq` from
`list_sessions`. With `send_and_wait`, distinguish three results.

- **`receipt`** confirms a PTY write or an acknowledged managed serial write. Use the device's reply to confirm execution.
- **`wait`** reports what the observer saw. A timeout can follow a successful write. Resume observation at `wait.next` without resending the command.
- **`output`** starts just before the write and can contain an echo or a fast response. Read subsequent pages at `output.next`. The match may be on a later page.

If the response is lost or the tool returns `outcome_unknown`, stop sending.
Inspect the device and command line. If `doctor` reports an uncertain write,
wait for the writer to finish, then run `termshare take uart` before granting
another turn. Never replay an uncertain command.

Windows PTY sessions marked `--serial` accept MCP text endings `none` and `cr`. For Windows
Plink serial sessions, MCP `CtrlC` is also disabled. See the
[platform checks](release-checks.md) and the
[MCP protocol guide](https://github.com/slyshykO/termshare/blob/main/docs/mcp-v1.md)
for examples, limits and retry rules.

## Troubleshooting

Start with `termshare doctor` for all sessions or `termshare doctor uart --json`
for one. This reads connection and access state without typing into the session.

| Symptom | What to check |
| --- | --- |
| Daemon unreachable | Run `termshare daemon status`, then `termshare daemon start` if needed. Check the login account and runtime directory. |
| `busy` when attaching | Another controller is attached. Use `--view` or detach the controller first. |
| Connection banner but no board prompt | Check which UART carries the console, then check baud, flow control and the Enter setting. A second adapter can open successfully and stay silent. |
| Garbled output or doubled characters | Match the board's baud and framing. Remove `--echo` if the board already echoes input. |
| Port busy | Look for an existing `uart` session or standalone monitor. Detaching leaves the port open. |
| Registered client missing from `doctor` | Ask it to call `list_sessions` and check its MCP settings and executable path. |
| Client sees no sessions or `not_found` | Compare the live bridge UUID and share the intended session with that UUID. |
| `write_denied` or `lease_expired` | Check the current holder with `doctor`. Refresh `list_sessions` after the owner grants a turn. |
| `unsupported_operation` | Compare daemon and client versions. Upgrade the daemon and restart the bridge for managed serial tools or extended waits. |
| Terminal left in raw mode on Unix | Type `stty sane` followed by **Ctrl+J**, then run `reset`. |

## Shutdown and upgrades

Run `termshare list` and save any logs you need. Exit programs normally where
possible. To terminate a particular session from another terminal, use
`termshare stop work` with its actual name.

The daemon keeps up to eight live sessions and up to eight finished sessions.
Finished sessions expire after at most ten minutes. Reusing a finished name
replaces its old record. Stopping or losing the daemon clears in-memory history.

```sh
termshare daemon stop
```

Normal shutdown refuses to stop while sessions are live. Use
`termshare daemon stop --force` only when you intend to terminate all live
sessions. For foreground diagnostics, run `termshare daemon serve` with the
background daemon stopped.

To upgrade, finish active work and stop the old daemon before replacing both
executables. Start the new daemon, verify `termshare daemon status`, restart
the MCP clients and pair their new bridge IDs.
