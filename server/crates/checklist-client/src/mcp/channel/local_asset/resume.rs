//! Broker-restart recovery for managed `attachment_add` retries (CL-573).

use super::{
    Asset, CaptureFailure, Digest, Error, LocalInput, Mcp, SourceCapture, ToolIntent,
    check_asset_forward_size, dispatch_staged, failure_reply, invalid_field, local_input, refusal,
};
use crate::commands::{REQUEST_TIME, mcp::channel::LiveBinding};
use checklist_client_transport::mcp::unknown_outcome_for;
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

struct CallerInputs<'a> {
    desc: Option<&'a str>,
    expected_sha: Option<&'a str>,
}

/// Replay a managed `attachment_add` with an explicit `command_id`: use in-memory
/// stage receipts when present, or recover from durable server `command_status` after restart.
pub(super) async fn replay_attachment(
    (mcp, source, check): (&mut Mcp, &Arc<dyn SourceCapture>, &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>),
    (id, request, intent, command, basis): (Value, Value, ToolIntent, Uuid, Digest),
    (deadline, dispatch): (Instant, impl AsyncFnOnce(Option<Uuid>) -> Result<(), Error>),
) -> Value {
    match mcp.stages.restore(command, basis) {
        Ok(mut args) => {
            if let Some(cmd) = intent.arg_field { args["command_id"] = cmd; }
            return dispatch_staged((mcp, check), (id, request, args), (basis, deadline, dispatch)).await;
        }
        Err(CaptureFailure::Upstream(Error::Unknown(_))) => {}
        Err(error) => return failure_reply(id, error),
    }
    let mut local = match local_input(Asset::Attachment, intent.logical_args.clone(), &mcp.session, check).await {
        Ok(local) => local,
        Err(error) => return failure_reply(id, error),
    };
    let inputs = CallerInputs {
        desc: intent.logical_args.get("description").and_then(Value::as_str),
        expected_sha: intent.logical_args.get("expected_sha256").and_then(Value::as_str),
    };
    let status_reply = match fetch_command_status(mcp, check, (&id, command, &local.project), deadline).await {
        Ok(reply) => reply,
        Err(reply) => return reply,
    };
    let data = &status_reply["result"]["structuredContent"];
    let is_err = status_reply["result"]["isError"] == true;
    if !is_err && data["command_outcome"] == "succeeded" {
        return handle_committed((&mut local, source, &inputs), (id, status_reply), deadline).await;
    }
    let Some(ar) = (is_err && data["error"]["code"] == "OPERATION_INTERRUPTED").then(|| resumable_recovery(data)).flatten() else {
        return status_reply;
    };
    match build_resumed_args((&mut local, source, &inputs), (ar, &request, intent.arg_field), deadline).await {
        Ok(normalized) => dispatch_staged((mcp, check), (id, request, normalized), (basis, deadline, dispatch)).await,
        Err(err) => failure_reply(id, err),
    }
}

async fn fetch_command_status(
    mcp: &Mcp,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    (id, command, project): (&Value, Uuid, &str),
    deadline: Instant,
) -> Result<Value, Value> {
    if check.verify().await.is_err() {
        return Err(failure_reply(id.clone(), refusal("FILE_ACCESS_REQUIRED")));
    }
    let params = json!({"name": "command_status", "arguments": {"command_id": command.to_string(), "project_id": project}});
    let req = super::super::super::http::post(&mcp.session, id, "tools/call", &params, REQUEST_TIME, Some(deadline));
    let mut reply = match check.send(req).await {
        Ok(reply) => reply,
        Err(_) if check.lost => return Err(failure_reply(id.clone(), refusal("FILE_ACCESS_REQUIRED"))),
        Err(_) => return Err(unknown_outcome_for(id.clone(), command, Some("attachment_add"), Some(project))),
    };
    reply["id"] = id.clone();
    if reply["result"].get("structuredContent").is_none() {
        return Err(unknown_outcome_for(id.clone(), command, Some("attachment_add"), Some(project)));
    }
    Ok(reply)
}

fn resumable_recovery(data: &Value) -> Option<&Value> {
    let ar = data.get("attachment_recovery").or_else(|| data["error"]["details"].get("attachment_recovery"))?;
    (ar["resumable"] == true && ar["resume_stage"] == "unstarted").then_some(ar)
}

