//! Versioned IPC frames. Endpoint selection precedes operation deserialization.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use termshare_core::{
    Error,
    ids::Offset,
    matcher::{self, MAX_LITERAL},
    transcript::MAX_LIMIT,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use crate::mcp::types::{
    KeyArgs, ListArgs, ReadArgs, ScreenArgs, SendAndWaitArgs, SerialArgs, SerialChangeArgs,
    TextArgs, WaitAnyArgs, WaitArgs, WaitIdleArgs,
};

pub const VERSION: u8 = 1;
pub const MAX_FRAME: usize = 1024 * 1024;
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(3);
pub const AGENT_TIMEOUT: Duration = Duration::from_secs(40);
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

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "op",
    content = "args",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Agent {
    Ping {},
    Cancel { request_id: String },
    ListSessions(ListArgs),
    ReadOutput(ReadArgs),
    ReadScreen(ScreenArgs),
    WaitFor(WaitArgs),
    WaitForAny(WaitAnyArgs),
    WaitForIdle(WaitIdleArgs),
    SendAndWait(SendAndWaitArgs),
    SendInput(TextArgs),
    SendKey(KeyArgs),
    SerialStatus(SerialArgs),
    SerialOpen(SerialChangeArgs),
    SerialClose(SerialChangeArgs),
}

impl Agent {
    pub fn is_write(&self) -> bool {
        matches!(
            self,
            Self::SendInput(_)
                | Self::SendKey(_)
                | Self::SendAndWait(_)
                | Self::SerialOpen(_)
                | Self::SerialClose(_)
        )
    }

    pub fn needs_serial_control(&self) -> bool {
        matches!(
            self,
            Self::SerialStatus(_) | Self::SerialClose(_) | Self::SerialOpen(_)
        )
    }

    pub fn is_wait(&self) -> bool {
        matches!(
            self,
            Self::WaitFor(_) | Self::WaitForAny(_) | Self::WaitForIdle(_) | Self::SendAndWait(_)
        )
    }

    pub fn needs_extended_waits(&self) -> bool {
        self.is_wait() && !matches!(self, Self::WaitFor(_))
    }

    pub fn needs_output_timestamps(&self) -> bool {
        match self {
            Self::ReadOutput(args) => args.include_timestamps,
            Self::SendAndWait(args) => args.include_timestamps,
            _ => false,
        }
    }

    /// Bound variable-sized arguments before queueing calls on either side.
    /// The session core independently enforces limits and authorization.
    pub fn validate(&self) -> Result<(), Error> {
        let valid_id = |s: &str| uuid::Uuid::try_parse(s).is_ok_and(|id| id.to_string() == s);
        let text = |body: &str, ending: &[u8], lease: &str| {
            if body.is_empty()
                || body.len() + ending.len() > 4096
                || body.chars().any(char::is_control)
            {
                return Err(Error::InvalidInput);
            }
            if !valid_id(lease) {
                return Err(Error::LeaseExpired);
            }
            Ok(())
        };
        let timeout = |ms| {
            if Duration::from_millis(ms) > matcher::MAX_TIMEOUT {
                Err(Error::InvalidTimeout)
            } else {
                Ok(())
            }
        };
        let session_id = match self {
            Self::SendInput(args) => {
                text(&args.text, args.ending.bytes(), &args.lease_id)?;
                &args.session_id
            }
            Self::SendAndWait(args) => {
                text(&args.text, args.ending.bytes(), &args.lease_id)?;
                timeout(args.timeout_ms)?;
                if !(4..=MAX_LIMIT).contains(&args.max_bytes) {
                    return Err(Error::InvalidLimit);
                }
                match (&args.literals, args.idle_ms) {
                    (Some(literals), None) => matcher::validate_literals(literals)?,
                    (None, Some(ms)) => matcher::validate_idle(Duration::from_millis(ms))?,
                    _ => return Err(Error::InvalidCondition),
                }
                &args.session_id
            }
            Self::WaitForAny(args) => {
                args.cursor.parse::<Offset>()?;
                timeout(args.timeout_ms)?;
                matcher::validate_literals(&args.literals)?;
                &args.session_id
            }
            Self::WaitForIdle(args) => {
                args.cursor.parse::<Offset>()?;
                timeout(args.timeout_ms)?;
                matcher::validate_idle(Duration::from_millis(args.idle_ms))?;
                &args.session_id
            }
            Self::SendKey(args) => {
                if !valid_id(&args.lease_id) {
                    return Err(Error::LeaseExpired);
                }
                &args.session_id
            }
            Self::ReadOutput(args) => {
                args.cursor.parse::<Offset>()?;
                &args.session_id
            }
            Self::ReadScreen(args) => &args.session_id,
            Self::SerialStatus(args) => &args.session_id,
            Self::SerialOpen(args) | Self::SerialClose(args) => {
                if !valid_id(&args.control_id)
                    || !valid_id(&args.request_id)
                    || args.request_id == uuid::Uuid::nil().to_string()
                    || args.expected_revision.parse::<Offset>().is_err()
                {
                    return Err(Error::InvalidSerialRequest);
                }
                &args.session_id
            }
            Self::WaitFor(args) => {
                args.cursor.parse::<Offset>()?;
                if !(1..=MAX_LITERAL).contains(&args.literal.len()) {
                    return Err(Error::InvalidLiteral);
                }
                &args.session_id
            }
            _ => return Ok(()),
        };
        if !valid_id(session_id) {
            return Err(Error::NotFound);
        }
        Ok(())
    }
}

