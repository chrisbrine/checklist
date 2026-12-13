//! MCP schema and replies for binding an admitted container folder.

use checklist_client::commands::mcp::tool_error;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub const TOOL: &str = "project_workspace_bind";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    project_id: Uuid,
}

pub fn schema() -> Value {
    json!({
        "name":TOOL,
        "description":"Bind this conversation's top-level /workspaces folder to a project you can access. New conversations in the folder use the binding.",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["project_id"],
            "properties":{"project_id":{"type":"string","format":"uuid"}}},
        "annotations":{"readOnlyHint":false,"idempotentHint":true,"openWorldHint":false}
    })
}

pub fn project(request: &Value) -> Option<Uuid> {
    serde_json::from_value::<Arguments>(request["params"]["arguments"].clone())
        .ok()
        .map(|args| args.project_id)
}

pub fn reply(id: &Value, value: Value) -> Value {
    if let Some(data) = value.get("data") {
        return json!({"jsonrpc":"2.0","id":id,"result":{
            "isError":false,"content":[{"type":"text","text":data.to_string()}],
            "structuredContent":data
        }});
    }
    let code = value["error"]["code"]
        .as_str()
        .unwrap_or("CHECKLIST_UNAVAILABLE");
    let message = match code {
        "CONFLICT" => "This folder belongs to another project or its binding was revoked.",
        "FORBIDDEN" => "The current session needs a live grant in the target project.",
        _ => "Checklist could not bind this folder.",
    };
    tool_error(id.clone(), code, message, None)
}
