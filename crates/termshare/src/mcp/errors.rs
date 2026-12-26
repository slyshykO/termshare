//! Keep the text fallback identical to the structured response.
use crate::ipc::wire::Outcome;
use rmcp::model::CallToolResult;
use serde_json::json;

pub fn tool_result(result: Outcome) -> CallToolResult {
    match result {
        Outcome::Ok(data) => CallToolResult::structured(json!({"data":data})),
        Outcome::Error { code, message } => {
            CallToolResult::structured_error(json!({"error":{"code":code,"message":message}}))
        }
    }
}
