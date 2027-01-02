//! Shared argument types and self-contained schemas for MCP tools.
use rmcp::{
    model::JsonObject,
    schemars::{self, JsonSchema, Schema, SchemaGenerator},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use termshare_core::policy::MAX_INPUT_LEASE;

const MAX_INPUT_LEASE_MS: u64 = MAX_INPUT_LEASE.as_millis() as u64;

fn id(_: &mut SchemaGenerator) -> Schema {
    schemars::json_schema!({"type":"string","format":"uuid","pattern":"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"})
}

fn offset(_: &mut SchemaGenerator) -> Schema {
    schemars::json_schema!({"type":"string","pattern":"^(0|[1-9][0-9]{0,19})$"})
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "offset")]
    pub cursor: String,
    #[schemars(range(min = 4, max = 16384))]
    #[serde(default = "page_size")]
    pub max_bytes: usize,
    /// Include daemon publication times for the returned UTF-8 byte ranges.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_timestamps: bool,
}

fn page_size() -> usize {
    termshare_core::transcript::DEFAULT_LIMIT
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreenArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "offset")]
    pub cursor: String,
    #[schemars(length(min = 1, max = 512))]
    pub literal: String,
    #[schemars(range(min = 0, max = 30000))]
    #[serde(default = "wait_ms")]
    pub timeout_ms: u64,
}

// An omitted condition is fine, but a supplied null is not a valid alternative.
fn condition<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn literals(_: &mut SchemaGenerator) -> Schema {
    schemars::json_schema!({"type":"array","minItems":1,"maxItems":8,
        "items":{"type":"string","minLength":1,"maxLength":512}})
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitAnyArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "offset")]
    pub cursor: String,
    #[schemars(schema_with = "literals")]
    pub literals: Vec<String>,
    #[schemars(range(min = 0, max = 30000))]
    #[serde(default = "wait_ms")]
    pub timeout_ms: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitIdleArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "offset")]
    pub cursor: String,
    #[schemars(range(min = 1, max = 30000))]
    pub idle_ms: u64,
    #[schemars(range(min = 0, max = 30000))]
    #[serde(default = "wait_ms")]
    pub timeout_ms: u64,
}

fn wait_ms() -> u64 {
    termshare_core::matcher::DEFAULT_TIMEOUT.as_millis() as u64
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Ending {
    #[default]
    None,
    Cr,
    Lf,
    Crlf,
}

impl Ending {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::None => b"",
            Self::Cr => b"\r",
            Self::Lf => b"\n",
            Self::Crlf => b"\r\n",
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, JsonSchema)]
pub enum NamedKey {
    Enter,
    Space,
    Tab,
    Escape,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    CtrlC,
    CtrlD,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "id")]
    pub lease_id: String,
    #[schemars(range(min = 1, max = 4294967295u32))]
    pub seq: u32,
    #[schemars(
        length(min = 1, max = 4096),
        regex(pattern = r"^[^\x00-\x1F\x7F-\x9F]+$")
    )]
    pub text: String,
    #[serde(default)]
    pub ending: Ending,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("oneOf" = [{"required": ["literals"]}, {"required": ["idle_ms"]}]))]
pub struct SendAndWaitArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "id")]
    pub lease_id: String,
    #[schemars(range(min = 1, max = 4294967295u32))]
    pub seq: u32,
    #[schemars(
        length(min = 1, max = 4096),
        regex(pattern = r"^[^\x00-\x1F\x7F-\x9F]+$")
    )]
    pub text: String,
    pub ending: Ending,
    #[serde(
        default,
        deserialize_with = "condition",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "literals")]
    pub literals: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "condition",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "u64", range(min = 1, max = 30000))]
    pub idle_ms: Option<u64>,
    #[schemars(range(min = 0, max = 30000))]
    #[serde(default = "wait_ms")]
    pub timeout_ms: u64,
    #[schemars(range(min = 4, max = 16384))]
    #[serde(default = "page_size")]
    pub max_bytes: usize,
    /// Include daemon publication times in the first output page.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_timestamps: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "id")]
    pub lease_id: String,
    #[schemars(range(min = 1, max = 4294967295u32))]
    pub seq: u32,
    pub key: NamedKey,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    #[schemars(schema_with = "id")]
    pub lease_id: String,
    #[schemars(range(min = 1, max = 4294967295u32))]
    pub next_seq: u32,
    #[schemars(range(min = 0, max = MAX_INPUT_LEASE_MS))]
    pub remaining_ms: u64,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    #[schemars(range(min = 1, max = 4294967295u32))]
    pub seq: u32,
    #[schemars(range(min = 1, max = 4096))]
    pub written_bytes: usize,
    #[schemars(schema_with = "offset")]
    pub before: String,
}

