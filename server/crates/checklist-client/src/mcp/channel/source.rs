mod availability;
use super::super::{Mcp, rpc_error, tool_error};
#[cfg(unix)]
use super::local_asset::{inspect_external_reference, is_external_ref_read};
use super::{
    local_asset::{Asset, exchange as exchange_asset, other_call},
    requested_write_id,
    source_operation::{self, Operation},
    source_upload::{SourceObject, UploadedSource},
};
use crate::commands::{Admission, BrokerBinding, CommandRequest, Error, Session, known_outcome};
pub(super) use availability::source_enabled;
use checklist_client_transport::{
    mcp::{SOURCE_TOOL, setup_result},
    source::decorate_evidence_workspace,
};
pub(super) use checklist_client_transport::mcp::source_tool;
pub(super) use checklist_client_transport::source::failure::{
    CaptureFailure, RESTART_REQUIRED, failure_reply, invalid_field, receipt_failure, refusal, sign_refusal,
    stage_failure,
};
pub(super) use checklist_client_transport::source::selection::SourceSelection;
pub use checklist_client_transport::source::{ChannelOptions, FileScopeCommand, SourceCapture};
use checklist_domain::evidence_wire::client::{
    attach_source_warnings, build_source_registration_report, is_evidence_workspace_tool,
    is_remote_denial, validate_source_rpc,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) mod execution;
pub(super) const REPLAY_WINDOW: Duration = Duration::from_secs(5 * 60);

pub(super) fn source_refresh_needed(request: &Value, refresh_at: Instant) -> bool {
    request["method"] == "tools/call"
        && request["params"]["name"] == SOURCE_TOOL
        && refresh_at <= Instant::now() + source_operation::CAPTURE_BUDGET + Duration::from_secs(46)
        && parse_selection(request, &request["id"]).is_ok_and(|(_, replay)| replay.is_none())
}

pub(super) async fn broker_exchange(
    mcp: &mut Mcp, binding: &BrokerBinding,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    mut request: Value, deadline: Instant, dispatch: impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
) -> Value {
    if request["method"] == crate::commands::INTEGRATION_STDIN_METHOD {
        return integration_stdin_exchange(&mcp.session, request, check)
            .await
            .unwrap_or_else(std::convert::identity);
    }
    let source = check.source;
    let params = &request["params"];
    if let Some(asset) = Asset::local_call(&request) {
        let replay = requested_write_id(&request).filter(|_| source.is_some() || asset.allows_sourceless(&request));
        let reply = exchange_asset(asset, (mcp, binding), check, request, (deadline, dispatch)).await;
        return super::super::asset_replay_reply(reply, replay);
    }
    if request["method"] == "tools/call"
        && let Some(source) = source.filter(|source| source_enabled(binding, source.as_ref()))
    {
        if params["name"] == SOURCE_TOOL {
            return source_exchange(mcp, binding, source, &request, deadline, (dispatch, check)).await;
        }
        if let Some(reply) = source_operation::read(mcp, &request, deadline, check).await {
            return reply;
        }
    }
    let op_read = source_operation::parse_operation_read(&request);
    let first_tool_page = request["method"] == "tools/list" && params.get("cursor").is_none();
    let tool_name = (request["method"] == "tools/call").then(|| params["name"].as_str().map(str::to_owned)).flatten();
    #[cfg(unix)]
    let download = super::attachment::call(binding, check, &mut request);
    let mut reply = mcp.exchange_with_dispatch(request, Some(deadline), dispatch, check).await;
    check.lost |= remote_denial(&reply);
    if let Some(op_read) = op_read {
        reply = source_operation::reconcile_missing(&mcp.session, op_read, reply, check).await;
        check.lost |= remote_denial(&reply);
    }
    #[cfg(unix)]
    if is_external_ref_read(&reply) {
        return inspect_external_reference(binding, check, reply, deadline).await;
    }
    #[cfg(unix)]
    if let Some(call) = download {
        return call.deliver(&mut super::attachment::BoundObjects(&mcp.session, check), reply, deadline).await;
    }
    finish_broker_reply(&mut reply, binding, source, first_tool_page, tool_name.as_deref()).await;
    reply
}

