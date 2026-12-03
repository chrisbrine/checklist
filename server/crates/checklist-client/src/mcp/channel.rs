//! JSON-line framing and session renewal on the private broker channel.

use crate::commands::{BrokerBinding, Digest, Enrollment, Error, FRAME_BYTES, Machine, Session};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::identity::{WorkspaceSetup, identifier_valid};
use reqwest::{Method, RequestBuilder, StatusCode, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    io,
    pin::pin,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt},
    sync::oneshot,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use uuid::Uuid;

use super::{Mcp, rpc_error, tool_error, unknown_outcome};
use source_upload::StagedCapture;

mod source_upload;

const REQUEST_BUDGET: Duration = Duration::from_secs(46);
const REFRESH_BUDGET: Duration = Duration::from_secs(4);
const FRAME_WRITE_BUDGET: Duration = Duration::from_secs(2);
const DEADLINE: &str = "broker_deadline_ms";

/// Convert the time left on the shim's monotonic cutoff to a same-host timestamp.
pub fn stamp_deadline(request: &mut Value, deadline: Instant) -> io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    request[DEADLINE] =
        json!(u64::try_from((now + remaining).as_millis()).map_err(io::Error::other)?);
    Ok(())
}

fn broker_deadline(request: &Value) -> Option<Instant> {
    let expiry = UNIX_EPOCH.checked_add(Duration::from_millis(request[DEADLINE].as_u64()?))?;
    let now = Instant::now();
    let remaining = expiry.duration_since(SystemTime::now()).ok()?;
    Some(now + remaining.min(REQUEST_BUDGET))
}

/// Serve a channel after the host verifies its peer and origin. The supervisor
/// must reconfirm the same binding for each attestation and supply its current
/// machine credentials when enrollment is needed.
pub async fn serve(
    machine: &mut Machine,
    binding: &BrokerBinding,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    serve_with_workspace(machine, binding, None, reader, writer, verify_binding).await
}

/// Only a native host which has proved the actual directory supplies it here.
pub async fn serve_with_workspace(
    machine: &mut Machine,
    binding: &BrokerBinding,
    verified_workspace: Option<&str>,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    serve_with_workspace_and_source(
        machine,
        binding,
        verified_workspace,
        reader,
        writer,
        verify_binding,
        None,
    )
    .await
}

/// Source capture is supplied only by the Linux host after proving the launch.
pub trait SourceCapture: Send + Sync + 'static {
    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(File, Value)>;
    fn verify_launch(&self) -> io::Result<()>;
    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value>;
}

