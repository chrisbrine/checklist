use super::super::{Mcp, rpc_error, tool_error, unknown_outcome};
use super::{
    local_asset::Asset,
    requested_write_id,
    source_operation::{self, Operation},
    source_upload::{SourceObject, UploadedSource},
};
use crate::commands::{Admission, BrokerBinding, CommandRequest, Error, Session, known_outcome};
use checklist_client_transport::mcp::setup_result;
use checklist_domain::identity::{capability_allows, identifier_valid};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) mod execution;
mod host;
pub use host::{ChannelOptions, SourceCapture};

const SOURCE_TOOL: &str = "work_source_capture";
pub(super) const REPLAY_WINDOW: Duration = Duration::from_secs(5 * 60);
const RESTART_REQUIRED: &str = "SOURCE_CAPTURE_RESTART_REQUIRED";

pub(super) fn source_enabled(binding: &BrokerBinding, source: &dyn SourceCapture) -> bool {
    binding.subagent.is_none()
        && binding.parent_session.is_none()
        && binding.roles.contains("worker")
        && ["work_submit", "attachment_add", "task_get"]
            .into_iter()
            .all(|capability| capability_allows(&binding.capabilities, capability, true))
        && matches!(
            (binding.provider.as_str(), binding.binding_scope.as_str()),
            ("codex", "codex_cli" | "codex_container")
                | ("claude", "claude_cli" | "claude_container")
        )
        && source.git_capture_available()
}

pub(super) fn source_refresh_needed(request: &Value, refresh_at: Instant) -> bool {
    request["method"] == "tools/call"
        && request["params"]["name"] == SOURCE_TOOL
        && refresh_at <= Instant::now() + source_operation::CAPTURE_BUDGET + Duration::from_secs(46)
        && parse_selection(request, &request["id"]).is_ok_and(|(_, replay)| replay.is_none())
}

pub(super) async fn broker_exchange(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    request: Value,
    deadline: Instant,
    dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
) -> Value {
    let source = check.source;
    let params = &request["params"];
    if let Some(asset) = Asset::local_call(&request) {
        let replay = source.and(requested_write_id(&request));
        let reply = asset
            .exchange(mcp, binding, check, request, (deadline, dispatch))
            .await;
        return super::super::asset_replay_reply(reply, replay);
    }
    if request["method"] == "tools/call"
        && let Some(source) = source.filter(|source| source_enabled(binding, source.as_ref()))
    {
        if params["name"] == SOURCE_TOOL {
            return source_exchange(mcp, binding, source, &request, deadline, (dispatch, check))
                .await;
        }
        if let Some(reply) = source_operation::read(mcp, &request, deadline, check).await {
            return reply;
        }
    }
    let first_tool_page = request["method"] == "tools/list" && params.get("cursor").is_none();
    let mut reply = mcp
        .exchange_with_dispatch(request, Some(deadline), dispatch, check)
        .await;
    check.lost |= remote_denial(&reply);
    if first_tool_page
        && let Some(tools) = reply["result"]["tools"].as_array_mut()
        && source.is_some_and(|source| source_enabled(binding, source.as_ref()))
    {
        tools.push(source_tool());
    }
    reply
}

pub(super) fn source_tool() -> Value {
    json!({
            "name":SOURCE_TOOL,
            "description":"Capture the enrolled Git workspace for the current implementation attempt. If accepted, use operation_wait with the returned ID on this broker.",
            "inputSchema":{"type":"object","additionalProperties":false,
                "required":["project_id","task_id","attempt_id","ticket_revision","attempt_revision"],
                "properties":{
                    "project_id":{"type":"string"},
                    "task_id":{"type":"string"},
                    "attempt_id":{"type":"string","format":"uuid"},
                    "ticket_revision":{"type":"integer","minimum":1},
                    "attempt_revision":{"type":"integer","minimum":1},
                    "additional_paths":{"type":"array","items":{"type":"string"}}
                }
            },
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":false}
    })
}

fn remote_denial(reply: &Value) -> bool {
    let denied = reply["result"]["structuredContent"]["error"]["code"] == "NOT_AUTHORIZED";
    let rpc_denial = reply["error"]["code"] == -32000
        && [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN]
            .iter()
            .any(|status| reply["error"]["message"] == Error::Http(*status).to_string());
    denied || rpc_denial
}

async fn source_exchange(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    request: &Value,
    deadline: Instant,
    (dispatch, verify): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Value {
    let id = request["id"].clone();
    let capture = match parse_selection(request, &id) {
        Ok(capture) => capture,
        Err(error) => return error,
    };
    let (selection, replay) = capture;
    let result = if let Some(command) = replay {
        replay_source(
            mcp,
            binding,
            selection,
            (command, deadline),
            (dispatch, verify),
        )
        .await
    } else {
        begin_source(
            mcp,
            binding,
            selection,
            (deadline, source),
            (dispatch, verify),
        )
        .await
    };
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(failure) => failure_reply(id, failure),
    }
}

