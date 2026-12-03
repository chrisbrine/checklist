//! Checklist Streamable HTTP and broker-side tool admission.

pub mod channel;

mod catalog;
mod http;

use crate::commands::{
    Admission, Digest, Error, REQUEST_TIME, Session, known_outcome, validate_name,
};
use http::post;
use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub const PROTOCOL: &str = "2026-07-28";
const COMMAND_ID: &str = "checklist/command-id";
const COMMAND_ADMISSION: &str = "checklist/command-admission";
const WRITE_ATTEMPT: Duration = Duration::from_secs(22);
const MAX_PENDING: usize = 32;

pub fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

pub fn tool_error(id: Value, code: &str, message: &str, command: Option<Uuid>) -> Value {
    let mut data = json!({"error":{"code":code,"message":message,"details":{}}});
    if let Some(command) = command {
        data["command_id"] = json!(command);
        data["command_outcome"] = json!("unknown");
    }
    json!({"jsonrpc":"2.0", "id":id, "result":{
        "isError":true, "content":[{"type":"text","text":message}], "structuredContent":data
    }})
}

pub fn unknown_outcome(id: Value, command: Uuid) -> Value {
    tool_error(
        id,
        "COMMAND_OUTCOME_UNKNOWN",
        &format!(
            "Command {command} outcome unknown. Check its receipt or reuse this ID with the original arguments."
        ),
        Some(command),
    )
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
}

struct ToolIntent {
    name: String,
    logical_args: Map<String, Value>,
    arg_field: Option<Value>,
    prior_id: Option<Uuid>,
}

impl ToolIntent {
    fn parse(params: &mut Value) -> Result<Self, Error> {
        let name = params["name"]
            .as_str()
            .ok_or(Error::Invalid("missing tool name"))?
            .to_owned();
        validate_name(&name)?;
        if params.get("arguments").is_none() {
            params["arguments"] = json!({});
        }
        let mut logical_args = params["arguments"]
            .as_object()
            .ok_or(Error::Invalid("expected tool arguments object"))?
            .clone();
        if params["_meta"].get(COMMAND_ADMISSION).is_some() {
            return Err(Error::Invalid(
                "the trusted broker supplies command admission",
            ));
        }
        let arg_field = logical_args.remove("command_id");
        let meta_field = params["_meta"].get(COMMAND_ID);
        let arg_id = existing_id(arg_field.as_ref())?;
        let meta_id = existing_id(meta_field)?;
        if let (Some(argument), Some(meta)) = (arg_id, meta_id)
            && argument != meta
        {
            return Err(Error::Invalid("command ID fields disagree"));
        }
        Ok(Self {
            name,
            logical_args,
            arg_field,
            prior_id: arg_id.or(meta_id),
        })
    }
}

/// Owned by the trusted broker. It keeps the credential and each uncertain
/// admission on the authorized channel that originated it.
pub struct Mcp {
    session: Session,
    catalog: HashMap<String, Tool>,
    pending: HashMap<Uuid, Pending>,
}

impl Mcp {
    pub fn new(session: Session) -> Self {
        Self {
            session,
            catalog: HashMap::new(),
            pending: HashMap::new(),
        }
    }

    pub async fn exchange(&mut self, request: Value) -> Value {
        self.exchange_with_dispatch(request, None, async |_| Ok(()))
            .await
    }