async fn integration_stdin_exchange(
    session: &Session, request: Value,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, Value> {
    let parsed = crate::commands::ParsedIntegrationStdin::parse(request)?;
    if let Err(err) = check.verify().await {
        return Err(crate::commands::channel_verification_error(parsed.into_id(), &err.to_string()));
    }
    let staged = parsed.stage(session).await?;
    if let Err(err) = check.verify().await {
        return Err(crate::commands::channel_verification_error(staged.into_id(), &err.to_string()));
    }
    Ok(staged.submit(session).await)
}

async fn finish_broker_reply(
    reply: &mut Value, binding: &BrokerBinding, source: Option<&Arc<dyn SourceCapture>>,
    first_tool_page: bool, tool_name: Option<&str>,
) {
    if tool_name.is_some_and(is_evidence_workspace_tool) { decorate_evidence_workspace(reply, source).await; }
    if first_tool_page
        && let Some(tools) = reply["result"]["tools"].as_array_mut()
        && source.is_some_and(|source| source_enabled(binding, source.as_ref()))
    {
        tools.push(source_tool());
    }
}

fn remote_denial(reply: &Value) -> bool {
    is_remote_denial(reply, &Error::Http(StatusCode::UNAUTHORIZED).to_string(), &Error::Http(StatusCode::FORBIDDEN).to_string())
}

async fn source_exchange(
    mcp: &mut Mcp, binding: &BrokerBinding, source: &Arc<dyn SourceCapture>, request: &Value, deadline: Instant,
    (dispatch, verify): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Value {
    let id = request["id"].clone();
    let (selection, replay) = match parse_selection(request, &id) {
        Ok(capture) => capture,
        Err(error) => return error,
    };
    let result = match replay {
        Some(command) => replay_source(mcp, binding, selection, (command, deadline), (dispatch, verify)).await,
        None => begin_source(mcp, binding, selection, (deadline, source), (dispatch, verify)).await,
    };
    match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(failure) => source_operation::source_failure_reply(id, failure),
    }
}

fn parse_selection(request: &Value, id: &Value) -> Result<(SourceSelection, Option<Uuid>), Value> {
    if let Err((code, msg)) = validate_source_rpc(request, id, super::super::COMMAND_ADMISSION) {
        return Err(match code {
            Some(c) => rpc_error(id.clone(), c, msg),
            None => tool_error(id.clone(), "INVALID_INPUT", msg, None),
        });
    }
    let replay = requested_write_id(request);
    if replay.is_none() && request["params"]["_meta"].get(super::super::COMMAND_ID).is_some() {
        return Err(tool_error(id.clone(), "INVALID_INPUT", "Invalid command ID.", None));
    }
    SourceSelection::parse(&request["params"]["arguments"], id).map(|s| (s, replay))
}

async fn replay_source(
    mcp: &mut Mcp, binding: &BrokerBinding, selection: SourceSelection, (command, deadline): (Uuid, Instant),
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    check.verify().await?;
    mcp.source_operations.prune(&mut mcp.source_stages);
    if let Some(operation) = mcp.source_operations.get(command) {
        if !operation.selection.matches_request(selection) {
            return Err(source_operation::operation_not_found_failure(None, None));
        }
        let selection = operation.selection.clone();
        dispatch(Some(command)).await?;
        let result = mcp.source_operations.wait(command, deadline, &mut mcp.source_stages).await;
        if !mcp.source_stages.contains_key(&command) {
            return source_operation::authorize_result(&mcp.session, command, &selection, result, check).await;
        }
        return resume_source(mcp, binding, command, deadline, check).await;
    }
    let pending = mcp.source_stages.get(&command).ok_or(Error::Unknown(command))?;
    if !pending.selection.matches_request(selection) {
        return Err(other_call());
    }
    dispatch(Some(command)).await?;
    resume_source(mcp, binding, command, deadline, check).await
}

async fn resume_source(
    mcp: &mut Mcp, binding: &BrokerBinding, command: Uuid, deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let source = check.source.expect("source replay host");
    let pending = mcp.source_stages.get_mut(&command).expect("pending source capture");
    let mut sessions = execution::LiveSession::Fixed(&mcp.session);
    let result = register_source(&mut sessions, binding, source.as_ref(), pending, deadline, check).await;
    let result = settled_result(result, command);
    if !retryable(&result) {
        mcp.source_stages.remove(&command);
    }
    let result = result_content(result);
    mcp.source_operations.update(command, &result);
    Ok(result)
}

fn settled_result(result: Result<Value, CaptureFailure>, command: Uuid) -> Result<Value, CaptureFailure> {
    match result {
        Err(CaptureFailure::InFlight(_)) => Err(CaptureFailure::InFlight(command)),
        Err(CaptureFailure::Upstream(Error::Unknown(_))) => Err(Error::Unknown(command).into()),
        Ok(reply) if known_outcome(&reply, command) == Some("accepted") => Err(Error::Unknown(command).into()),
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
    matches!(result, Err(CaptureFailure::InFlight(_) | CaptureFailure::Upstream(Error::Unknown(_))))
}

pub(in crate::commands::mcp) struct PendingCapture {
    selection: SourceSelection,
    registration: Admission,
    upload: UploadedSource,
    signed: Option<CommandRequest>,
    pub(super) expires_at: Instant,
}

async fn begin_source(
    mcp: &mut Mcp, binding: &BrokerBinding, mut selection: SourceSelection,
    (deadline, source): (Instant, &Arc<dyn SourceCapture>),
    (dispatch, check): (
        impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>,
        &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ),
) -> Result<Value, CaptureFailure> {
    let ticket = execution::read_ticket(&selection, &mcp.session, check).await?;
    selection.bind_attempt(&ticket, &binding.workspace_id)?;
    mcp.source_operations.prune(&mut mcp.source_stages);
    if mcp.source_operations.busy() {
        return Err(refusal("SOURCE_CAPTURE_IN_PROGRESS"));
    }
    if !mcp.source_operations.make_room(&mut mcp.source_stages).await {
        return Err(refusal("SOURCE_CAPTURE_REPLAY_REQUIRED"));
    }
    let registration = check.send(mcp.session.admit()).await?;
    let command = registration.command_id;
    dispatch(Some(command)).await?;
    let operation = Operation::start(mcp.live_session.subscribe(), binding, source, selection.clone(), registration);
    mcp.source_operations.insert(command, operation);
    let result = mcp.source_operations.wait(command, deadline, &mut mcp.source_stages).await;
    source_operation::authorize_result(&mcp.session, command, &selection, result, check).await
}

async fn register_source(
    sessions: &mut execution::LiveSession<'_>, binding: &BrokerBinding, source: &dyn SourceCapture,
    pending: &mut PendingCapture, deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    if pending.signed.is_none() {
        // Commit checks the edge admission and stored object before publication.
        // A replay keeps the original reservation and cannot send another PUT.
        let object = publish_with_refresh(sessions, pending, deadline, check).await?;
        check.verify().await?;
        // The server uses the signed body to identify the original intent.
        pending.signed = Some(sign_registration(binding, source, pending, object)?);
    }
    let (request, reg) = (pending.signed.as_ref().expect("signed source registration"), &pending.registration);
    let mut reply = execution::send_with_refresh(sessions, check, |s| async move {
        s.send_command("source_capture_register", request, reg).await
    }).await?;
    attach_source_warnings(&mut reply, &pending.upload.details);
    Ok(reply)
}

async fn publish_with_refresh(
    sessions: &mut execution::LiveSession<'_>, pending: &PendingCapture, deadline: Instant,
    check: &mut super::LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<SourceObject, CaptureFailure> {
    let session = sessions.current();
    let project = &pending.selection.project_id;
    match pending.upload.publish(&session, project, deadline, check).await {
        Err(CaptureFailure::Upstream(Error::Http(StatusCode::UNAUTHORIZED))) => {
            let fresh = sessions.rotated().ok_or(Error::Http(StatusCode::UNAUTHORIZED))?;
            check.clear_rotated_auth();
            pending.upload.publish(&fresh, project, deadline, check).await
        }
        outcome => outcome,
    }
}

fn sign_registration(
    binding: &BrokerBinding, source: &dyn SourceCapture, pending: &PendingCapture, object: SourceObject,
) -> Result<CommandRequest, CaptureFailure> {
    let (sel, reg) = (&pending.selection, &pending.registration);
    let (root_fp, obj_id) = (binding.root_fingerprint.to_string(), object.id.to_string());
    let report = build_source_registration_report(
        (sel.ticket_id(), &sel.attempt_id, sel.ticket_revision, sel.attempt_revision),
        (&binding.workspace_id, &root_fp),
        (&obj_id, object.version),
        &pending.upload.details,
    );
    let mut args = source
        .sign(&sel.project_id, reg.command_id, reg.proof(), report)
        .map_err(sign_refusal)?;
    args["project_id"] = json!(&sel.project_id);
    Ok(CommandRequest::new(args, false))
}

#[cfg(test)]
mod tests;
