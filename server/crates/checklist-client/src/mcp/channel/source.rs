use super::super::{Mcp, rpc_error, tool_error, unknown_outcome};
use super::{SourceCapture, requested_write_id, setup_result, source_upload::StagedCapture};
use crate::commands::{BrokerBinding, Digest, Error, Session};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::identity::identifier_valid;
use reqwest::{Method, RequestBuilder, StatusCode, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, atomic::AtomicBool},
};
use tokio::time::Instant;
use uuid::Uuid;

const SOURCE_TOOL: &str = "work_source_capture";

pub(super) fn source_enabled(binding: &BrokerBinding) -> bool {
    binding.subagent.is_none()
        && binding.parent_session.is_none()
        && binding.roles.contains("worker")
        && binding.capabilities.contains("work_submit")
        && binding.capabilities.contains("attachment_add")
        && matches!(
            (binding.provider.as_str(), binding.binding_scope.as_str()),
            ("codex", "codex_cli") | ("claude", "claude_cli")
        )
}

pub(super) async fn broker_exchange(
    mcp: &mut Mcp,
    binding: &BrokerBinding,
    source: Option<&Arc<dyn SourceCapture>>,
    request: Value,
    deadline: Instant,
    dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
) -> Value {
    let params = &request["params"];
    if let Some(source) = source
        && request["method"] == "tools/call"
        && params["name"] == SOURCE_TOOL
    {
        return source_exchange(mcp, binding, source, &request, deadline, dispatch).await;
    }
    let first_tool_page = request["method"] == "tools/list" && params.get("cursor").is_none();
    let mut reply = mcp
        .exchange_with_dispatch(request, Some(deadline), dispatch)
        .await;
    if source.is_some()
        && first_tool_page
        && let Some(tools) = reply["result"]["tools"].as_array_mut()
    {
        tools.push(json!({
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
        }));
    }
    reply
}

async fn source_exchange(
    mcp: &Mcp,
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    request: &Value,
    deadline: Instant,
    dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
) -> Value {
    let id = request["id"].clone();
    let selection = match parse_selection(request, &id) {
        Ok(selection) => selection,
        Err(error) => return error,
    };
    match capture_source(&mcp.session, binding, source, selection, deadline, dispatch).await {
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
    if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Err(rpc_error(id.clone(), -32600, "Invalid Request"));
    }
    if params.get("_meta").is_some_and(|meta| !meta.is_object()) {
        return Err(rpc_error(id.clone(), -32602, "Invalid params"));
    }
    if params["_meta"]
        .get(super::super::COMMAND_ADMISSION)
        .is_some()
    {
        return Err(tool_error(
            id.clone(),
            "INVALID_INPUT",
            "The broker supplies admission.",
            None,
        ));
    }
    if let Some(command) = requested_write_id(request) {
        return Err(unknown_outcome(id.clone(), command));
    }
    if params["_meta"].get(super::super::COMMAND_ID).is_some() {
        return Err(tool_error(
            id.clone(),
            "INVALID_INPUT",
            "Invalid command ID.",
            None,
        ));
    }
    let Ok(selection) = serde_json::from_value::<SourceSelection>(params["arguments"].clone())
    else {
        return Err(tool_error(
            id.clone(),
            "INVALID_INPUT",
            "Invalid source selection.",
            None,
        ));
    };
    if !selection.valid() {
        return Err(tool_error(
            id.clone(),
            "INVALID_INPUT",
            "Invalid source selection.",
            None,
        ));
    }
    Ok(selection)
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
    if code.len() <= 64 && code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
        refusal(&code)
    } else {
        refusal("SOURCE_CAPTURE_FAILED")
    }
}

async fn capture_source(
    session: &Session,
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    selection: SourceSelection,
    deadline: Instant,
    dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
) -> Result<Value, CaptureFailure> {
    let capture = Arc::clone(source);
    let SourceSelection {
        project_id,
        task_id,
        attempt_id,
        ticket_revision,
        attempt_revision,
        additional_paths,
    } = selection;
    let staged = tokio::task::spawn_blocking(move || {
        let (file, details) = capture
            .stage(&additional_paths, deadline)
            .map_err(stage_failure)?;
        StagedCapture::from_file(file, details)
    })
    .await
    .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))??;

    let verify = || {
        source
            .verify_launch()
            .map_err(|_| refusal("LAUNCH_CHANGED"))
    };
    verify()?;
    let admission = session.admit().await?;
    let command = admission.command_id;
    // Announce the registration admission before the first write. If the
    // connection drops later, this ID is safe to use for receipt lookup.
    dispatch(Some(command)).await?;
    verify()?;
    let (object, details) =
        upload_source(session, &project_id, &task_id, staged, deadline, verify).await?;
    let report = json!({
        "task_id":task_id,"attempt_id":attempt_id,"ticket_revision":ticket_revision,
        "attempt_revision":attempt_revision,"workspace_id":binding.workspace_id,
        "root_fingerprint":binding.root_fingerprint,"object_id":object.id,
        "object_version":object.version,"capture":details
    });
    verify()?;
    let mut args = source
        .sign(&project_id, command, admission.proof(), report)
        .map_err(|_| refusal("SOURCE_ATTESTATION_REFUSED"))?;
    args["project_id"] = json!(project_id);
    let pending = crate::commands::PendingCommand {
        session,
        admission,
        name: "source_capture_register".into(),
        args,
        id_in_body: false,
        sent: AtomicBool::new(false),
    };
    verify()?;
    let reply = pending.send().await?;
    match crate::commands::known_outcome(&reply, command) {
        Some("succeeded" | "committed") => Ok(reply),
        _ => Err(receipt_failure(&reply, "SOURCE_REGISTRATION_REFUSED")),
    }
}

