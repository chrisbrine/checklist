//! Checklist Streamable HTTP and broker-side tool admission.

mod catalog;
pub mod channel;
mod http;
mod request_limits;
#[cfg(test)]
mod tests;
mod write;

use crate::commands::{Admission, Digest, Error, REQUEST_TIME, Session, known_outcome};
use channel::LiveBinding;
use checklist_client_session::open_command::{leaves_command_open, no_replay_settles};
pub(crate) use checklist_client_transport::call_metadata::CallMetadata;
pub use checklist_client_transport::call_metadata::{host_thread, host_thread_value};
pub use checklist_client_transport::frames::{
    CATALOG_CHANGED, PROOF_PENDING, take_catalog_mark, take_proof_mark,
};
pub use checklist_client_transport::mcp::{
    PROTOCOL, asset::WORKSPACE_ADAPTED, instructions, listing, rpc_error, source_tool, tool_error,
    tool_error_details, unknown_outcome,
};
pub use checklist_client_transport::reply_write::write_replies;
use checklist_client_transport::{
    command::COMMAND_ADMISSION,
    file_scopes,
    mcp::intent::{COMMAND_ID, ToolIntent, existing_id, intent_digest, place_id},
    source::failure::{failure_reply, invalid_field},
    transfer_commit::{self, finalize_replay_reply, finalize_write_reply},
};
use checklist_domain::error_recovery::decorate_client_reply;
use http::post;
pub use request_limits::{
    MAX_MCP_REQUEST_BYTES, MCP_JSON_NODE_BYTES, MESSAGE_MCP_REQUEST_BYTES,
    ORDINARY_MCP_DECODE_BYTES, ORDINARY_MCP_REQUEST_BYTES, decode_mcp_request,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{collections::HashMap, io};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

const MAX_PENDING: usize = 32;
const UNRESOLVED: Error = Error::Invalid("recover an unresolved command before submitting more");

fn finish_exchange(id: Value, method: &str, outcome: Result<Value, Error>) -> Value {
    use StatusCode as S;
    match outcome {
        Ok(reply) if method == "tools/call" => decorate_client_reply(reply, None),
        Ok(reply) => reply,
        Err(Error::Unknown(command)) => unknown_outcome(id, command),
        Err(UNRESOLVED) => failure_reply(
            id,
            invalid_field(
                "command_id",
                "the ID of one of the 32 unresolved commands, to recover it before a new command",
            ),
        ),
        Err(error) if method == "tools/call" => tool_error(
            id,
            match error {
                Error::Invalid(_) => "INVALID_INPUT",
                Error::Http(S::UNAUTHORIZED | S::FORBIDDEN) => "NOT_AUTHORIZED",
                _ => "CHECKLIST_UNAVAILABLE",
            },
            &error.to_string(),
            None,
        ),
        Err(error) => rpc_error(id, -32000, &error.to_string()),
    }
}

#[derive(Clone, Copy)]
struct Tool {
    read_only: bool,
    id_in_arguments: bool,
}

struct Pending {
    name: String,
    id_in_arguments: bool,
    intent: Digest,
    admission: Admission,
    file_scope_proof: Option<Value>,
}

/// Owned by the trusted broker. It keeps the credential and each uncertain
/// admission on the authorized channel that originated it.
pub struct Mcp {
    session: Session,
    live_session: watch::Sender<Session>,
    catalog: HashMap<String, Tool>,
    bound_project: Option<String>,
    pending: HashMap<Uuid, Pending>,
    stages: channel::StageReceipts,
    source_stages: HashMap<Uuid, channel::PendingCapture>,
    source_operations: channel::CaptureOperations,
}

impl Mcp {
    pub fn new(session: Session) -> Self {
        let (live_session, _) = watch::channel(session.clone());
        Self {
            session,
            live_session,
            catalog: HashMap::new(),
            bound_project: None,
            pending: HashMap::new(),
            stages: channel::StageReceipts::default(),
            source_stages: HashMap::new(),
            source_operations: channel::CaptureOperations::default(),
        }
    }

    pub async fn exchange(&mut self, request: Value) -> Value {
        let mut verify = async |_| Ok(None);
        self.exchange_with_dispatch(
            request,
            None,
            async |_| Ok(()),
            &mut channel::LiveBinding::new(None, &mut verify),
        )
        .await
    }

    pub(super) async fn exchange_with_dispatch(
        &mut self,
        request: Value,
        deadline: Option<Instant>,
        dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request["method"].as_str().unwrap_or("");
        if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
            return rpc_error(id, -32600, "Invalid Request");
        }
        let mut params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        if !params.is_object() || params.get("_meta").is_some_and(|meta| !meta.is_object()) {
            return rpc_error(id, -32602, "Invalid params");
        }
        let outcome = match method {
            "tools/call" => {
                self.tool((&id, &mut params), deadline, dispatch, check)
                    .await
            }
            "tools/list" => self.catalog_page(&id, &params, deadline, check).await,
            "resources/list" | "resources/read" | "ping" => {
                self.http(&id, method, &params, deadline, check).await
            }
            _ => return rpc_error(id, -32601, "Method not found"),
        };
        finish_exchange(id, method, outcome)
    }

    async fn finish_write(
        &mut self,
        id: &Value,
        params: &Value,
        command: Uuid,
        (deadline, replay): (Option<Instant>, bool),
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Value, Error> {
        let first = self
            .pending_reply(id, params, command, deadline, check)
            .await;
        let lost = first.as_ref().is_err_and(Error::uncertain);
        let reply = if lost {
            check.verify().await.map_err(|_| Error::Unknown(command))?;
            self.pending_reply(id, params, command, deadline, check)
                .await
        } else {
            first
        };
        let reply = if let Some(deadline) = deadline
            && transfer_commit::retried(params)
        {
            self.retry_attachment(reply, id, params, (command, deadline), check)
                .await
        } else {
            reply
        };
        let ended = reply.as_ref().is_ok_and(no_replay_settles);
        let reply = finalize_write_reply(reply, command, lost || replay);
        let open = matches!(&reply, Err(Error::Unknown(_)))
            || reply.as_ref().is_ok_and(leaves_command_open);
        if ended || !open {
            self.pending.remove(&command);
        }
        reply
    }

    async fn http(
        &self,
        id: &Value,
        method: &str,
        params: &Value,
        deadline: Option<Instant>,
        check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> Result<Value, Error> {
        let request = post(&self.session, id, method, params, REQUEST_TIME, deadline);
        if method == "tools/call" {
            return check.send(request).await;
        }
        check.send_read(request).await
    }
}

fn asset_replay_reply(reply: Value, replay: Option<Uuid>) -> Value {
    let code = reply["result"]["structuredContent"]["error"]["code"].as_str();
    if let Some(command) = replay
        && matches!(
            code,
            Some("FILE_ACCESS_REQUIRED" | "NOT_AUTHORIZED" | "SOURCE_CAPTURE_FAILED")
        )
    {
        return unknown_outcome(reply["id"].clone(), command);
    }
    reply
}

fn attachment_metadata_call(params: &Value) -> bool {
    params["name"] == "attachment_read"
        && params["arguments"]
            .get("representation")
            .is_none_or(|value| value == "metadata")
}