async fn handle_committed(
    (local, source, inputs): (&mut LocalInput, &Arc<dyn SourceCapture>, &CallerInputs<'_>),
    (id, status_reply): (Value, Value),
    deadline: Instant,
) -> Value {
    let data = &status_reply["result"]["structuredContent"];
    let (committed, ar) = (&data["data"], &data["attachment_recovery"]);
    if committed["project_id"].as_str().is_some_and(|p| p != local.project) {
        return failure_reply(id, refusal("IDEMPOTENCY_CONFLICT"));
    }
    let task = ar["task_id"].as_str().or_else(|| committed["task_id"].as_str());
    let task_key = ar["task_key"].as_str().or_else(|| committed["task_key"].as_str());
    let name = ar["name"].as_str().or_else(|| committed["name"].as_str());
    let sha = committed["sha256"].as_str().or_else(|| ar["expected_sha256"].as_str());
    let desc = ar.get("description").and_then(Value::as_str).or_else(|| committed.get("description").and_then(Value::as_str));
    if let Err(err) = validate_fields(local, inputs, ExpectedFields { task_id: task, task_key, name, desc, sha }, false) {
        return failure_reply(id, err);
    }
    if let Err(err) = verify_local_source(local, source, sha, deadline).await {
        return failure_reply(id, err);
    }
    status_reply
}

async fn build_resumed_args(
    (local, source, inputs): (&mut LocalInput, &Arc<dyn SourceCapture>, &CallerInputs<'_>),
    (ar, request, arg_field): (&Value, &Value, Option<Value>),
    deadline: Instant,
) -> Result<Value, CaptureFailure> {
    let (upload, task, name, sha, digest) = parse_recovery_fields(ar).ok_or_else(|| invalid_field("command_id", "a command with a complete upload record, or omit it for a new command"))?;
    let (task_key, desc) = (ar["task_key"].as_str(), ar.get("description").and_then(Value::as_str));
    validate_fields(local, inputs, ExpectedFields { task_id: Some(task), task_key, name: Some(name), desc, sha: Some(sha) }, true)?;
    verify_local_source(local, source, Some(sha), deadline).await?;
    let mut normalized = local.staged_arguments(Asset::Attachment, digest, upload);
    if let Some(cmd_val) = arg_field { normalized["command_id"] = cmd_val; }
    check_asset_forward_size(request, normalized.clone())?;
    Ok(normalized)
}

fn parse_recovery_fields(ar: &Value) -> Option<(&str, &str, &str, &str, Digest)> {
    let upload = ar["staged_upload"].as_str()?;
    if Uuid::parse_str(upload).ok().is_none_or(|u| u.is_nil()) { return None; }
    let (task, name, sha) = (ar["task_id"].as_str()?, ar["name"].as_str()?, ar["expected_sha256"].as_str()?);
    let digest: Digest = serde_json::from_value(json!(sha)).ok()?;
    Some((upload, task, name, sha, digest))
}

struct ExpectedFields<'a> {
    task_id: Option<&'a str>,
    task_key: Option<&'a str>,
    name: Option<&'a str>,
    desc: Option<&'a str>,
    sha: Option<&'a str>,
}

fn validate_fields(
    local: &LocalInput, inputs: &CallerInputs<'_>,
    ExpectedFields { task_id, task_key, name, desc, sha }: ExpectedFields<'_>, strict_desc: bool,
) -> Result<(), CaptureFailure> {
    let task_mismatch = (task_id.is_some() || task_key.is_some())
        && local.task.as_deref().is_none_or(|t| Some(t) != task_id && Some(t) != task_key);
    if task_mismatch || name.is_some_and(|n| local.name != n) {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    if (strict_desc || inputs.desc.is_some()) && inputs.desc != desc {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    if let (Some(expected), Some(actual)) = (inputs.expected_sha, sha) && expected != actual {
        return Err(refusal("IDEMPOTENCY_CONFLICT"));
    }
    Ok(())
}

async fn verify_local_source(
    local: &mut LocalInput, source: &Arc<dyn SourceCapture>, expected_sha: Option<&str>, deadline: Instant,
) -> Result<(), CaptureFailure> {
    match local.prepare(Asset::Attachment, source, deadline).await {
        Ok((_, _, digest)) if expected_sha.is_some_and(|sha| digest.to_string() != sha) => Err(refusal("SOURCE_CHANGED")),
        Ok(_) => Ok(()),
        Err(CaptureFailure::Refused(code)) if is_missing_local_file(&code) => Ok(()),
        Err(CaptureFailure::RefusedDetailed { code, .. }) if is_missing_local_file(&code) => Ok(()),
        Err(err) => Err(err),
    }
}

fn is_missing_local_file(code: &str) -> bool {
    matches!(code, "NOT_FOUND" | "FILE_NOT_FOUND" | "SOURCE_FILE_NOT_FOUND" | "SOURCE_PATH_NOT_FOUND" | "SOURCE_CAPTURE_FAILED")
}
