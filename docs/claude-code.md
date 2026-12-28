# Connect Claude Code to Termshare over MCP

This example uses a running Termshare daemon and a session named `uart`.
Run Claude Code under the same user account with `termshare` on PATH.
Check the session with `termshare info uart`. If you need to start one, see
[Connect to a serial device](../README.md#connect-to-a-serial-device).

## Register the bridge once

Run these commands in a terminal. The `user` scope makes the bridge available
across your projects. Use `--scope local` for the current project only.

```sh
claude mcp add --scope user --transport stdio termshare -- termshare mcp --label claude
claude mcp list
```

Start or restart `claude`, then type `/mcp` in Claude Code to check the connection.

## Share the session for reading

Ask Claude Code to identify its connection.

> Call Termshare's `list_sessions` tool and tell me your `bridge_id`.

An empty session list is normal before you grant access. In another terminal, run

```sh
termshare doctor uart
```

Match the ID Claude returned with the one shown by Termshare. Several connections
can use the same label. Replace `BRIDGE_ID` below with the matching UUID or a
unique prefix of at least eight hex digits.

To let Claude see the existing prompt, retained transcript and future output, run

```sh
termshare share uart BRIDGE_ID --history --screen
```

Omit both flags to share only future output. To check the grant without sending
anything to the board, ask Claude to call `list_sessions` again and, if you
included `--screen`, use `read_screen` to report the current prompt.

## Allow input temporarily

This step is optional. At a clean prompt, keep the controlling terminal attached
and grant Claude a 60-second turn from another terminal.

```sh
termshare give uart BRIDGE_ID --for 60s
```

If you want Claude to type while the session is detached, use this command instead.

```sh
termshare give uart BRIDGE_ID --for 60s --allow-detached
```

## Reclaim control or revoke access

To reclaim the keyboard and keep read access, press **Ctrl+]** then **t** in
the attached terminal or run

```sh
termshare take uart
```

To remove both read and input access, run

```sh
termshare revoke uart BRIDGE_ID
```

**After reconnecting**, Claude Code keeps the MCP registration but gets a new
bridge ID. Match the new ID and share the session again.

See [Termshare MCP tools and permissions](mcp-v1.md) and the
[Claude Code MCP guide](https://code.claude.com/docs/en/mcp) for details.