#[derive(Deserialize, PartialEq)]
struct SourceObject {
    #[serde(rename = "object_id")]
    id: Uuid,
    #[serde(rename = "object_version")]
    version: i64,
    size: u64,
    sha256: Digest,
}

async fn upload_source(
    session: &Session,
    project: &str,
    task: &str,
    staged: StagedCapture,
    deadline: Instant,
    verify_launch: impl Fn() -> Result<(), CaptureFailure>,
) -> Result<(SourceObject, Value), CaptureFailure> {
    let path = ["v1", "projects", project, "uploads"];
    let size = staged.size;
    let reserve = upload_command(session, &path, json!({
        "task_id":task,"kind":"source_capture","name":"source.archive","size":size,"sha256":staged.digest
    })).await?;
    if reserve["command_outcome"] != "succeeded" {
        return Err(receipt_failure(&reserve, "SOURCE_UPLOAD_REFUSED"));
    }
    let data = &reserve["data"];
    let object: SourceObject =
        serde_json::from_value(data.clone()).map_err(|_| refusal("SOURCE_UPLOAD_REFUSED"))?;
    if object.size != size
        || object.sha256 != staged.digest
        || object.version != 1
        || object.id.is_nil()
    {
        return Err(refusal("SOURCE_UPLOAD_REFUSED"));
    }
    let upload_id = data["upload_id"]
        .as_str()
        .filter(|id| crate::commands::canonical_id(id).is_ok())
        .ok_or_else(|| refusal("SOURCE_UPLOAD_REFUSED"))?;
    let request = transfer_request(session, &data["transfer"], size, object.sha256)?;
    let (put, details) = staged.into_upload(request);
    verify_launch()?;
    if !crate::commands::send(put).await?.status().is_success() {
        return Err(refusal("SOURCE_UPLOAD_REFUSED"));
    }

    verify_launch()?;
    let path = ["v1", "projects", project, "uploads", upload_id, "commit"];
    let mut commit = upload_command(session, &path, json!({})).await?;
    if commit["command_outcome"] == "accepted" {
        let operation = commit["operation_id"]
            .as_str()
            .filter(|id| crate::commands::canonical_id(id).is_ok())
            .ok_or_else(|| refusal("SOURCE_UPLOAD_REFUSED"))?;
        let wait = deadline.saturating_duration_since(Instant::now());
        let terminal = session
            .operation(operation, Some(project), Some(wait))
            .await?;
        if terminal["command_id"] != commit["command_id"] {
            return Err(refusal("SOURCE_UPLOAD_REFUSED"));
        }
        commit = terminal;
    }
    if commit["command_outcome"] != "succeeded" {
        return Err(receipt_failure(&commit, "SOURCE_UPLOAD_REFUSED"));
    }
    let published: SourceObject = serde_json::from_value(commit["data"].clone())
        .map_err(|_| refusal("SOURCE_UPLOAD_REFUSED"))?;
    if published != object || commit["data"]["state"] != "published" {
        return Err(refusal("SOURCE_UPLOAD_REFUSED"));
    }
    Ok((published, details))
}

async fn upload_command(session: &Session, path: &[&str], args: Value) -> Result<Value, Error> {
    let admission = session.admit().await?;
    let mut proof = header::HeaderValue::from_str(admission.proof())
        .map_err(|_| Error::Protocol("invalid server command admission"))?;
    proof.set_sensitive(true);
    let request = session
        .request(Method::POST, path)
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", proof);
    let reply = crate::commands::read_reply(crate::commands::with_json(request, &args)?).await?;
    if crate::commands::known_outcome(&reply, admission.command_id).is_none()
        && !(reply.get("command_id").is_none() && reply["error"].is_object())
    {
        return Err(Error::Protocol("invalid upload command receipt"));
    }
    Ok(reply)
}

fn transfer_request(
    session: &Session,
    transfer: &Value,
    size: u64,
    digest: Digest,
) -> Result<RequestBuilder, CaptureFailure> {
    let refused = || refusal("SOURCE_UPLOAD_REFUSED");
    let url = transfer["url"]
        .as_str()
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.query().is_some()
        })
        .ok_or_else(refused)?;
    let headers = transfer["headers"].as_object().ok_or_else(refused)?;
    let length = size.to_string();
    let checksum = STANDARD.encode(digest.as_bytes());
    let grant = headers
        .get("x-checklist-grant")
        .and_then(Value::as_str)
        .filter(|grant| crate::commands::canonical_id(grant).is_ok())
        .ok_or_else(refused)?;
    if headers.len() != 3
        || headers.get("content-length").and_then(Value::as_str) != Some(&length)
        || headers.get("x-amz-checksum-sha256").and_then(Value::as_str) != Some(&checksum)
    {
        return Err(refused());
    }
    // Use the configured roots and no-redirect policy without the agent bearer.
    let mut grant = header::HeaderValue::from_str(grant).map_err(|_| refused())?;
    grant.set_sensitive(true);
    Ok(session
        .server
        .client
        .put(url)
        .header("x-amz-checksum-sha256", checksum)
        .header("x-checklist-grant", grant))
}

fn receipt_failure(reply: &Value, fallback: &str) -> CaptureFailure {
    let code = reply["error"]["code"].as_str().filter(|code| {
        !code.is_empty()
            && code.len() <= 64
            && code
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
    });
    refusal(code.unwrap_or(fallback))
}