impl From<termshare_core::policy::Receipt> for Receipt {
    fn from(value: termshare_core::policy::Receipt) -> Self {
        Self {
            seq: value.seq,
            written_bytes: value.written_bytes,
            before: value.before.to_string(),
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListData {
    #[schemars(schema_with = "id")]
    pub bridge_id: String,
    pub sessions: Vec<Session>,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Session {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(length(max = 48))]
    pub name: String,
    #[schemars(extend("enum" = ["running", "stopping", "draining", "exited", "failed"]))]
    pub state: String,
    #[schemars(schema_with = "offset")]
    pub oldest: String,
    #[schemars(schema_with = "offset")]
    pub end: String,
    pub screen_allowed: bool,
    pub incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Lease", default)]
    pub lease: Option<Lease>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "i32", default)]
    pub exit_code: Option<i32>,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputTimestamp {
    /// Absolute byte offset. Applies up to the next entry or the page's next cursor.
    #[schemars(schema_with = "offset")]
    pub start: String,
    /// Unix milliseconds on the daemon host. Null if timing history aged out.
    #[schemars(required, extend("type" = ["integer", "null"]))]
    pub unix_ms: Option<u64>,
}

pub const MAX_PAGE_TIMESTAMPS: usize = 128;

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Page {
    #[schemars(length(max = 16384))]
    pub text: String,
    #[schemars(schema_with = "offset")]
    pub start: String,
    #[schemars(schema_with = "offset")]
    pub next: String,
    #[schemars(schema_with = "offset")]
    pub end: String,
    #[schemars(schema_with = "offset")]
    pub dropped: String,
    pub has_more: bool,
    pub eof: bool,
    pub incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<OutputTimestamp>", default, length(max = MAX_PAGE_TIMESTAMPS))]
    pub timestamps: Option<Vec<OutputTimestamp>>,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    #[schemars(schema_with = "offset")]
    pub revision: String,
    #[schemars(schema_with = "offset")]
    pub end: String,
    #[schemars(range(min = 2, max = 120))]
    pub rows: u16,
    #[schemars(range(min = 2, max = 300))]
    pub cols: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub alternate: bool,
    #[schemars(length(max = 32768))]
    pub text: String,
    pub truncated: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    #[schemars(extend("enum" = ["matched", "timeout", "gap", "eof"]))]
    pub status: &'static str,
    #[schemars(schema_with = "offset")]
    pub next: String,
    pub incomplete: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    #[schemars(extend("enum" = ["matched", "idle", "timeout", "gap", "eof"]))]
    pub status: &'static str,
    #[schemars(schema_with = "offset")]
    pub next: String,
    pub incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "usize", default, range(min = 0, max = 7))]
    pub matched_index: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendAndWaitResult {
    pub receipt: Receipt,
    pub wait: Observation,
    pub output: Page,
}

pub fn output_schema<T: JsonSchema>() -> Arc<JsonObject> {
    let mut payload = schemars::schema_for!(T).to_value();
    // References generated inside the payload are relative to the exported root.
    let fields = payload.as_object_mut().unwrap();
    fields.remove("$schema");
    let defs = fields.remove("$defs").unwrap_or_else(|| json!({}));
    let schema = json!({
        "type":"object", "additionalProperties": false,
        "$defs":defs,
        "oneOf":[{"required":["data"]},{"required":["error"]}],
        "properties":{
            "data":payload,
            "error":{
                "type":"object","additionalProperties":false,"required":["code","message"],
                "properties":{"code":{"type":"string","minLength":1},"message":{"type":"string","maxLength":256}}
            }
        }
    });
    Arc::new(schema.as_object().unwrap().clone())
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SerialArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SerialChangeArgs {
    #[schemars(schema_with = "id")]
    pub session_id: String,
    #[schemars(schema_with = "id")]
    pub control_id: String,
    #[schemars(schema_with = "id")]
    pub request_id: String,
    #[schemars(schema_with = "offset")]
    pub expected_revision: String,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HardwareControl {
    #[schemars(schema_with = "id")]
    pub control_id: String,
    #[schemars(range(min = 0, max = 300000))]
    pub remaining_ms: u64,
}

// Intentionally independent of the owner view, which contains device identifiers.
#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortStatus {
    #[schemars(with = "String", extend("enum" = ["closed","opening","open","closing","disconnected","unknown"]))]
    pub state: termshare_serial_protocol::State,
    #[schemars(schema_with = "offset")]
    pub revision: String,
    #[schemars(schema_with = "offset")]
    pub stream_start: String,
    pub input_available: bool,
    pub uncertain_write: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "HardwareControl", default)]
    pub control: Option<HardwareControl>,
}

#[derive(Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    #[schemars(extend("enum" = ["open"]))]
    pub state: &'static str,
    #[schemars(schema_with = "offset")]
    pub revision: String,
    #[schemars(schema_with = "offset")]
    pub stream_start: String,
    pub changed: bool,
    pub uncertain_write: bool,
}

#[derive(Clone, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Closed {
    #[schemars(extend("enum" = ["closed"]))]
    pub state: &'static str,
    #[schemars(schema_with = "offset")]
    pub revision: String,
    pub changed: bool,
    pub uncertain_write: bool,
}
