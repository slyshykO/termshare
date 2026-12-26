//! Versioned IPC frames. Endpoint selection precedes operation deserialization.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LengthDelimitedCodec};

pub const VERSION: u8 = 1;
pub const MAX_FRAME: usize = 1024 * 1024;
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(3);
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub type Connection<S> = Framed<S, LengthDelimitedCodec>;

pub fn connect<S: AsyncRead + AsyncWrite>(stream: S) -> Connection<S> {
    LengthDelimitedCodec::builder()
        .max_frame_length(4096)
        .new_framed(stream)
}

pub async fn receive<S: AsyncRead + Unpin, T: DeserializeOwned>(
    io: &mut Connection<S>,
) -> Result<T> {
    let bytes = io.next().await.context("connection closed")??;
    ensure!(!bytes.is_empty(), "empty frame");
    serde_json::from_slice(&bytes).context("invalid IPC frame")
}

pub async fn send<S: AsyncWrite + Unpin>(
    io: &mut Connection<S>,
    value: &impl Serialize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= io.codec().max_frame_length(),
        "IPC frame too large"
    );
    io.send(bytes.as_slice()).await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub struct Request<T> {
    pub v: u8,
    pub id: String,
    #[serde(flatten)]
    pub operation: T,
}

impl<T> Request<T> {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.v == VERSION, "unsupported IPC version");
        ensure!(
            !self.id.is_empty() && self.id.len() <= 64,
            "invalid request id"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Reply {
    pub v: u8,
    pub id: String,
    #[serde(flatten)]
    pub result: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(Value),
    Error { code: String, message: String },
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "op",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Greeting {
    Hello {
        token: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "op",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Agent {
    Ping {},
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "op",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Owner {
    Ping {},
    Create(Launch),
    Attach {
        session_id: String,
        view: bool,
        cols: u16,
        rows: u16,
    },
    Take {
        session_id: String,
    },
    List {},
    Info {
        session_id: String,
    },
    Stop {
        session_id: String,
    },
    Shutdown {
        force: bool,
    },
    Log {
        session_id: String,
        #[serde(default)]
        tail: Option<usize>,
        #[serde(default)]
        cursor: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub rows: u16,
    pub cols: u16,
    pub serial: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Info {
    pub session_id: String,
    pub name: String,
    pub pid: u32,
    pub state: String,
    pub rows: u16,
    pub cols: u16,
    pub serial: bool,
    pub oldest: String,
    pub end: String,
    pub exit_code: Option<i32>,
    pub incomplete: bool,
    pub viewers: usize,
    pub shared: bool,
    pub writer: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct LogPage {
    pub session_id: String,
    pub text: String,
    pub start: String,
    pub next: String,
    pub end: String,
    pub dropped: String,
    pub has_more: bool,
    pub eof: bool,
    pub incomplete: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Attached {
    pub session_id: String,
    pub attachment_id: String,
}

/// After attach the connection accepts only this attachment's requests.
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "op",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Action {
    Key {
        attachment_id: String,
        key: crate::terminal::keys::Key,
    },
    Paste {
        attachment_id: String,
        text: String,
    },
    Resize {
        attachment_id: String,
        cols: u16,
        rows: u16,
    },
    Take {
        attachment_id: String,
    },
    Resync {
        attachment_id: String,
    },
    Detach {
        attachment_id: String,
    },
}

impl Action {
    pub fn attachment_id(&self) -> &str {
        match self {
            Self::Key { attachment_id, .. }
            | Self::Paste { attachment_id, .. }
            | Self::Resize { attachment_id, .. }
            | Self::Take { attachment_id }
            | Self::Resync { attachment_id }
            | Self::Detach { attachment_id } => attachment_id,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct DisplayEvent {
    pub v: u8,
    pub attachment_id: String,
    #[serde(flatten)]
    pub change: Change,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Change {
    Snapshot(Part),
    Diff(Part),
    Exit {
        exit_code: Option<i32>,
        incomplete: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub struct Part {
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    pub end: String,
    pub cols: u16,
    pub rows: u16,
    pub part: usize,
    pub parts: usize,
    pub data: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Incoming {
    Display(DisplayEvent),
    Response(Reply),
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn only_the_owner_endpoint_decodes_owner_operations() {
        let request = br#"{"v":1,"id":"1","op":"list","args":{}}"#;
        assert!(serde_json::from_slice::<Request<Agent>>(request).is_err());
        assert!(serde_json::from_slice::<Request<Owner>>(request).is_ok());
        let invalid = br#"{"v":1,"id":"1","op":"list","args":{"role":"owner"}}"#;
        assert!(serde_json::from_slice::<Request<Owner>>(invalid).is_err());
    }

    #[tokio::test]
    async fn framing_accepts_fragmented_and_coalesced_messages_and_rejects_bad_lengths() {
        let (mut tx, rx) = tokio::io::duplex(16);
        let mut io = connect(rx);
        tx.write_all(&[0, 0]).await.unwrap();
        tx.write_all(b"\0\x02{}\0\0\0\x02[]").await.unwrap();
        assert!(receive::<_, Value>(&mut io).await.unwrap().is_object());
        assert!(receive::<_, Value>(&mut io).await.unwrap().is_array());
        for len in [0u32, 4097] {
            tx.write_all(&len.to_be_bytes()).await.unwrap();
            assert!(receive::<_, Value>(&mut io).await.is_err());
        }
    }
}
