//! MCP schema and replies for binding an admitted container folder.

use crate::Refusal;
use checklist_client::commands::{
    Attestor, ContainerWorkspace, FolderPeer, Installation, mcp::tool_error,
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

pub fn folder_refusal(id: &Value, error: Refusal) -> Value {
    let message = match error {
        Refusal::WorkspaceAlreadyApproved => {
            "This directory already matches an approved workspace or its linked Git checkout."
        }
        _ => "Open a conversation at the root of a top-level /workspaces folder.",
    };
    tool_error(id.clone(), error.code(), message, None)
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

/// Whether a channel routed by its top-level folder lost that route (CL-586).
/// A dynamically bound folder must stay bindable, and a folder routed as an
/// approved workspace or a linked checkout of one must stay unbindable.
/// Otherwise one directory could act for two projects at once.
pub fn folder_route_changed(
    dynamic: bool,
    approved: bool,
    bindable: impl FnOnce() -> bool,
) -> bool {
    (dynamic || approved) && bindable() != dynamic
}

#[cfg(test)]
mod route_tests {
    use super::folder_route_changed;

    #[test]
    fn a_folder_keeps_the_route_it_was_enrolled_through() {
        // (dynamic, approved, bindable now) -> route changed
        for (dynamic, approved, bindable, changed) in [
            (true, false, true, false),
            (true, false, false, true),
            (false, true, false, false),
            (false, true, true, true),
        ] {
            assert_eq!(
                folder_route_changed(dynamic, approved, || bindable),
                changed
            );
        }
        // A fallback channel is not folder-routed and never observes its folder.
        assert!(!folder_route_changed(false, false, || unreachable!()));
    }
}