    async fn exchange_with_dispatch(
        &mut self,
        request: Value,
        deadline: Option<Instant>,
        dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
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
            "tools/call" => self.tool(&id, &mut params, deadline, dispatch).await,
            "tools/list" => self.catalog_page(&id, &params, deadline).await,
            "resources/list" | "resources/read" | "ping" => {
                self.http(&id, method, &params, deadline).await
            }
            _ => return rpc_error(id, -32601, "Method not found"),
        };
        match outcome {
            Ok(reply) => reply,
            Err(Error::Unknown(command)) => unknown_outcome(id, command),
            Err(error) if method == "tools/call" => {
                let code = match error {
                    Error::Invalid(_) => "INVALID_INPUT",
                    Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
                        "NOT_AUTHORIZED"
                    }
                    _ => "CHECKLIST_UNAVAILABLE",
                };
                tool_error(id, code, &error.to_string(), None)
            }
            Err(error) => rpc_error(id, -32000, &error.to_string()),
        }
    }

    async fn tool(
        &mut self,
        id: &Value,
        params: &mut Value,
        deadline: Option<Instant>,
        dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
    ) -> Result<Value, Error> {
        let ToolIntent {
            name,
            logical_args,
            arg_field,
            prior_id,
        } = ToolIntent::parse(params)?;
        let explicit_write = prior_id.filter(|_| !channel::receipt_read(&name));
        let prior = prior_id.and_then(|command| self.pending.get(&command));
        let tool = match prior.filter(|pending| pending.name == name) {
            Some(pending) => Tool {
                read_only: false,
                id_in_arguments: pending.id_in_arguments,
            },
            None => match self.tool_spec(&name, deadline).await {
                Ok(Some(tool)) if !tool.read_only => tool,
                Ok(None) if let Some(command) = explicit_write => {
                    return Err(Error::Unknown(command));
                }
                Err(error) => return Err(explicit_write.map_or(error, Error::Unknown)),
                // Forward reads and absent names for the server's scoped decision.
                _ => {
                    dispatch(None).await?;
                    return self.http(id, "tools/call", params, deadline).await;
                }
            },
        };

        if let Some(command) = prior_id
            && !self.pending.contains_key(&command)
        {
            // A caller-selected ID may recover a receipt. Only an admission
            // minted by the server authorizes new execution.
            place_id(params, tool, arg_field, command);
            dispatch(Some(command))
                .await
                .map_err(|_| Error::Unknown(command))?;
            let reply = self.pending_reply(id, params, command, deadline).await;
            return proven_reply(reply, command);
        }

        let intent = Digest::canonical(&json!([name, logical_args]))
            .map_err(|_| Error::Invalid("invalid intent arguments"))?;
        let (command, new_pending) = self.admission(prior_id, name, intent, tool).await?;

        place_id(params, tool, arg_field, command);
        let pending = new_pending
            .as_ref()
            .unwrap_or_else(|| &self.pending[&command]);
        params["_meta"][COMMAND_ADMISSION] = json!(pending.admission.proof());
        // The shim receives the ID before an upstream attempt can commit.
        dispatch(Some(command))
            .await
            .map_err(|error| prior_id.map_or(error, Error::Unknown))?;
        if let Some(pending) = new_pending {
            self.pending.insert(command, pending);
        }

        self.finish_write(id, params, command, deadline, prior_id.is_some())
            .await
    }

    async fn admission(
        &self,
        prior_id: Option<Uuid>,
        name: String,
        intent: Digest,
        tool: Tool,
    ) -> Result<(Uuid, Option<Pending>), Error> {
        if let Some(command) = prior_id {
            if self.pending[&command].intent != intent {
                return Err(Error::Invalid(
                    "retry must use the original tool and arguments",
                ));
            }
            return Ok((command, None));
        }
        if let Some((command, _)) = self
            .pending
            .iter()
            .find(|(_, pending)| pending.intent == intent)
        {
            return Err(Error::Unknown(*command));
        }
        if self.pending.len() == MAX_PENDING {
            return Err(Error::Invalid(
                "recover an unresolved command before submitting more",
            ));
        }
        let admission = self.session.admit().await?;
        let command = admission.command_id;
        if self.pending.contains_key(&command) {
            return Err(Error::Protocol("duplicate server command admission"));
        }
        Ok((
            command,
            Some(Pending {
                name,
                id_in_arguments: tool.id_in_arguments,
                intent,
                admission,
            }),
        ))
    }

    async fn finish_write(
        &mut self,
        id: &Value,
        params: &Value,
        command: Uuid,
        deadline: Option<Instant>,
        replay: bool,
    ) -> Result<Value, Error> {
        let first = self.pending_reply(id, params, command, deadline).await;
        let lost = first.as_ref().is_err_and(Error::uncertain);
        let reply = if lost {
            self.pending_reply(id, params, command, deadline).await
        } else {
            first
        };
        let reply = if lost || replay {
            proven_reply(reply, command)
        } else {
            match reply {
                Ok(value)
                    if value["result"]["structuredContent"]["command_outcome"] == "unknown" =>
                {
                    Err(Error::Unknown(command))
                }
                reply => reply,
            }
        };
        match &reply {
            Err(Error::Unknown(_)) => {}
            Ok(value) if value["result"]["structuredContent"]["command_outcome"] == "accepted" => {}
            _ => {
                self.pending.remove(&command);
            }
        }
        reply
    }

    async fn pending_reply(
        &self,
        id: &Value,
        params: &Value,
        command: Uuid,
        deadline: Option<Instant>,
    ) -> Result<Value, Error> {
        let reply = post(
            &self.session,
            id,
            "tools/call",
            params,
            WRITE_ATTEMPT,
            deadline,
        )
        .await?;
        let result = &reply["result"];
        let data = &result["structuredContent"];
        if let Some(server_id) = data.get("command_id")
            && existing_id(Some(server_id)).ok() != Some(Some(command))
        {
            return Err(Error::Protocol("command reply has a different ID"));
        }
        if known_outcome(data, command).is_none()
            && data["command_outcome"] != "unknown"
            && result["isError"] != true
            && reply["error"]["code"] != -32602
        {
            return Err(Error::Protocol("missing command outcome"));
        }
        Ok(reply)
    }

    async fn http(
        &self,
        id: &Value,
        method: &str,
        params: &Value,
        deadline: Option<Instant>,
    ) -> Result<Value, Error> {
        post(&self.session, id, method, params, REQUEST_TIME, deadline).await
    }
}

fn place_id(params: &mut Value, tool: Tool, argument: Option<Value>, command: Uuid) {
    let old_meta = params["_meta"].get(COMMAND_ID).cloned();
    if let Some(meta) = params["_meta"].as_object_mut() {
        meta.remove(COMMAND_ID);
    }
    let args = params["arguments"]
        .as_object_mut()
        .expect("validated arguments object");
    args.remove("command_id");
    let value = argument.or(old_meta).unwrap_or_else(|| json!(command));
    if tool.id_in_arguments {
        args.insert("command_id".into(), value);
    } else {
        params["_meta"][COMMAND_ID] = value;
    }
}

fn proven_reply(reply: Result<Value, Error>, command: Uuid) -> Result<Value, Error> {
    match reply {
        Ok(value) if known_outcome(&value["result"]["structuredContent"], command).is_some() => {
            Ok(value)
        }
        _ => Err(Error::Unknown(command)),
    }
}

fn existing_id(id: Option<&Value>) -> Result<Option<Uuid>, Error> {
    id.map(|id| {
        id.as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(Error::Invalid("invalid command UUID"))
    })
    .transpose()
}