impl From<Error> for Outcome {
    fn from(error: Error) -> Self {
        let Rejected { code, message } = error.into();
        Self::Error { code, message }
    }
}

impl From<Error> for Rejected {
    fn from(error: Error) -> Self {
        let code = match error {
            Error::NotFound => "not_found",
            Error::ControlDenied => "control_denied",
            Error::ControlExpired => "control_expired",
            Error::PortClosed => "port_closed",
            Error::PortChanged => "port_changed",
            Error::ScreenDenied => "screen_denied",
            Error::BadCursor => "bad_cursor",
            Error::CursorAhead => "cursor_ahead",
            Error::BeforeGrant => "before_grant",
            Error::Busy | Error::WriterBusy => "busy",
            Error::WriteDenied => "write_denied",
            Error::LeaseExpired => "lease_expired",
            Error::SessionExited => "session_exited",
            Error::SequenceConflict => "sequence_conflict",
            Error::InProgress => "in_progress",
            Error::OutcomeUnknown => "outcome_unknown",
            _ => "invalid_argument",
        };
        Self {
            code: code.into(),
            message: error.to_string(),
        }
    }
}

impl Outcome {
    pub fn busy() -> Self {
        Self::Error {
            code: "busy".into(),
            message: "Too many pending calls. Retry later.".into(),
        }
    }
}

pub const MAX_CALLS: usize = 16;
pub const MAX_WAITS: usize = 4;

#[derive(Serialize, Deserialize)]
pub struct BridgeInfo {
    pub bridge_id: String,
    pub label: String,
    pub age_secs: u64,
    pub grants: Vec<GrantInfo>,
}

