//! Authorization and timing for channel-local source-capture reads.

use super::super::source::{CaptureFailure, execution::read_ticket};
use super::{LiveBinding, REPLY_MARGIN, Session, SourceSelection};
use crate::commands::Error;
use checklist_client_session::source_receipt::{self, OperationRead, applied, verified};
use checklist_client_transport::http::read_command_reply;
use serde_json::Value;
use std::{io, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn read_deadline(args: &Value, wait: bool, deadline: Instant) -> Option<Instant> {
    let seconds = match (wait, args.get("timeout_seconds")) {
        (false, None) => 0.0,
        (true, None) => 45.0,
        (true, Some(value)) => value.as_f64().filter(|n| (0.0..=45.0).contains(n))?,
        _ => return None,
    };
    Some(deadline.min(Instant::now() + Duration::from_secs_f64(seconds) + REPLY_MARGIN))
}

async fn fetch_command_receipt(
    session: &Session,
    cmd: Uuid,
    proj: Option<&str>,
    as_read: bool,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, Error> {
    let query: Vec<_> = proj
        .iter()
        .map(|p| ("project_id".into(), (*p).into()))
        .collect();
    let segs = ["v1", "commands", &cmd.to_string()];
    let fut = read_command_reply(session.request_with_query(reqwest::Method::GET, &segs, &query));
    if as_read {
        check.send_read(fut).await
    } else {
        check.send(fut).await
    }
}

pub(in crate::commands::mcp::channel) async fn authorize_result(
    session: &Session,
    command: Uuid,
    selection: &SourceSelection,
    mut result: Value,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let proj = &selection.project_id;
    if !applied(command, &result["structuredContent"]) {
        read_ticket(selection, session, check).await?;
        source_receipt::decorate_uncertain_wait(&mut result, command, Some(proj));
        return Ok(result);
    }
    let receipt = fetch_command_receipt(session, command, Some(proj), false, check).await;
    if let Some(ok) = verified(command, proj, &result["structuredContent"]["data"], receipt)? {
        return Ok(ok);
    }
    // A receipt read can time out behind the removal fence. Keep the completed
    // result private and recheck ticket access before exposing even the handle.
    read_ticket(selection, session, check).await?;
    Ok(source_receipt::deferred_unavailable_result(
        command,
        Some(proj),
    ))
}

pub(in crate::commands::mcp::channel) async fn reconcile_missing(
    session: &Session,
    op: OperationRead,
    reply: Value,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Value {
    source_receipt::reconcile_missing(op, reply, move |cmd, proj| async move {
        fetch_command_receipt(session, cmd, proj.as_deref(), true, check).await
    })
    .await
}