pub async fn serve_with_workspace_and_source(
    machine: &mut Machine,
    binding: &BrokerBinding,
    verified_workspace: Option<&str>,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    mut verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    source: Option<Arc<dyn SourceCapture>>,
) -> io::Result<()> {
    enum Entry {
        Enrolled(Enrollment),
        Setup(WorkspaceSetup),
    }
    let entry = match (machine.enroll(binding).await, verified_workspace) {
        (Ok(enrollment), _) => Entry::Enrolled(enrollment),
        (Err(Error::Http(StatusCode::FORBIDDEN)), Some(workspace_path)) => {
            let setup = WorkspaceSetup {
                binding: binding.clone(),
                workspace_path: workspace_path.into(),
            };
            timeout(FRAME_WRITE_BUDGET, verify_binding(false)).await??;
            machine
                .check_project_setup(&setup)
                .await
                .map_err(io::Error::other)?;
            Entry::Setup(setup)
        }
        (Err(error), _) => return Err(io::Error::other(error)),
    };
    timeout(
        FRAME_WRITE_BUDGET,
        write_frame(writer, &json!({"ready":true})),
    )
    .await??;
    let mut enrolled = match entry {
        Entry::Enrolled(enrollment) => enrollment,
        Entry::Setup(setup) => {
            let Some(enrollment) =
                serve_setup(machine, &setup, reader, writer, &mut verify_binding).await?
            else {
                return Ok(());
            };
            enrollment
        }
    };
    // Setup may narrow the attested roles to worker for the new project.
    // Renew against the binding actually admitted on this channel.
    let binding = enrolled.binding.clone();
    let source = source.filter(|_| verified_workspace.is_some() && source_enabled(&binding));
    let mut refresh_at = refresh_deadline(&enrolled);
    let mut mcp = Mcp::new(enrolled.session.clone());

    let mut buffer = Vec::new();
    loop {
        let frame = {
            let mut next = pin!(read_frame_into(reader, FRAME_BYTES, &mut buffer));
            loop {
                tokio::select! {
                    biased;
                    _ = sleep_until(refresh_at) => {
                        let renewed = renew(machine, &mut enrolled, &binding, &mut verify_binding).await;
                        if let Err(error) = renewed {
                            eprintln!("Checklist conversation credential refresh failed: {error}");
                            if let Some(frame) = next.await? {
                                let request = decode_frame(&frame)?;
                                let response = refresh_failure(&request);
                                timeout(FRAME_WRITE_BUDGET, write_frame(writer, &response)).await??;
                            }
                            return Ok(());
                        }
                        mcp.session = enrolled.session.clone();
                        mcp.catalog.clear();
                        refresh_at = refresh_deadline(&enrolled);
                    }
                    frame = &mut next => break frame?,
                }
            }
        };
        let Some(frame) = frame else {
            return Ok(());
        };
        let request = decode_frame(&frame)?;
        if request == cancel_request(&request["cancel_request_id"]) {
            // A cancellation can cross a reply that was already sent.
            continue;
        }
        let id = request["id"].clone();
        let replay = requested_write_id(&request);
        let Some(deadline) = broker_deadline(&request) else {
            timeout(
                FRAME_WRITE_BUDGET,
                write_frame(writer, &request_timeout(id, replay)),
            )
            .await??;
            continue;
        };
        let (announce, mut notice) = oneshot::channel();
        let (acknowledge, acknowledged) = oneshot::channel();
        let mut acknowledge = Some(acknowledge);
        let dispatch = async move |command| {
            announce.send(command).map_err(|_| Error::Network)?;
            acknowledged.await.map_err(|_| Error::Network)
        };
        let exchange = broker_exchange(
            &mut mcp,
            &binding,
            source.as_ref(),
            request,
            deadline,
            dispatch,
        );
        let mut exchange = pin!(exchange);
        let mut announced = None;
        let (response, close) = loop {
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    let confirmed = acknowledge.is_none();
                    let command = if confirmed { announced.flatten() } else { None };
                    break (request_timeout(id, command.or(replay)), announced.is_some() && !confirmed);
                }
                control = read_frame_into(reader, FRAME_BYTES, &mut buffer), if acknowledge.is_some() => {
                    let Some(frame) = control? else { return Ok(()); };
                    let control = decode_frame(&frame)?;
                    if control == cancel_request(&id) {
                        break (rpc_error(id, -32800, "Checklist request cancelled."), false);
                    }
                    let Some(command) = announced else {
                        return Err(io::Error::other("unexpected Checklist broker control frame"));
                    };
                    if control != dispatch_acknowledgment(&id, command) {
                        return Err(io::Error::other("invalid Checklist broker acknowledgment"));
                    }
                    if Instant::now() >= deadline {
                        break (request_timeout(id, replay), true);
                    }
                    // A socket write alone does not prove the shim saw the notice.
                    let _ = acknowledge.take().expect("acknowledgment still pending").send(());
                }
                response = &mut exchange => break (response, false),
                command = &mut notice, if announced.is_none() => {
                    let command = command.map_err(io::Error::other)?;
                    let frame = json!({"id":id,"dispatch_command_id":command});
                    timeout_at(deadline, write_frame(writer, &frame)).await??;
                    announced = Some(command);
                }
            }
        };
        timeout(FRAME_WRITE_BUDGET, write_frame(writer, &response)).await??;
        if close {
            // An acknowledgment may still be in flight.
            return Ok(());
        }
    }
}

