use super::super::{Mcp, rpc_error, tool_error, unknown_outcome};
use super::{
    StagedFile,
    local_asset::Asset,
    requested_write_id, setup_result,
    source_upload::{SourceObject, StagedCapture, UploadedSource, prepare_source_upload, send_put},
};
use crate::commands::{Admission, BrokerBinding, CommandRequest, Error, Session, known_outcome};
use checklist_domain::identity::{capability_allows, identifier_valid};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Duration};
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
const REPLAY_WINDOW: Duration = Duration::from_secs(5 * 60);
const RESTART_REQUIRED: &str = "SOURCE_CAPTURE_RESTART_REQUIRED";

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
    let now = Instant::now();
    mcp.source_stages
        .retain(|_, pending| pending.expires_at > now);
    let command = if let Some(command) = replay {
        let pending = mcp
            .source_stages
            .get(&command)
            .ok_or(Error::Unknown(command))?;
        if pending.selection != selection {
            return Err(refusal("INVALID_INPUT"));
        }
        dispatch(Some(command)).await?;
        command
    } else {
        start_source(mcp, source, selection, deadline, (dispatch, check)).await?
    };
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
    match result {
        Err(CaptureFailure::InFlight(_)) => Err(CaptureFailure::InFlight(command)),
        Err(CaptureFailure::Upstream(Error::Unknown(_))) => Err(Error::Unknown(command).into()),
        Ok(reply) if known_outcome(&reply, command) == Some("accepted") => {
            Err(Error::Unknown(command).into())
        }
        settled => {
            mcp.source_stages.remove(&command);
            settled.and_then(|reply| registration_receipt(reply, command))
        }
    }
}

pub(in crate::commands::mcp) struct PendingCapture {
    selection: SourceSelection,
    registration: Admission,
    upload: UploadedSource,
    signed: Option<CommandRequest>,
    expires_at: Instant,
}

fn registration_receipt(reply: Value, command: Uuid) -> Result<Value, CaptureFailure> {
    match known_outcome(&reply, command) {
        Some("succeeded" | "committed") => Ok(reply),
        Some("failed" | "rejected") if reply["error"]["code"] == "SOURCE_ATTESTATION_REFUSED" => {
            // The journal hashes the full signed body. A new signature changes that intent.
            Err(refusal(RESTART_REQUIRED))
        }
        _ => Err(receipt_failure(&reply, "SOURCE_REGISTRATION_REFUSED")),
    }
}

async fn start_source(
    mcp: &mut Mcp,
    source: &Arc<dyn SourceCapture>,
    selection: SourceSelection,
    deadline: Instant,
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Uuid, CaptureFailure> {
    if mcp.source_stages.len() >= super::super::MAX_PENDING {
        return Err(refusal("SOURCE_CAPTURE_REPLAY_REQUIRED"));
    }
    let capture = Arc::clone(source);
    let paths = selection.additional_paths.clone();
    let staged = tokio::task::spawn_blocking(move || {
        let (file, details) = capture.stage(&paths, deadline).map_err(stage_failure)?;
        StagedCapture::from_file(file, details)
    })
    .await
    .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))??;

    let session = &mcp.session;
    let registration = check.send(session.admit()).await?;
    let command = registration.command_id;
    // Announce the receipt ID before the first write.
    dispatch(Some(command)).await?;
    let (upload, put) = prepare_source_upload(
        session,
        &selection.project_id,
        &selection.task_id,
        staged,
        check,
    )
    .await?;
    let pending = PendingCapture {
        selection,
        registration,
        upload,
        signed: None,
        expires_at: Instant::now() + REPLAY_WINDOW,
    };
    // A deadline can drop this future while PUT waits for the edge response.
    mcp.source_stages.insert(command, pending);
    match send_put(put, "SOURCE_UPLOAD_REFUSED", check).await {
        Ok(()) => Ok(command),
        Err(CaptureFailure::Upstream(error)) if error.uncertain() => {
            Err(Error::Unknown(command).into())
        }
        Err(CaptureFailure::PutRefused(_, status)) if status.is_server_error() => {
            Err(Error::Unknown(command).into())
        }
        Err(failure) => {
            mcp.source_stages.remove(&command);
            Err(failure)
        }
    }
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
        .send(request.send(session, "source_capture_register", &pending.registration))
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
