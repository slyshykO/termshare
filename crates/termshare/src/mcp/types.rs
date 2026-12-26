//! Shared argument types and self-contained schemas for the four observation tools.
use rmcp::{
    model::JsonObject,
    schemars::{self, JsonSchema, Schema, SchemaGenerator},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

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

fn wait_ms() -> u64 {
    termshare_core::matcher::DEFAULT_TIMEOUT.as_millis() as u64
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
    #[schemars(with = "i32", default)]
    pub exit_code: Option<i32>,
}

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