fn parse_selection(request: &Value, id: &Value) -> Result<(SourceSelection, Option<Uuid>), Value> {
    let params = &request["params"];
    let invalid_input = |message| tool_error(id.clone(), "INVALID_INPUT", message, None);
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Err(rpc_error(id.clone(), -32600, "Invalid Request"));
    }
    let meta = &params["_meta"];
    if params.get("_meta").is_some_and(|meta| !meta.is_object()) {
        return Err(rpc_error(id.clone(), -32602, "Invalid params"));
    }
    if meta.get(super::super::COMMAND_ADMISSION).is_some() {
        return Err(invalid_input("The broker supplies admission."));
    }
    let replay = requested_write_id(request);
    if replay.is_none() && meta.get(super::super::COMMAND_ID).is_some() {
        return Err(invalid_input("Invalid command ID."));
    }
    let attempt = params["arguments"]["attempt_id"].as_str().and_then(|id| {
        crate::commands::canonical_id(id)
            .ok()
            .filter(|id| !id.is_nil())
    });
    if attempt.is_none() {
        return Err(invalid_input(
            "Invalid attempt ID. Use the UUID from the claim.",
        ));
    }
    serde_json::from_value::<SourceSelection>(params["arguments"].clone())
        .ok()
        .filter(SourceSelection::valid)
        .map(|selection| (selection, replay))
        .ok_or_else(|| invalid_input("Invalid source selection."))
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceSelection {
    pub(super) project_id: String,
    task_id: String,
    attempt_id: String,
    ticket_revision: i64,
    attempt_revision: i64,
    #[serde(default)]
    additional_paths: Vec<String>,
}

impl SourceSelection {
    fn valid(&self) -> bool {
        self.ticket_revision > 0
            && self.attempt_revision > 0
            && [&self.project_id, &self.task_id]
                .into_iter()
                .all(|id| identifier_valid(id))
    }
}

