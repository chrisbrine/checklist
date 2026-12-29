//! MCP schema and replies for binding an admitted container folder.

use crate::notice::new_folder;
use checklist_client::commands::{
    Attestor, ContainerWorkspace, FolderPeer, Installation,
    mcp::{instructions::labelled, tool_error},
};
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
        "description":labelled(TOOL, "Bind this conversation's top-level /workspaces folder to a project you can access (project_id). Existing conversations keep their original enrollment; start a new conversation in the folder for binding_source=folder, file scopes and work_source_capture. Unlike project_create, it makes no project."),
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

pub fn signed_peer(
    request: &ContainerWorkspace,
    installation: Installation,
    (issuer, credentials, attestor): (&str, &Value, &[u8]),
    recipient: &Value,
) -> Option<FolderPeer> {
    let peer = issuer_identity(credentials)?;
    if peer.0 != issuer {
        return None;
    }
    let payload = request
        .peer_payload(installation, peer, issuer_identity(recipient)?)
        .ok()?;
    let signature = Attestor::from_pkcs8(attestor)
        .ok()?
        .sign_canonical(&payload)
        .ok()?;
    Some(FolderPeer {
        issuer: issuer.to_owned(),
        signature,
    })
}

fn issuer_identity(credentials: &Value) -> Option<(&str, i64)> {
    Some((
        credentials["issuer_id"].as_str()?,
        credentials["issuer_generation"].as_str()?.parse().ok()?,
    ))
}

/// The folder cannot be bound: `approved` when it already has an approved route.
pub fn folder_refusal(id: &Value, code: &str, approved: bool) -> Value {
    let message = if approved {
        "This directory already matches an approved workspace or its linked Git checkout."
    } else {
        "Open a conversation at the root of a top-level /workspaces folder."
    };
    tool_error(id.clone(), code, message, None)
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
        "CONFLICT" => {
            new_folder!(
                "This folder cannot be bound to that project. An earlier binding gives it to another project, its binding was revoked, or it replaced a bound folder in this container. After a revocation, ask the owner first. The way out is"
            )
        }
        "FORBIDDEN" => "The current session needs a live grant in the target project.",
        _ => "Checklist could not bind this folder.",
    };
    tool_error(id.clone(), code, message, None)
}
