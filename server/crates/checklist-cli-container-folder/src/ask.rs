//! Ask the server which project a folder is bound to, or bind it.

use checklist_client::commands::{
    ContainerWorkspace, FolderAnswer, FolderPeer, FolderState, Machine,
};
use serde_json::Value;
use std::io;

/// Send `request` with the signatures that `sign` makes for it. A server from before CL-1027
/// refuses the lasting facts; it gets the request without them, and its rule then holds: the
/// binding ends with the container.
pub async fn send(
    machine: &Machine,
    mut request: ContainerWorkspace,
    sign: impl Fn(&ContainerWorkspace) -> Vec<FolderPeer>,
) -> io::Result<Value> {
    request.peers = sign(&request);
    let mut reply = post(machine, &request).await?;
    if older_server(&reply) && request.folder.lasting.take().is_some() {
        request.peers = sign(&request);
        reply = post(machine, &request).await?;
    }
    Ok(reply)
}

async fn post(machine: &Machine, request: &ContainerWorkspace) -> io::Result<Value> {
    let reply = machine.container_workspace(request).await;
    reply.map_err(io::Error::other)
}

fn older_server(reply: &Value) -> bool {
    reply["error"]["code"] == "INVALID_INPUT"
}

/// The answer in `reply`; `None` is the "no binding" of an older server.
pub fn answer(mut reply: Value) -> io::Result<Option<FolderAnswer>> {
    let data = reply.get_mut("data").map(Value::take);
    let data = data.ok_or_else(|| io::Error::other("container folder resolution refused"))?;
    if data.is_null() {
        return Ok(None);
    }
    if data.get("state").is_some() {
        return serde_json::from_value(data)
            .map(Some)
            .map_err(io::Error::other);
    }
    let binding = serde_json::from_value(data["binding"].clone()).map_err(io::Error::other)?;
    Ok(Some(FolderAnswer {
        state: FolderState::Bound,
        conversation_stopped: false,
        binding: Some(binding),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn binding() -> Value {
        json!({"provider":"codex","native_installation":"host","conversation":"c","subagent":null,
            "parent_session":null,"workspace_id":"w","root_ref":"r","root_fingerprint":"ab".repeat(32),
            "binding_scope":"codex_container","roles":["worker"],"capabilities":["full"]})
    }

    #[test]
    fn answers_of_both_servers_are_read() {
        assert!(answer(json!({"data":null})).unwrap().is_none());
        let old = answer(json!({"data":{"binding":binding()}}))
            .unwrap()
            .unwrap();
        assert!(old.state == FolderState::Bound && old.binding.is_some());
        let new = json!({"state":"revoked","conversation_stopped":true,"binding":null});
        let new = answer(json!({"data":new})).unwrap().unwrap();
        assert!(new.state == FolderState::Revoked && new.conversation_stopped);
        for refused in [
            json!({"error":{"code":"FORBIDDEN"}}),
            json!({"data":{"state":"unknown"}}),
        ] {
            assert!(answer(refused).is_err());
        }
    }

    #[test]
    fn only_an_unknown_field_asks_again_without_the_lasting_facts() {
        assert!(older_server(&json!({"error":{"code":"INVALID_INPUT"}})));
        for other in [
            json!({"error":{"code":"FORBIDDEN"}}),
            json!({"error":{"code":"CONFLICT"}}),
            json!({"data":null}),
        ] {
            assert!(!older_server(&other));
        }
    }
}
