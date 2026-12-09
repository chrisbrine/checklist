use super::super::{Mcp, rpc_error, tool_error, unknown_outcome};
use super::{
    StagedFile,
    local_asset::Asset,
    requested_write_id, setup_result,
    source_upload::{SourceObject, StagedCapture, UploadedSource, upload_source},
};
use crate::commands::{Admission, BrokerBinding, Error, Session};
use checklist_domain::identity::{capability_allows, identifier_valid};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, atomic::AtomicBool},
};
use tokio::time::Instant;
use uuid::Uuid;

/// File and Git capture from the broker's proved local workspace.
pub trait SourceCapture: Send + Sync + 'static {
    fn git_capture_available(&self) -> bool {
        true
    }
    fn stage(&self, _paths: &[String], _deadline: Instant) -> io::Result<(StagedFile, Value)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    /// Additional local workspace check when the supervisor callback cannot
    /// perform it. The callback always verifies the pinned native binding.
    fn verify_launch(&self) -> io::Result<()> {
        Ok(())
    }
    /// Verify any host-authored metadata needed by this native channel.
    fn verify_native_request(&self, _method: &str, _frame: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn sign(
        &self,
        _project: &str,
        _command: Uuid,
        _proof: &str,
        _report: Value,
    ) -> io::Result<Value> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
    fn stage_file(
        &self,
        _path: &str,
        _limit: u64,
        _deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        Err(io::Error::other("FILE_ACCESS_REQUIRED"))
    }
}

pub struct ChannelOptions<'a> {
    pub verified_workspace: Option<&'a str>,
    pub source: Option<Arc<dyn SourceCapture>>,
}

const SOURCE_TOOL: &str = "work_source_capture";

pub(super) fn source_enabled(binding: &BrokerBinding, source: &dyn SourceCapture) -> bool {
    binding.subagent.is_none()
        && binding.parent_session.is_none()
        && binding.roles.contains("worker")
        && capability_allows(&binding.capabilities, "work_submit", true)
        && capability_allows(&binding.capabilities, "attachment_add", true)
        && matches!(
            (binding.provider.as_str(), binding.binding_scope.as_str()),
            ("codex", "codex_cli" | "codex_container")
                | ("claude", "claude_cli" | "claude_container")
        )
        && source.git_capture_available()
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
        && params["name"] == SOURCE_TOOL
        && let Some(source) = source.filter(|source| source_enabled(binding, source.as_ref()))
    {
        return source_exchange(mcp, binding, source, &request, deadline, (dispatch, check)).await;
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
            "description":"Capture the enrolled Git workspace for the current implementation attempt.",
            "inputSchema":{"type":"object","additionalProperties":false,
                "required":["project_id","task_id","attempt_id","ticket_revision","attempt_revision"],
                "properties":{
                    "project_id":{"type":"string"},
                    "task_id":{"type":"string"},
                    "attempt_id":{"type":"string"},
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
    match capture_source(mcp, binding, source, capture, deadline, (dispatch, verify)).await {
        Ok(reply) => json!({"jsonrpc":"2.0","id":id,"result":setup_result(reply)}),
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
    serde_json::from_value::<SourceSelection>(params["arguments"].clone())
        .ok()
        .filter(SourceSelection::valid)
        .map(|selection| (selection, replay))
        .ok_or_else(|| invalid_input("Invalid source selection."))
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SourceSelection {
    project_id: String,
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
            && [&self.project_id, &self.task_id, &self.attempt_id]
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

async fn capture_source(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    (selection, replay): (SourceSelection, Option<Uuid>),
    deadline: Instant,
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    check.verify().await?;
    let session = &mcp.session;
    let command = if let Some(command) = replay {
        let pending = mcp
            .source_stages
            .get(&command)
            .ok_or(Error::Unknown(command))?;
        if pending.selection != selection {
            return Err(refusal("INVALID_INPUT"));
        }
        dispatch(Some(pending.registration.command_id)).await?;
        command
    } else {
        if mcp.source_stages.len() >= super::super::MAX_PENDING {
            return Err(refusal("SOURCE_CAPTURE_REPLAY_REQUIRED"));
        }
        let pending = stage_source(session, source, selection, deadline, (dispatch, check)).await?;
        let command = pending.upload.commit.id();
        mcp.source_stages.insert(command, pending);
        command
    };
    let pending = &mcp.source_stages[&command];
    let published = match pending
        .upload
        .publish(session, &pending.selection.project_id, deadline, check)
        .await
    {
        Err(
            failure @ (CaptureFailure::InFlight(_) | CaptureFailure::Upstream(Error::Unknown(_))),
        ) => {
            return Err(failure);
        }
        result => result,
    };
    let pending = mcp
        .source_stages
        .remove(&command)
        .expect("pending source capture");
    register_source(
        session,
        binding,
        source.as_ref(),
        pending,
        published?,
        check,
    )
    .await
}

pub(in crate::commands::mcp) struct PendingCapture {
    selection: SourceSelection,
    registration: Admission,
    upload: UploadedSource,
}

async fn stage_source(
    session: &Session,
    source: &Arc<dyn SourceCapture>,
    selection: SourceSelection,
    deadline: Instant,
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<PendingCapture, CaptureFailure> {
    let capture = Arc::clone(source);
    let paths = selection.additional_paths.clone();
    let staged = tokio::task::spawn_blocking(move || {
        let (file, details) = capture.stage(&paths, deadline).map_err(stage_failure)?;
        StagedCapture::from_file(file, details)
    })
    .await
    .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))??;

    let registration = check.send(session.admit()).await?;
    // Announce the receipt ID before the first write.
    dispatch(Some(registration.command_id)).await?;
    let upload = upload_source(
        session,
        &selection.project_id,
        &selection.task_id,
        staged,
        check,
    )
    .await?;
    Ok(PendingCapture {
        selection,
        registration,
        upload,
    })
}

async fn register_source(
    session: &Session,
    binding: &BrokerBinding,
    source: &dyn SourceCapture,
    pending: PendingCapture,
    object: SourceObject,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    check.verify().await?;
    let PendingCapture {
        selection,
        registration,
        upload,
    } = pending;
    let command = registration.command_id;
    let project = &selection.project_id;
    let report = json!({
        "task_id":selection.task_id,"attempt_id":selection.attempt_id,
        "ticket_revision":selection.ticket_revision,"attempt_revision":selection.attempt_revision,
        "workspace_id":binding.workspace_id,"root_fingerprint":binding.root_fingerprint,
        "object_id":object.id,"object_version":object.version,"capture":upload.details
    });
    let mut args = source
        .sign(project, command, registration.proof(), report)
        .map_err(|_| refusal("SOURCE_ATTESTATION_REFUSED"))?;
    args["project_id"] = json!(project);
    let pending = crate::commands::PendingCommand {
        session,
        admission: registration,
        name: "source_capture_register".into(),
        args,
        id_in_body: false,
        sent: AtomicBool::new(false),
    };
    let reply = check.send(pending.send()).await?;
    match crate::commands::known_outcome(&reply, command) {
        Some("succeeded" | "committed") => Ok(reply),
        _ => Err(receipt_failure(&reply, "SOURCE_REGISTRATION_REFUSED")),
    }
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
