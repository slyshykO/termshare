//! Each viewer has one baseline. It can fall behind without queuing frames
//! in the session or delaying another viewer's PTY input.
use std::{sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Instant, sleep_until, timeout},
};

use super::{
    respond,
    session::{Attachment, Handle},
};
use crate::{ipc::wire::*, terminal::display::Snapshot};

const FRAME_INTERVAL: Duration = Duration::from_millis(17);
// Even a control byte escaped as six JSON bytes fits inside MAX_FRAME.
const PART_BYTES: usize = 128 * 1024;

pub(super) async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut io: Connection<S>,
    id: String,
    session: Result<Arc<Handle>>,
    view: bool,
    mut cols: u16,
    mut rows: u16,
) -> Result<()> {
    let attached: Result<(String, Attachment)> = async {
        let session = session?;
        let attachment = session.attach(view)?;
        attachment.resize(cols, rows).await?;
        Ok((session.id.clone(), attachment))
    }
    .await;
    let (session_id, mut attachment) = match attached {
        Ok(pair) => pair,
        Err(error) => return respond(&mut io, id, Err(error)).await,
    };
    let attachment_id = attachment.id.to_string();
    respond(
        &mut io,
        id,
        Ok(json!(Attached {
            session_id,
            attachment_id: attachment_id.clone()
        })),
    )
    .await?;

    let mut last_input = None;
    let mut previous = None;
    let mut next = Instant::now();
    let mut dirty = true;
    loop {
        tokio::select! {
            request = receive::<_,Request<Action>>(&mut io) => {
                let request = request?;
                request.validate()?;
                ensure!(request.operation.attachment_id() == attachment_id, "wrong attachment");
                let result = match request.operation {
                    Action::Take {..} => {
                        let result = attachment.take().map(|status| json!(status));
                        respond(&mut io, request.id, result).await?;
                        continue;
                    }
                    Action::Detach {..} => {
                        drop(attachment);
                        return respond(&mut io,request.id,Ok(Value::Null)).await;
                    }
                    Action::Resize {cols:w,rows:h,..} => {
                        let result = attachment.resize(w,h).await;
                        if result.is_ok() {
                            (cols,rows) = (w,h);
                            previous = None;
                            dirty = true;
                        }
                        result
                    }
                    Action::Resync {..} => {
                        previous = None;
                        dirty = true;
                        Ok(())
                    }
                    action => attachment.input(action).await,
                };
                respond(&mut io, request.id, result.map(|()| Value::Null)).await?;
            }
            result = attachment.changes.changed(), if !dirty => {
                result?;
                dirty = true;
            }
            _ = sleep_until(next), if dirty => {
                // Mark the current revision seen before sampling the status.
                // A concurrent handoff must wake this viewer again.
                let mut snapshot = attachment.snapshot();
                let status = attachment.input_status();
                if last_input.as_ref() != Some(&status) {
                    timeout(CALL_TIMEOUT,send(&mut io,&DisplayEvent{v:VERSION,attachment_id:attachment_id.clone(),change:Change::Input(status.clone())})).await??;
                    last_input = Some(status);
                }
                snapshot.crop(cols,rows);
                let (base, data) = snapshot.render(previous.as_ref());
                timeout(CALL_TIMEOUT, display(&mut io,&attachment_id,&snapshot,base,&data)).await??;
                if snapshot.exit.is_some() {
                    return Ok(());
                }
                previous = Some(snapshot);
                dirty = false;
                next = Instant::now() + FRAME_INTERVAL;
            }
        }
    }
}

fn chunks(mut data: &str) -> Vec<&str> {
    let mut result = Vec::new();
    while data.len() > PART_BYTES {
        let (part, rest) = data.split_at(data.floor_char_boundary(PART_BYTES));
        result.push(part);
        data = rest;
    }
    result.push(data);
    result
}

async fn display<S: AsyncWrite + Unpin>(
    io: &mut Connection<S>,
    id: &str,
    snapshot: &Snapshot,
    base: Option<String>,
    data: &str,
) -> Result<()> {
    let (rows, cols) = snapshot.screen.size();
    let parts = chunks(data);
    for (index, data) in parts.iter().enumerate() {
        let part = Part {
            revision: snapshot.revision.to_string(),
            base: base.clone(),
            end: snapshot.end.clone(),
            cols: cols.get(),
            rows: rows.get(),
            part: index + 1,
            parts: parts.len(),
            data: (*data).into(),
        };
        let change = if base.is_some() {
            Change::Diff(part)
        } else {
            Change::Snapshot(part)
        };
        send(
            io,
            &DisplayEvent {
                v: VERSION,
                attachment_id: id.into(),
                change,
            },
        )
        .await?;
    }
    if let Some((exit_code, incomplete)) = snapshot.exit {
        send(
            io,
            &DisplayEvent {
                v: VERSION,
                attachment_id: id.into(),
                change: Change::Exit {
                    exit_code,
                    incomplete,
                },
            },
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn large_updates_preserve_unicode_boundaries() {
        let text = format!("{}🙂{}", "x".repeat(PART_BYTES - 1), "д".repeat(PART_BYTES));
        let parts = chunks(&text);
        assert!(parts.iter().all(|s| s.len() <= PART_BYTES));
        assert_eq!(parts.concat(), text);
        assert_eq!(chunks(""), [""]);
    }
}
