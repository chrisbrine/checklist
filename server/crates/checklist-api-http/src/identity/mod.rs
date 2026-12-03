//! Client identity routes and signed command extraction. Local recovery and
//! first-owner approval are capabilities of the restricted operator channel.

mod dispatch;
mod strict_json;
use dispatch::dispatch;

use crate::base::limits::{KIB, decoded_json_charge};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_domain::identity::{Audience, Signature};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::{IdentityService, OwnerHeaders};
use serde_json::{Value, json};
use std::sync::Arc;
pub use strict_json::StrictJson;
use tokio::sync::Semaphore;
use uuid::Uuid;

const AUTH_BODY_BYTES: usize = 192 * KIB;
const AUTH_DECODE_BYTES: usize = 1024 * KIB;
const REAUTH_ISSUE_SLOTS: usize = 8;
pub const OWNER_REAUTH_CHALLENGE: &str = "/v1/auth/owner/reauth/challenge";
pub const OWNER_REAUTH_FINISH: &str = "/v1/auth/owner/reauth/finish";

/// The composition root supplies its bounded response projection for the
/// current request, using the ordinary 2A frame budget.
pub type ProjectResponse = fn(&Extensions, &Value) -> Response;

#[derive(Clone)]
struct Routes {
    service: Arc<IdentityService>,
    project: ProjectResponse,
    reauth_issue_slots: Arc<Semaphore>,
}

#[derive(Clone, Copy)]
enum Route {
    PairChallenge(Audience),
    PairFinish(Audience),
    OwnerChallenge,
    OwnerReauthChallenge,
    OwnerReauthFinish,
    OwnerEnrollment,
    MachineEnrollment,
    AgentChallenge,
    AgentEnroll,
    RefreshChallenge,
    RefreshFinish,
    Mint,
    RevokeIssuer,
    KeyApproval,
    RevokeGrant,
}

const UNSCOPED_ROUTES: &[(&str, Route)] = &[
    (
        "/v1/auth/owner/pair/challenge",
        Route::PairChallenge(Audience::Owner),
    ),
    (
        "/v1/auth/owner/pair/finish",
        Route::PairFinish(Audience::Owner),
    ),
    ("/v1/auth/owner/challenges", Route::OwnerChallenge),
    (OWNER_REAUTH_CHALLENGE, Route::OwnerReauthChallenge),
    (OWNER_REAUTH_FINISH, Route::OwnerReauthFinish),
    ("/v1/auth/owner/enrollments", Route::OwnerEnrollment),
    ("/v1/auth/machines/enrollments", Route::MachineEnrollment),
    (
        "/v1/auth/machines/pair/challenge",
        Route::PairChallenge(Audience::Machine),
    ),
    (
        "/v1/auth/machines/pair",
        Route::PairFinish(Audience::Machine),
    ),
    ("/v1/auth/agents/challenge", Route::AgentChallenge),
    ("/v1/auth/agents/enroll", Route::AgentEnroll),
    ("/v1/auth/token/challenge", Route::RefreshChallenge),
    ("/v1/auth/token/refresh", Route::RefreshFinish),
    ("/v1/command-admissions", Route::Mint),
];
pub fn router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    let state = Routes {
        service,
        project,
        reauth_issue_slots: Arc::new(Semaphore::new(REAUTH_ISSUE_SLOTS)),
    };
    let mut router = Router::new();
    for &(path, route) in UNSCOPED_ROUTES {
        router = router.route(
            path,
            post(
                move |State(state): State<Routes>, request: Request| async move {
                    handle(state, route, None, None, request).await
                },
            ),
        );
    }
    router
        .route(
            "/v1/auth/issuers/{id}/revoke",
            post(
                |State(state): State<Routes>, Path(id): Path<String>, request: Request| async move {
                    handle(state, Route::RevokeIssuer, Some(&id), None, request).await
                },
            ),
        )
        .route(
            "/v1/auth/issuers/{id}/key-approvals",
            post(
                |State(state): State<Routes>, Path(id): Path<String>, request: Request| async move {
                    handle(state, Route::KeyApproval, Some(&id), None, request).await
                },
            ),
        )
        .route(
            "/v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
            post(
                |State(state): State<Routes>,
                 Path((project, id)): Path<(String, String)>,
                 request: Request| async move {
                    handle(
                        state,
                        Route::RevokeGrant,
                        Some(&id),
                        Some(&project),
                        request,
                    )
                    .await
                },
            ),
        )
        .with_state(state)
}