pub(super) enum CaptureFailure {
    Refused(String),
    PutRefused(&'static str, StatusCode),
    InFlight(Uuid),
    Upstream(Error),
}

impl From<Error> for CaptureFailure {
    fn from(error: Error) -> Self {
        Self::Upstream(error)
    }
}

pub(super) fn refusal(code: &str) -> CaptureFailure {
    CaptureFailure::Refused(code.into())
}

pub(super) fn failure_reply(id: Value, failure: CaptureFailure) -> Value {
    match failure {
        CaptureFailure::Refused(code) => {
            let message = match code.as_str() {
                "ICON_DIMENSIONS" => "Choose an image with 1 to 4,096 pixels per edge.",
                "ICON_ANIMATED" => "Choose a still image.",
                "ICON_FORMAT_UNSUPPORTED" => "Choose a PNG, JPEG or WebP image.",
                "ICON_INVALID_IMAGE" => "The image is incomplete or cannot be decoded.",
                RESTART_REQUIRED => {
                    "The server refused the source proof. Run a fresh capture without the old command ID."
                }
                _ => &code,
            };
            tool_error(id, &code, message, None)
        }
        CaptureFailure::PutRefused(code, status) => {
            let status = status.as_u16();
            let message = format!("{code}. The object transfer returned HTTP {status}.");
            let mut reply = tool_error(id, code, &message, None);
            reply["result"]["structuredContent"]["error"]["http_status"] = json!(status);
            reply
        }
        CaptureFailure::InFlight(command) => tool_error(
            id,
            super::super::transfer_commit::IN_FLIGHT,
            "The object transfer is still active. Replay this command ID with the original source selection.",
            Some(command),
        ),
        CaptureFailure::Upstream(Error::Unknown(command)) => unknown_outcome(id, command),
        CaptureFailure::Upstream(Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
            tool_error(id, "NOT_AUTHORIZED", "NOT_AUTHORIZED", None)
        }
        CaptureFailure::Upstream(_) => {
            tool_error(id, "CHECKLIST_UNAVAILABLE", "CHECKLIST_UNAVAILABLE", None)
        }
    }
}

pub(super) fn stage_failure(error: io::Error) -> CaptureFailure {
    let code = error.to_string();
    refusal(if short_code(&code) {
        &code
    } else {
        "SOURCE_CAPTURE_FAILED"
    })
}

async fn replay_source(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    selection: SourceSelection,
    (command, deadline): (Uuid, Instant),
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    check.verify().await?;
    mcp.source_operations.prune(&mut mcp.source_stages);
    if let Some(operation) = mcp.source_operations.get(command) {
        if operation.selection != selection {
            return Err(refusal("OPERATION_NOT_FOUND"));
        }
        dispatch(Some(command)).await?;
        let result = mcp
            .source_operations
            .wait(command, deadline, &mut mcp.source_stages)
            .await;
        if !mcp.source_stages.contains_key(&command) {
            source_operation::authorize_result(&mcp.session, command, &selection, &result, check)
                .await?;
            return Ok(result);
        }
        return resume_source(mcp, binding, command, deadline, check).await;
    }
    let pending = mcp
        .source_stages
        .get(&command)
        .ok_or(Error::Unknown(command))?;
    if pending.selection != selection {
        return Err(refusal("INVALID_INPUT"));
    }
    dispatch(Some(command)).await?;
    resume_source(mcp, binding, command, deadline, check).await
}

async fn resume_source(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    command: Uuid,
    deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let source = check.source.expect("source replay host");
    let pending = mcp
        .source_stages
        .get_mut(&command)
        .expect("pending source capture");
    let result = register_source(
        &mcp.session,
        binding,
        source.as_ref(),
        pending,
        deadline,
        check,
    )
    .await;
    let result = settled_result(result, command);
    if !retryable(&result) {
        mcp.source_stages.remove(&command);
    }
    let result = result_content(result);
    mcp.source_operations.update(command, &result);
    Ok(result)
}

fn settled_result(
    result: Result<Value, CaptureFailure>,
    command: Uuid,
) -> Result<Value, CaptureFailure> {
    match result {
        Err(CaptureFailure::InFlight(_)) => Err(CaptureFailure::InFlight(command)),
        Err(CaptureFailure::Upstream(Error::Unknown(_))) => Err(Error::Unknown(command).into()),
        Ok(reply) if known_outcome(&reply, command) == Some("accepted") => {
            Err(Error::Unknown(command).into())
        }
        settled => settled.and_then(|reply| execution::registration_receipt(reply, command)),
    }
}

pub(super) fn result_content(result: Result<Value, CaptureFailure>) -> Value {
    match result {
        Ok(reply) => setup_result(reply),
        Err(failure) => failure_reply(Value::Null, failure)["result"].take(),
    }
}

fn retryable(result: &Result<Value, CaptureFailure>) -> bool {
    matches!(
        result,
        Err(CaptureFailure::InFlight(_) | CaptureFailure::Upstream(Error::Unknown(_)))
    )
}

pub(in crate::commands::mcp) struct PendingCapture {
    selection: SourceSelection,
    registration: Admission,
    upload: UploadedSource,
    signed: Option<CommandRequest>,
    pub(super) expires_at: Instant,
}

async fn begin_source(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    selection: SourceSelection,
    (deadline, source): (Instant, &Arc<dyn SourceCapture>),
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    selection.check_attempt(&mcp.session, check).await?;
    mcp.source_operations.prune(&mut mcp.source_stages);
    if mcp.source_operations.busy() {
        return Err(refusal("SOURCE_CAPTURE_IN_PROGRESS"));
    }
    if !mcp
        .source_operations
        .make_room(&mut mcp.source_stages)
        .await
    {
        return Err(refusal("SOURCE_CAPTURE_REPLAY_REQUIRED"));
    }
    let registration = check.send(mcp.session.admit()).await?;
    let command = registration.command_id;
    dispatch(Some(command)).await?;
    let operation = Operation::start(
        &mcp.session,
        binding,
        source,
        selection.clone(),
        registration,
    );
    mcp.source_operations.insert(command, operation);
    let result = mcp
        .source_operations
        .wait(command, deadline, &mut mcp.source_stages)
        .await;
    source_operation::authorize_result(&mcp.session, command, &selection, &result, check).await?;
    Ok(result)
}

async fn register_source(
    session: &Session,
    binding: &BrokerBinding,
    source: &dyn SourceCapture,
    pending: &mut PendingCapture,
    deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    if pending.signed.is_none() {
        // Commit checks the edge admission and stored object before publication.
        // A replay keeps the original reservation and cannot send another PUT.
        let object = pending
            .upload
            .publish(session, &pending.selection.project_id, deadline, check)
            .await?;
        check.verify().await?;
        // The server uses the signed body to identify the original intent.
        pending.signed = Some(sign_registration(binding, source, pending, object)?);
    }
    let request = pending.signed.as_ref().expect("signed source registration");
    check
        .send(session.send_command("source_capture_register", request, &pending.registration))
        .await
        .map_err(Into::into)
}

fn sign_registration(
    binding: &BrokerBinding,
    source: &dyn SourceCapture,
    pending: &PendingCapture,
    object: SourceObject,
) -> Result<CommandRequest, CaptureFailure> {
    let selection = &pending.selection;
    let project = &selection.project_id;
    let registration = &pending.registration;
    let report = json!({
        "task_id":selection.task_id,"attempt_id":selection.attempt_id,
        "ticket_revision":selection.ticket_revision,"attempt_revision":selection.attempt_revision,
        "workspace_id":binding.workspace_id,"root_fingerprint":binding.root_fingerprint,
        "object_id":object.id,"object_version":object.version,"capture":pending.upload.details
    });
    let mut args = source
        .sign(
            project,
            registration.command_id,
            registration.proof(),
            report,
        )
        .map_err(|_| refusal("SOURCE_ATTESTATION_REFUSED"))?;
    args["project_id"] = json!(project);
    Ok(CommandRequest::new(args, false))
}

pub(super) fn receipt_failure(reply: &Value, fallback: &str) -> CaptureFailure {
    let code = reply["error"]["code"]
        .as_str()
        .filter(|code| !code.is_empty() && short_code(code));
    refusal(code.unwrap_or(fallback))
}

fn short_code(code: &str) -> bool {
    let valid = |byte: u8| byte.is_ascii_uppercase() || byte == b'_';
    code.len() <= 64 && code.bytes().all(valid)
}

#[cfg(test)]
mod tests;
