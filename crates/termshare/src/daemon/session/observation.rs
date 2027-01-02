//! Grant checks share the same lock as publication of transcript and grid updates.
use super::Handle;
use crate::{
    ipc::wire::{Agent, GrantInfo},
    mcp::types::{Lease, Observation, Page, ReadArgs, Screen, SendAndWaitArgs, Session, TextArgs},
};
use std::{sync::Arc, time::Duration};

use termshare_core::{
    Error,
    ids::BridgeId,
    matcher::{Wait, WaitPoll, WaitStatus},
    policy::{Grant, Receipt, ShareOptions},
};

impl Handle {
    pub fn share(&self, bridge: BridgeId, options: ShareOptions) -> Result<(), Error> {
        self.state.lock().unwrap().core.share(bridge, options)?;
        self.publish();
        Ok(())
    }

    pub fn revoke(&self, bridge: BridgeId) {
        let mut data = self.state.lock().unwrap();
        if data.core.grant(bridge).is_ok() {
            data.core.revoke(bridge);
            self.publish();
        }
    }

    pub fn grant(&self, bridge: BridgeId) -> Result<Grant, Error> {
        self.state.lock().unwrap().core.grant(bridge)
    }

    pub fn grant_info(&self, bridge: BridgeId) -> Option<GrantInfo> {
        let data = self.current();
        let grant = data.core.grant(bridge).ok()?;
        Some(GrantInfo {
            session_id: self.id.clone(),
            name: self.name.clone(),
            history: grant.history_allowed(),
            remaining_ms: data
                .core
                .lease_for(grant)
                .ok()?
                .map(|lease| data.core.remaining(lease).as_millis() as u64),
            screen: grant.screen_allowed(),
        })
    }

    pub fn visible(&self, bridge: BridgeId) -> Option<Session> {
        let data = self.current();
        let grant = data.core.grant(bridge).ok()?;
        let range = data.core.visible_range(grant).ok()?;
        let info = self.describe(&data);
        Some(Session {
            session_id: info.session_id,
            name: info.name,
            state: info.state,
            oldest: range.start.to_string(),
            end: range.end.to_string(),
            screen_allowed: grant.screen_allowed(),
            incomplete: info.incomplete,
            exit_code: info.exit_code,
            lease: data.core.lease_for(grant).ok()?.map(|lease| Lease {
                lease_id: lease.id.0.to_string(),
                next_seq: lease.next_seq,
                remaining_ms: data.core.remaining(lease).as_millis() as u64,
            }),
        })
    }

    pub fn read(&self, grant: Grant, args: ReadArgs) -> Result<Page, Error> {
        let cursor = args.cursor.parse()?;
        let data = self.state.lock().unwrap();
        let mut page = data.core.read_for(grant, cursor, args.max_bytes)?;
        let timestamps = args
            .include_timestamps
            .then(|| data.timestamps.for_page(&mut page));
        drop(data);
        Ok(Page {
            text: page.text,
            start: page.start.to_string(),
            next: page.next.to_string(),
            end: page.end.to_string(),
            dropped: page.dropped.to_string(),
            has_more: page.has_more,
            eof: page.eof,
            incomplete: page.incomplete,
            timestamps,
        })
    }

    pub fn screen(&self, grant: Grant) -> Result<Screen, Error> {
        let (grid, revision, end) = {
            let data = self.state.lock().unwrap();
            data.core.authorize_screen(grant)?;
            (
                data.grid.screen().clone(),
                self.revision.borrow().to_string(),
                data.core.transcript().end().to_string(),
            )
        };
        let (rows, cols) = grid.size();
        let (cursor_row, cursor_col) = grid.cursor_position();
        let (text, truncated) = screen_text(grid.rows(0, cols.get()));
        Ok(Screen {
            revision,
            end,
            rows: rows.get(),
            cols: cols.get(),
            cursor_row,
            cursor_col,
            alternate: grid.alternate_screen(),
            text,
            truncated,
        })
    }

    pub async fn send_and_wait(
        self: &Arc<Self>,
        grant: Grant,
        args: SendAndWaitArgs,
    ) -> Result<(Receipt, Observation), Error> {
        // Validation and admission precede this single dispatch. Reuse the
        // text writer so retries share the same receipt across both tools.
        let input = Agent::SendInput(TextArgs {
            session_id: args.session_id,
            lease_id: args.lease_id,
            seq: args.seq,
            text: args.text,
            ending: args.ending,
        });
        let receipt = self.write(grant, input).await?;
        let timeout = Duration::from_millis(args.timeout_ms);
        let wait = self
            .observe(|core| {
                match (args.literals, args.idle_ms) {
                    (Some(literals), None) => {
                        core.wait_for_any(grant, receipt.before, &literals, timeout)
                    }
                    (None, Some(ms)) => core.wait_for_idle(
                        grant,
                        receipt.before,
                        Duration::from_millis(ms),
                        timeout,
                    ),
                    _ => unreachable!("validated wait condition"),
                }
                .map(|wait| wait.in_stream(receipt.stream))
            })
            .await?;
        Ok((receipt, wait))
    }

    pub async fn observe(
        &self,
        register: impl FnOnce(&termshare_core::Session) -> Result<Wait, Error>,
    ) -> Result<Observation, Error> {
        let mut changes = self.revision.subscribe();
        let mut search = register(&self.current().core)?;
        loop {
            changes.borrow_and_update();
            let poll = {
                let data = self.current();
                search.poll(&data.core)?
            };
            match poll {
                WaitPoll::Ready(result) => {
                    return Ok(Observation {
                        matched_index: search.matched_index(),
                        status: match result.status {
                            WaitStatus::Matched => "matched",
                            WaitStatus::Idle => "idle",
                            WaitStatus::Timeout => "timeout",
                            WaitStatus::Gap => "gap",
                            WaitStatus::Eof => "eof",
                        },
                        next: result.next.to_string(),
                        incomplete: result.incomplete,
                    });
                }
                WaitPoll::More => tokio::task::yield_now().await,
                WaitPoll::Pending => tokio::select! {
                    _ = changes.changed() => {},
                    _ = tokio::time::sleep_until((self.start + search.deadline()).into()) => {},
                },
            }
        }
    }
}

fn screen_text(rows: impl Iterator<Item = String>) -> (String, bool) {
    let rows: Vec<_> = rows.collect();
    let mut remaining = 32768;
    let mut start = rows.len();
    for row in rows.iter().rev() {
        let bytes = row.len() + usize::from(start != rows.len());
        if bytes > remaining {
            break;
        }
        remaining -= bytes;
        start -= 1;
    }
    (rows[start..].join("\n"), start != 0)
}

#[test]
fn screen_budget_includes_separators_and_keeps_complete_utf8_rows() {
    let last = "界".repeat(10922);
    assert_eq!(
        screen_text(["one".into(), "x".into(), last.clone()].into_iter()),
        (format!("x\n{last}"), true)
    );
    assert_eq!(
        screen_text(["a".into(), "".into()].into_iter()),
        ("a\n".to_string(), false)
    );
}