#[derive(Serialize, Deserialize)]
pub struct GrantInfo {
    pub session_id: String,
    pub name: String,
    pub history: bool,
    pub screen: bool,
    pub remaining_ms: Option<u64>,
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
    /// Register a closed session. Opening is always a separate guarded call.
    SerialStart {
        name: String,
        target: String,
        settings: termshare_serial_protocol::Settings,
    },
    SerialStatus {
        session_id: String,
    },
    SerialOpen(PortChange),
    SerialClose(PortChange),
    SerialGrant {
        session_id: String,
        bridge_id: String,
        #[serde(with = "termshare_serial_protocol::decimal")]
        expected_revision: u64,
        ttl_ms: u64,
    },
    SerialRevoke {
        session_id: String,
        bridge_id: String,
        #[serde(with = "termshare_serial_protocol::decimal")]
        expected_revision: u64,
    },
    Agents {},
    Give {
        session_id: String,
        bridge_id: String,
        ttl_ms: u64,
        #[serde(default)]
        allow_detached: bool,
    },
    Share {
        session_id: String,
        bridge_id: String,
        history: bool,
        screen: bool,
    },
    Revoke {
        session_id: String,
        bridge_id: String,
    },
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
pub struct PortChange {
    pub session_id: String,
    #[serde(with = "termshare_serial_protocol::decimal")]
    pub expected_revision: u64,
}

/// Owner-only. Never serialize these fields into the MCP session list.
#[derive(Serialize, Deserialize)]
pub struct SerialStatus {
    pub session_id: String,
    pub name: String,
    pub pid: u32,
    pub session_state: String,
    pub managed_serial: bool,
    #[serde(default)]
    pub controller_attached: bool,
    pub target: String,
    pub settings: termshare_serial_protocol::Settings,
    pub identity: Option<termshare_serial_protocol::Identity>,
    pub state: termshare_serial_protocol::State,
    #[serde(with = "termshare_serial_protocol::decimal")]
    pub revision: u64,
    pub stream_start: String,
    pub changed: bool,
    pub uncertain_write: bool,
    pub last_error: Option<termshare_serial_protocol::Code>,
    pub control: Option<SerialGrant>,
}

#[derive(Serialize, Deserialize)]
pub struct SerialGrant {
    pub bridge_id: String,
    pub control_id: String,
    pub remaining_ms: u64,
}

/// A definitive rejection, distinct from losing the IPC reply.
#[derive(Clone, Debug, Serialize)]
pub struct Rejected {
    pub code: String,
    pub message: String,
}

impl Rejected {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn device(code: termshare_serial_protocol::Code) -> Self {
        let value = serde_json::json!(code);
        let name = value.as_str().expect("serial error code");
        Self::new(name, &format!("serial helper reported {name}"))
    }
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Rejected {}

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
    pub input: InputStatus,
}

#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct InputStatus {
    pub holder: Option<String>,
    pub remaining_secs: u64,
    pub in_flight: bool,
    pub uncertain: bool,
    pub generation: u64,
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
        generation: u64,
        key: crate::terminal::keys::Key,
    },
    Paste {
        attachment_id: String,
        generation: u64,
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
    Input(InputStatus),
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
        for (op, args) in [
            ("agents", serde_json::json!({})),
            (
                "give",
                serde_json::json!({"session_id":"x","bridge_id":"y","ttl_ms":10000}),
            ),
            ("take", serde_json::json!({"session_id":"x"})),
            (
                "revoke",
                serde_json::json!({"session_id":"x", "bridge_id":"y"}),
            ),
            (
                "share",
                serde_json::json!({"session_id":"x", "bridge_id":"y", "screen":true, "history":true}),
            ),
        ] {
            let frame = serde_json::json!({"v":1,"id":"1","op":op,"args":args});
            assert!(serde_json::from_value::<Request<Agent>>(frame.clone()).is_err());
            assert!(serde_json::from_value::<Request<Owner>>(frame).is_ok());
        }
        let forged = br#"{"v":1,"id":"1","op":"list_sessions","args":{"bridge_id":"other"}}"#;
        assert!(serde_json::from_slice::<Request<Agent>>(forged).is_err());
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

#[test]
fn serial_mutations_are_owner_only_and_revision_checked_on_the_wire() {
    for op in [
        "serial_open",
        "serial_close",
        "serial_grant",
        "serial_revoke",
    ] {
        let mut args =
            serde_json::json!({"session_id":"uuid", "expected_revision":"9007199254740993"});
        if matches!(op, "serial_grant" | "serial_revoke") {
            args["bridge_id"] = "bridge".into();
        }
        if op == "serial_grant" {
            args["ttl_ms"] = 120000.into();
        }
        let mut frame = serde_json::json!({"v":1, "id":"a", "op":op, "args":args});
        let parsed = serde_json::from_value::<Request<Owner>>(frame.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), frame);
        assert!(serde_json::from_value::<Request<Agent>>(frame.clone()).is_err());
        for revision in [
            Value::Null,
            "01".into(),
            "18446744073709551616".into(),
            1.into(),
        ] {
            frame["args"]["expected_revision"] = revision;
            assert!(serde_json::from_value::<Request<Owner>>(frame.clone()).is_err());
        }
        frame["args"]
            .as_object_mut()
            .unwrap()
            .remove("expected_revision");
        assert!(serde_json::from_value::<Request<Owner>>(frame).is_err());
    }
}