const SOURCE_TOOL: &str = "work_source_capture";

fn source_enabled(binding: &BrokerBinding) -> bool {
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

async fn broker_exchange(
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
        let id = request["id"].clone();
        if request["jsonrpc"] != "2.0" || !(id.is_string() || id.is_i64() || id.is_u64()) {
            return rpc_error(id, -32600, "Invalid Request");
        }
        if params.get("_meta").is_some_and(|meta| !meta.is_object()) {
            return rpc_error(id, -32602, "Invalid params");
        }
        if params["_meta"].get(super::COMMAND_ADMISSION).is_some() {
            return tool_error(id, "INVALID_INPUT", "The broker supplies admission.", None);
        }
        if let Some(command) = requested_write_id(&request) {
            return unknown_outcome(id, command);
        }
        if params["_meta"].get(super::COMMAND_ID).is_some() {
            return tool_error(id, "INVALID_INPUT", "Invalid command ID.", None);
        }
        let Ok(selection) = serde_json::from_value::<SourceSelection>(params["arguments"].clone())
        else {
            return tool_error(id, "INVALID_INPUT", "Invalid source selection.", None);
        };
        if !selection.valid() {
            return tool_error(id, "INVALID_INPUT", "Invalid source selection.", None);
        }
        return match capture_source(&mcp.session, binding, source, selection, deadline, dispatch)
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
        };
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

enum CaptureFailure {
    Refused(String),
    Upstream(Error),
}

impl From<Error> for CaptureFailure {
    fn from(error: Error) -> Self {
        Self::Upstream(error)
    }
}

fn refusal(code: &str) -> CaptureFailure {
    CaptureFailure::Refused(code.into())
}

fn stage_failure(error: io::Error) -> CaptureFailure {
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

const SETUP_STATUS: &str =
    "Read limited Checklist status for a verified workspace awaiting project creation.";

fn setup_tools() -> Value {
    json!({"tools":[{
        "name":"service_info","description":SETUP_STATUS,
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    },{
        "name":"project_create",
        "description":"Create a Checklist project for this verified native conversation's own folder and connect this worker atomically. root_path, if supplied, must equal that folder. Continue setup through the full tool set after success.",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["command_id","name"],
            "properties":{
                "command_id":{"type":"string","format":"uuid","maxLength":100},
                "name":{"type":"string","maxLength":200},"key_prefix":{"type":"string","maxLength":12},
                "root_path":{"type":"string","maxLength":4000},"icon":{"type":"string","maxLength":4000},
                "accent":{"type":"string","maxLength":4000}
            }},
        "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}
    }]})
}

async fn serve_setup(
    machine: &Machine,
    setup: &WorkspaceSetup,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<Option<Enrollment>> {
    while let Some(frame) = read_frame(reader, FRAME_BYTES).await? {
        let request = decode_frame(&frame)?;
        if request == cancel_request(&request["cancel_request_id"]) {
            continue;
        }
        let id = request["id"].clone();
        let Some(deadline) = broker_deadline(&request) else {
            timeout(
                FRAME_WRITE_BUDGET,
                write_frame(writer, &request_timeout(id, requested_write_id(&request))),
            )
            .await??;
            continue;
        };
        let params = &request["params"];
        let status = json!({"connected":false,"state":"project_setup_required","native_context_verified":true});
        let success = |result| json!({"jsonrpc":"2.0","id":id,"result":result});
        let mut enrolled = None;
        let response = match (request["method"].as_str(), params["name"].as_str()) {
            (Some("tools/list"), _) => success(setup_tools()),
            (Some("resources/list"), _) => success(json!({"resources":[{
                "uri":"checklist://service/status","name":"Checklist connection status","mimeType":"application/json"
            }]})),
            (Some("resources/read"), _) if params["uri"] == "checklist://service/status" => {
                success(
                    json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":status.to_string()}]}),
                )
            }
            (Some("tools/call"), Some("service_info")) => success(setup_result(status)),
            (Some("tools/call"), Some("project_create")) => {
                let arguments = &params["arguments"];
                if let Some(root) = arguments.get("root_path")
                    && root.as_str() != Some(setup.workspace_path.as_str())
                {
                    tool_error(
                        id.clone(),
                        "WORKSPACE_MISMATCH",
                        "Use this conversation's verified workspace.",
                        None,
                    )
                } else if let Some(command) = arguments["command_id"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .filter(|id| !id.is_nil())
                {
                    timeout_at(
                        deadline,
                        write_frame(writer, &json!({"id":id,"dispatch_command_id":command})),
                    )
                    .await??;
                    let control = match timeout_at(deadline, read_frame(reader, FRAME_BYTES)).await
                    {
                        Ok(Ok(Some(frame))) => decode_frame(&frame)?,
                        Ok(Err(error)) => return Err(error),
                        _ => return Ok(None),
                    };
                    if control == cancel_request(&id) {
                        rpc_error(id.clone(), -32800, "Checklist request cancelled.")
                    } else if control != dispatch_acknowledgment(&id, Some(command)) {
                        return Err(io::Error::other("invalid Checklist setup acknowledgment"));
                    } else {
                        timeout_at(deadline, verify(false)).await??;
                        match timeout_at(
                            deadline,
                            machine.create_first_project(setup, arguments, command),
                        )
                        .await
                        {
                            Ok(Ok((project, enrollment))) => {
                                enrolled = Some(enrollment);
                                success(setup_result(
                                    json!({"data":project,"command_id":command,"connected":true}),
                                ))
                            }
                            Ok(Err(Error::Http(StatusCode::BAD_REQUEST) | Error::Invalid(_))) => {
                                tool_error(
                                    id.clone(),
                                    "INVALID_INPUT",
                                    "Invalid first-project arguments.",
                                    None,
                                )
                            }
                            Ok(Err(Error::Http(
                                StatusCode::FORBIDDEN
                                | StatusCode::UNAUTHORIZED
                                | StatusCode::CONFLICT,
                            ))) => tool_error(
                                id.clone(),
                                "PROJECT_SETUP_REFUSED",
                                "Checklist refused this workspace setup.",
                                None,
                            ),
                            _ => unknown_outcome(id.clone(), command),
                        }
                    }
                } else {
                    tool_error(
                        id.clone(),
                        "INVALID_INPUT",
                        "Project setup requires a command_id UUID.",
                        None,
                    )
                }
            }
            (Some("tools/call"), _) => tool_error(
                id.clone(),
                "PROJECT_SETUP_REQUIRED",
                "Create this verified workspace's project first.",
                None,
            ),
            _ => rpc_error(id.clone(), -32002, SETUP_STATUS),
        };
        timeout(FRAME_WRITE_BUDGET, write_frame(writer, &response)).await??;
        if enrolled.is_some() {
            return Ok(enrolled);
        }
    }
    Ok(None)
}

fn setup_result(value: Value) -> Value {
    json!({"isError":false,"content":[{"type":"text","text":value.to_string()}],"structuredContent":value})
}

fn request_timeout(id: Value, command: Option<Uuid>) -> Value {
    if let Some(command) = command {
        return unknown_outcome(id, command);
    }
    rpc_error(
        id,
        -32000,
        "Checklist broker request timed out before dispatch.",
    )
}

fn refresh_deadline(enrolled: &Enrollment) -> Instant {
    let expires = Instant::from_std(enrolled.expires_at);
    let lead = (expires.saturating_duration_since(Instant::now()) / 2).min(Duration::from_secs(60));
    expires - lead
}

async fn renew(
    machine: &mut Machine,
    enrolled: &mut Enrollment,
    binding: &BrokerBinding,
    verify_binding: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    timeout(FRAME_WRITE_BUDGET, verify_binding(false)).await??;
    match timeout(REFRESH_BUDGET, machine.refresh_session(enrolled, binding)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) if !error.uncertain() => Err(io::Error::other(error)),
        // A refresh response may have been lost after rotation. Use a fresh
        // attestation and enrollment. Never present the spent refresh again.
        _ => {
            timeout(REFRESH_BUDGET, async {
                let credentials = verify_binding(true).await?.ok_or_else(|| {
                    io::Error::other("supervisor did not supply current machine credentials")
                })?;
                machine
                    .recover_session(enrolled, binding, credentials)
                    .await
                    .map_err(io::Error::other)
            })
            .await??;
            Ok(())
        }
    }
}

fn refresh_failure(request: &Value) -> Value {
    let id = request["id"].clone();
    let message = "Checklist could not refresh this verified conversation.";
    if request["method"] != "tools/call" {
        return rpc_error(id, -32000, message);
    }
    if let Some(command) = requested_write_id(request) {
        return unknown_outcome(id, command);
    }
    tool_error(id, "SESSION_REFRESH_FAILED", message, None)
}

/// An explicit replay ID can still be reported if the channel breaks before
/// the broker responds. IDs used by receipt reads do not identify new writes.
pub fn requested_write_id(request: &Value) -> Option<Uuid> {
    if request["method"] != "tools/call" {
        return None;
    }
    let params = &request["params"];
    let name = params["name"].as_str()?;
    if receipt_read(name) {
        return None;
    }
    let argument = super::existing_id(params["arguments"].get("command_id")).ok()?;
    let meta = super::existing_id(params["_meta"].get(super::COMMAND_ID)).ok()?;
    match (argument, meta) {
        (Some(arg), Some(meta)) if arg != meta => None,
        (arg, meta) => arg.or(meta),
    }
}

pub(super) fn receipt_read(name: &str) -> bool {
    matches!(name, "command_status" | "operation_get" | "operation_wait")
}

pub fn cancel_request(id: &Value) -> Value {
    json!({"cancel_request_id":id})
}

pub fn dispatch_acknowledgment(id: &Value, command: Option<Uuid>) -> Value {
    json!({"id":id,"acknowledged_command_id":command})
}

/// A notice for a read carries a null command ID. It still fences cancellation.
pub fn dispatched_command(frame: &Value, id: &Value) -> io::Result<Option<Option<Uuid>>> {
    let Some(command) = frame.get("dispatch_command_id") else {
        return Ok(None);
    };
    if frame["id"] != *id {
        return Err(io::Error::other("wrong Checklist broker dispatch ID"));
    }
    if command.is_null() {
        return Ok(Some(None));
    }
    command
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .map(|command| Some(Some(command)))
        .ok_or_else(|| io::Error::other("invalid Checklist broker command ID"))
}

pub async fn read_frame(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    read_frame_into(input, limit, &mut Vec::new()).await
}

/// The caller owns the partial frame so a select branch can stop and resume.
pub async fn read_frame_into(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
    frame: &mut Vec<u8>,
) -> io::Result<Option<Vec<u8>>> {
    loop {
        let chunk = input.fill_buf().await?;
        if chunk.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::other("incomplete Checklist JSON frame"))
            };
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let count = newline.unwrap_or(chunk.len());
        if count > limit - frame.len() {
            return Err(io::Error::other("Checklist JSON frame exceeds the limit"));
        }
        frame.extend_from_slice(&chunk[..count]);
        input.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(std::mem::take(frame)));
        }
    }
}

pub async fn read_value(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Value> {
    let bytes = read_frame(input, FRAME_BYTES)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Checklist channel closed"))?;
    decode_frame(&bytes)
}

pub fn decode_frame(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| io::Error::other("invalid Checklist JSON frame"))
}

pub async fn write_frame(output: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let mut frame =
        serde_json::to_vec(value).map_err(|_| io::Error::other("invalid Checklist JSON"))?;
    if frame.len() > FRAME_BYTES {
        return Err(io::Error::other("Checklist JSON frame exceeds the limit"));
    }
    frame.push(b'\n');
    output.write_all(&frame).await?;
    output.flush().await
}
