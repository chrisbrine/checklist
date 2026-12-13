//! Owner settings replies: the saved receipt and refusals.

use super::*;
use checklist_domain::owner_settings_slice::REVISION_CONFLICT;

pub(super) fn save_receipt(
    project: ProjectResponse,
    extensions: &Extensions,
    receipt: checklist_store_admission::Receipt,
    command_id: Option<CommandId>,
) -> Result<Response, AuthError> {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => {
            let mut response = project(
                extensions,
                &json!({
                    "data":data,"command_id":receipt.command_id,"command_outcome":"succeeded",
                }),
            );
            if !response.status().is_success() {
                return Ok(crate::base::projected_receipt_response(
                    &receipt.command_id,
                    response.status(),
                    ReceiptKind::Settings,
                ));
            }
            cache_control(&mut response, "no-store");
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
    let (number, digest) = tag
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .and_then(|s| s.split_once('-'))
        .ok_or(Error::InvalidInput)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::InvalidInput);
    }
    number.parse().map_err(|_| Error::InvalidInput)
}

pub(super) fn auth_error(
    render: ProjectResponse,
    extensions: &Extensions,
    error: AuthError,
    id: Option<CommandId>,
    owner: bool,
) -> Response {
    if let Some(refusal) = crate::base::auth_receipt_response(&error, ReceiptKind::Settings) {
        return refusal;
    }
    let status = match &error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::Unauthorized | Error::OwnerProofRefused) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(
            Error::AdmissionRequired | Error::Conflict | Error::IdempotencyConflict,
        ) => StatusCode::CONFLICT,
        AuthError::Store(Error::ResultExpired) => StatusCode::GONE,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    let code = if owner && matches!(error, AuthError::Store(Error::Unauthorized)) {
        "HUMAN_CHANNEL_REQUIRED"
    } else {
        error.code()
    };
    // A pre-admission failure proves nothing about earlier transport attempts.
    let id = id.filter(|_| !matches!(error, AuthError::Store(Error::OwnerProofRefused)));
    refusal(render, extensions, status, (code, json!({})), id, "unknown")
}

pub(super) fn refusal(
    project: ProjectResponse,
    extensions: &Extensions,
    status: StatusCode,
    (code, details): (&str, Value),
    id: Option<CommandId>,
    outcome: &str,
) -> Response {
    let mut reply =
        json!({"error":{"code":code,"message":code,"details":details},"request_id":Uuid::new_v4()});
    if let Some(id) = id {
        reply["command_id"] = json!(id.as_uuid());
        reply["command_outcome"] = json!(outcome);
    }
    let mut response = project(extensions, &reply);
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
    cache_control(&mut response, "no-store");
    response
}

pub(super) fn cache_control(response: &mut Response, value: &'static str) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
}
