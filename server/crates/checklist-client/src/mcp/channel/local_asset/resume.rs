//! Broker-restart recovery for managed `attachment_add` retries (CL-573).

use super::{
    Asset, CaptureFailure, LocalInput, Session, SourceCapture, ToolIntent,
    check_asset_forward_size, failure_reply, refusal, resolve_key,
};
use crate::commands::{REQUEST_TIME, mcp::channel::LiveBinding};
use checklist_client_session::attachment_receipt::recovery;
use checklist_client_transport::mcp::unknown_outcome_for;
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;

/// A staged upload can proceed to dispatch. Otherwise return the existing
/// receipt, or a refusal if the call no longer matches the original.
pub(super) async fn replay_attachment(
    session: &Session,
    source: Option<&Arc<dyn SourceCapture>>,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    (request, intent, command): (&Value, ToolIntent, Uuid),
    deadline: Instant,
) -> Result<Value, Value> {
    let id = &request["id"];
    let failure = |error| failure_reply(id.clone(), error);
    let mut local =
        LocalInput::new(Asset::Attachment, intent.logical_args.clone()).map_err(failure)?;
    // A failed read says nothing about the first call: its outcome stays unknown.
    let status = if resolve_key(&mut local, session, check).await.is_ok() {
        fetch_command_status(session, check, (id, command, &local.project), deadline).await
    } else {
        None
    };
    let Some(reply) = status else {
        return Err(unknown_outcome_for(
            id.clone(),
            command,
            Some("attachment_add"),
            Some(&local.project),
        ));
    };
    let Some(record) = recovery(&local, &intent, &reply["result"]).map_err(failure)? else {
        return Err(reply);
    };
    verify_local_source(&mut local, source, record.sha, deadline)
        .await
        .map_err(failure)?;
    let Some((upload, digest)) = record.staged else {
        return Err(reply);
    };
    let mut args = local.staged_arguments(Asset::Attachment, digest, upload);
    if let Some(command) = intent.arg_field {
        args["command_id"] = command;
    }
    check_asset_forward_size(request, args.clone()).map_err(failure)?;
    Ok(args)
}

/// Read the command's receipt, or `None` when the read gives no answer.
async fn fetch_command_status(
    session: &Session,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    (id, command, project): (&Value, Uuid, &str),
    deadline: Instant,
) -> Option<Value> {
    let params = json!({"name": "command_status", "arguments": {"command_id": command.to_string(), "project_id": project}});
    let req = super::super::super::http::post(
        session,
        id,
        "tools/call",
        &params,
        REQUEST_TIME,
        Some(deadline),
    );
    let mut reply = check.send(req).await.ok()?;
    reply["id"] = id.clone();
    reply["result"]
        .get("structuredContent")
        .is_some()
        .then_some(reply)
}

async fn verify_local_source(
    local: &mut LocalInput,
    source: Option<&Arc<dyn SourceCapture>>,
    expected_sha: Option<&str>,
    deadline: Instant,
) -> Result<(), CaptureFailure> {
    match local.prepare(Asset::Attachment, source, deadline).await {
        Ok((_, _, digest)) if expected_sha.is_some_and(|sha| digest.to_string() != sha) => {
            Err(refusal("SOURCE_CHANGED"))
        }
        Ok(_) => Ok(()),
        Err(CaptureFailure::Refused(code) | CaptureFailure::RefusedDetailed { code, .. })
            if is_missing_local_file(&code) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn is_missing_local_file(code: &str) -> bool {
    matches!(
        code,
        "NOT_FOUND"
            | "FILE_NOT_FOUND"
            | "SOURCE_FILE_NOT_FOUND"
            | "SOURCE_PATH_NOT_FOUND"
            | "SOURCE_CAPTURE_FAILED"
    )
}