async fn handle(
    state: Routes,
    route: Route,
    issuer: Option<&str>,
    project: Option<&str>,
    request: Request,
) -> Response {
    let _issue_slot = if matches!(route, Route::OwnerReauthChallenge) {
        let Ok(slot) = state.reauth_issue_slots.try_acquire() else {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::CACHE_CONTROL, "no-store")],
            )
                .into_response();
        };
        Some(slot)
    } else {
        None
    };
    let (parts, body) = request.into_parts();
    let result = async {
        let body = decode_request(&parts, body).await?;
        dispatch(&state.service, route, issuer, project, &parts.headers, body).await
    }
    .await;

    project_result(state.project, &parts, result)
}

async fn decode_request(
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<Value, Error> {
    if parts.uri.query().is_some() {
        return Err(Error::InvalidInput);
    }
    let bytes = to_bytes(body, AUTH_BODY_BYTES)
        .await
        .map_err(|_| Error::InvalidInput)?;
    decoded_json_charge(&bytes, AUTH_DECODE_BYTES).map_err(|_| Error::InvalidInput)?;
    Ok(if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice::<StrictJson>(&bytes)
            .map_err(|_| Error::InvalidInput)?
            .0
    })
}

fn project_result(
    project: ProjectResponse,
    parts: &axum::http::request::Parts,
    result: Result<Value, AuthError>,
) -> Response {
    let headers = &parts.headers;
    let (status, value) = match result {
        Ok(value) => (StatusCode::OK, value),
        Err(AuthError::Store(Error::ReceiptUnavailable { command_id, .. })) => {
            return crate::base::receipt_unavailable_response(&command_id);
        }
        Err(error) => {
            let status = status(&error);
            let command_id = field(headers, "checklist-command-id")
                .ok()
                .flatten()
                .and_then(|id| Uuid::parse_str(id).ok());
            let mut reply = json!({
                "error": {"code": error.code(), "message": error.code(), "details": {}},
                "request_id": Uuid::new_v4(),
            });
            if let Some(id) = command_id
                && !matches!(error, AuthError::Store(Error::OwnerProofRefused))
            {
                reply["command_id"] = json!(id);
                reply["command_outcome"] = json!("unknown");
            }
            (status, reply)
        }
    };
    let mut response = project(&parts.extensions, &value);
    if status.is_success()
        && !response.status().is_success()
        && let Some(id) = value["command_id"].as_str()
    {
        return crate::base::receipt_unavailable_response(id);
    }
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Extract all three signature headers once or refuse the partial header set.
pub fn owner_headers(headers: &HeaderMap) -> Result<Option<OwnerHeaders>, Error> {
    match (
        field(headers, "checklist-device-id")?,
        field(headers, "checklist-challenge-id")?,
        field(headers, "checklist-signature")?,
    ) {
        (None, None, None) => Ok(None),
        (Some(device_id), Some(challenge), Some(signature)) => Ok(Some(OwnerHeaders {
            device_id: device_id.to_owned(),
            challenge_id: Uuid::parse_str(challenge).map_err(|_| Error::InvalidInput)?,
            signature: Signature::parse(signature)?,
        })),
        _ => Err(Error::InvalidInput),
    }
}

pub(crate) fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, value)| {
            scheme.eq_ignore_ascii_case("bearer") && !value.is_empty() && value.len() <= 128
        })
        .map(|(_, value)| value)
        .ok_or(AuthError::Unauthenticated)
}

pub(crate) fn field<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| Error::InvalidInput)?;
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}

fn status(error: &AuthError) -> StatusCode {
    let AuthError::Store(error) = error else {
        return StatusCode::UNAUTHORIZED;
    };
    match error {
        Error::InvalidInput => StatusCode::BAD_REQUEST,
        Error::Unauthorized | Error::OwnerProofRefused => StatusCode::FORBIDDEN,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Conflict | Error::AdmissionRequired | Error::IdempotencyConflict => {
            StatusCode::CONFLICT
        }
        Error::ResultExpired => StatusCode::GONE,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}
