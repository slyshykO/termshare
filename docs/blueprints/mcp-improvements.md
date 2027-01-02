# MCP improvements for board bring-up

**Released in [v0.4.0](../../CHANGELOG.md#040---2026-12-28).** The [MCP contract](../mcp-v1.md) describes all nine tools, including examples and retry rules.

In a UART session, we had to distinguish a saved Codex registration from a live bridge, capture a fast DHCP reply, and watch a Linux boot that went silent after `NET: Registered protocol family 1`. The goal is to handle those cases with fewer client calls while keeping the owner in control.

## Implementation checklist

### 1. Diagnose bridge access

- [x] Add an owner command `termshare doctor [SESSION] [--json]`. Reuse the data behind `daemon status`, `agents` and `info`. Show daemon reachability, build and protocol versions, live bridge IDs, session grants, history and screen access, input holder, remaining lease time and any uncertain write.
- [x] Give a specific next step for each state. With no bridge, suggest checking the client's MCP settings and calling `list_sessions`. With a connected bridge, show how to compare its UUID before granting access. Keep client registration checks in the setup guides because the daemon cannot see a client's saved configuration.
- [x] Test an offline daemon, no connections, two bridges with the same label, read-only access, a live lease and a reconnect with a new UUID. Diagnostics must leave all grants unchanged and omit transcripts and endpoint tokens.

### 2. Wait for alternative outcomes

- [x] Add `wait_for_any(session_id, cursor, literals, timeout_ms)`. Start with 1–8 case-sensitive literals, each 1–512 UTF-8 bytes. Keep the existing wait timeout defaults and limits. For a boot, a client could watch for `login:`, `Kernel panic`, `U-Boot ` and `TestBoard #` in one call.
- [x] Extend the [incremental matcher](../../crates/termshare-core/src/matcher.rs) to scan each transcript page once. The first completed match wins. Break ties by input order and return a zero-based `matched_index` plus the usual `status`, `next` and `incomplete`. On timeout, resume from the earliest possible partial match. Never join matches across evicted output.
- [x] Test overlapping literals, ties, split UTF-8 and page boundaries, prompts without newlines, timeout and resume, gaps, EOF and independent readers. Check single-literal behavior against `wait_for`.

### 3. Detect quiet output

- [x] Add `wait_for_idle(session_id, cursor, idle_ms, timeout_ms)`. Measure silence from registration or the most recent new visible transcript bytes, whichever is later. Use monotonic time. Ignore resize, grant notifications and lease countdowns. Return `idle`, `timeout`, `gap` or `eof`, with a resumable cursor and the capture flag.
- [x] Reuse the [session observation loop](../../crates/termshare/src/daemon/session/observation.rs). Wake at the earlier of the idle and overall deadlines. Report idle only while caught up. A quiet UART alone cannot establish a kernel hang or successful boot.
- [x] Test an initially quiet session, intermittent bursts, continuous output until timeout, simultaneous deadlines, disconnect and revocation using controlled time. Verify that old activity before a grant cannot be inferred from the timer.

### 4. Send once and collect the response

- [x] Add `send_and_wait` for one leased text action with an explicit ending and either a literal set or an idle interval. Validate all arguments and reserve wait capacity before dispatch. Make one daemon request bound to the original grant. Reuse the [existing writer](../../crates/termshare/src/daemon/session/input.rs), sequence checks and platform restrictions.
- [x] Start observation at the receipt's `before` offset so a fast response is visible. Return the receipt separately from the wait result, plus a bounded first page of output with its own continuation cursor. A wait timeout after a successful write must preserve the receipt. Resume observation without resending the command.
- [x] Preserve the existing duplicate-write rules. A valid retry may repeat observation from the original receipt. It must never send the same action twice. After dispatch, lease expiry or human takeover permits continued observation only while the original read grant remains valid. Revocation or replacement must suppress queued output.
- [x] Test an immediate reply, echoed input, output larger than one page, a lost response, concurrent duplicates, partial writes, cancellation before and after dispatch, and a lease shorter than the wait. Verify the simulated board counts exactly one command.

## Release checks

- [x] Keep the original six tool schemas and behaviors compatible. Update [IPC](../ipc-v1.md), [MCP](../mcp-v1.md), tool annotations, error mapping and [catalog tests](../../crates/termshare/tests/mcp.rs). Detect unsupported daemon operations before sending a combined write. Never fall back to a second write.
- [x] Count each new wait, including a combined call, against the existing four waits and 16 calls per bridge. Test the 30-second wait plus write budget against the bridge's 40-second timeout. Recheck permissions before delivering results.
- [x] Run a hardware-free PTY scenario with two bridges. Simulate a DHCP response, successful and failed transfers, a split prompt, then a boot that reaches login, reports a panic, restarts or falls silent. Verify that no timeout triggers keystrokes or another boot.
- [x] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo xtask test` and `cargo xtask check-release`. Record optional physical board tests separately in [release checks](../release-checks.md).

## Follow-up work

### Timestamped output (unreleased)

- [x] Add opt-in [timestamped pages](../mcp-v1.md#timestamped-output) to `read_output` and `send_and_wait` with a separate agent capability. Preserve plain requests and reject unsupported timed writes before dispatch.
- [x] Bound publication times to 16,384 entries per session and 128 per page. Clip them to the grant-checked UTF-8 range. Continue at the existing byte cursor.
- [x] Cover timing eviction, transcript eviction, privacy floors, dense pages, both bridge protocols and duplicate writes.

## Later work

| Candidate | Decision before implementation |
|---|---|
| Single-action input grant | Define how one accepted action consumes the grant while preserving duplicate receipts. One action can contain multiple shell commands. |
| Serial reconnect | Require owner confirmation of device identity, a fresh session and fresh grants. Never replay buffered input after reconnect. |
