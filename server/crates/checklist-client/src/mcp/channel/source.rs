use super::super::{Mcp, rpc_error, tool_error, unknown_outcome};
use super::{
    StagedFile,
    local_asset::Asset,
    requested_write_id, setup_result,
    source_upload::{StagedCapture, upload_source},
};
use crate::commands::{BrokerBinding, Error, Session};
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
    mcp: &Mcp,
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
    let selection = match parse_selection(request, &id) {
        Ok(selection) => selection,
        Err(error) => return error,
    };
    match capture_source(
        &mcp.session,
        binding,
        source,
        selection,
        deadline,
        (dispatch, verify),
    )
    .await
    {
        Ok(reply) => json!({"jsonrpc":"2.0","id":id,"result":setup_result(reply)}),
        Err(CaptureFailure::Upstream(Error::Unknown(command))) => unknown_outcome(id, command),
        Err(failure) => {
            let code = match &failure {
                CaptureFailure::Refused(code) => code,
                CaptureFailure::Upstream(Error::Http(
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN,
                )) => "NOT_AUTHORIZED",
                CaptureFailure::Upstream(_) => "CHECKLIST_UNAVAILABLE",
            };
            tool_error(id, code, code, None)
        }
    }
}

fn parse_selection(request: &Value, id: &Value) -> Result<SourceSelection, Value> {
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
    if let Some(command) = requested_write_id(request) {
        return Err(unknown_outcome(id.clone(), command));
    }
    if meta.get(super::super::COMMAND_ID).is_some() {
        return Err(invalid_input("Invalid command ID."));
    }
    serde_json::from_value::<SourceSelection>(params["arguments"].clone())
        .ok()
        .filter(SourceSelection::valid)
        .ok_or_else(|| invalid_input("Invalid source selection."))
}

#[derive(Deserialize)]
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

pub(super) fn stage_failure(error: io::Error) -> CaptureFailure {
    let code = error.to_string();
    refusal(if short_code(&code) {
        &code
    } else {
        "SOURCE_CAPTURE_FAILED"
    })
}

async fn capture_source(
    session: &Session,
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    selection: SourceSelection,
    deadline: Instant,
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    check.verify().await?;
    let capture = Arc::clone(source);
    let paths = selection.additional_paths;
    let staged = tokio::task::spawn_blocking(move || {
        let (file, details) = capture.stage(&paths, deadline).map_err(stage_failure)?;
        StagedCapture::from_file(file, details)
    })
    .await
    .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))??;

    let admission = check.send(session.admit()).await?;
    let command = admission.command_id;
    // Announce the receipt ID before the first write.
    dispatch(Some(command)).await?;
    let project = &selection.project_id;
    let (object, details) = upload_source(
        session,
        project,
        &selection.task_id,
        staged,
        deadline,
        check,
    )
    .await?;
    check.verify().await?;
    let report = json!({
        "task_id":selection.task_id,"attempt_id":selection.attempt_id,
        "ticket_revision":selection.ticket_revision,"attempt_revision":selection.attempt_revision,
        "workspace_id":binding.workspace_id,"root_fingerprint":binding.root_fingerprint,
        "object_id":object.id,"object_version":object.version,"capture":details
    });
    let mut args = source
        .sign(project, command, admission.proof(), report)
        .map_err(|_| refusal("SOURCE_ATTESTATION_REFUSED"))?;
    args["project_id"] = json!(project);
    let pending = crate::commands::PendingCommand {
        session,
        admission,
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
