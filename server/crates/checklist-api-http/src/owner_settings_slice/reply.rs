//! Owner settings replies: the saved receipt and refusals.

use super::*;
use crate::base::command_http::{Reply, error_wire};
use checklist_api_base::headers::{no_store, parse_revision_etag};
use checklist_domain::owner_settings_slice::REVISION_CONFLICT;

pub(super) fn save_receipt(
    project: ProjectResponse,
    extensions: &Extensions,
    receipt: checklist_store_admission::Receipt,
    command_id: Option<CommandId>,
) -> Result<Response, AuthError> {
    let reply = Reply::new(project, extensions, ReceiptKind::Settings);
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => {
            let mut response = project(
                extensions,
                &json!({
                    "data": data,
                    "command_id": receipt.command_id,
                    "command_outcome": "succeeded",
                }),
            );
            if !response.status().is_success() {
                return Ok(reply.unavailable(&receipt.command_id, &response));
            }
            no_store(&mut response);
            Ok(response)
        }
        ReceiptOutcome::Terminal(Terminal::Failure {
            code,
            body: Some(ReceiptBody::Inline(details)),
        }) if code == REVISION_CONFLICT => Ok(refusal(
            project,
            extensions,
            StatusCode::PRECONDITION_FAILED,
            (REVISION_CONFLICT, details),
            command_id,
            "rejected",
        )),
        _ => Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into()),
    }
}

pub(super) fn tag_revision(tag: &str) -> Result<i64, Error> {
    parse_revision_etag(tag, true)
}

pub(super) fn auth_error(
    render: ProjectResponse,
    extensions: &Extensions,
    error: AuthError,
    id: Option<CommandId>,
    owner: bool,
) -> Response {
    let reply = Reply::new(render, extensions, ReceiptKind::Settings);
    reply.reject_auth(error, id, owner, false)
}

pub(super) fn refusal(
    project: ProjectResponse,
    extensions: &Extensions,
    status: StatusCode,
    (code, details): (&str, Value),
    id: Option<CommandId>,
    outcome: &str,
) -> Response {
    let wire = error_wire(code, details, id, outcome);
    let mut response = project(extensions, &wire);
    if response.status().is_success() {
        *response.status_mut() = status;
    } else if outcome == "rejected"
        && code == REVISION_CONFLICT
        && let Some(id) = id
    {
        return crate::base::projected_receipt_response(
            &id.to_string(),
            response.status(),
            ReceiptKind::Settings,
        );
    }
    no_store(&mut response);
    response
}
