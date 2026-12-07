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
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

const AUTH_BODY_BYTES: usize = 192 * KIB;
const AUTH_DECODE_BYTES: usize = 1024 * KIB;
const REAUTH_ISSUE_SLOTS: usize = 8;
const OWNER_REAUTH_CHALLENGE: &str = "/v1/auth/owner/reauth/challenge";
const OWNER_REAUTH_FINISH: &str = "/v1/auth/owner/reauth/finish";

/// The composition root supplies its bounded response projection for the
/// current request, using the ordinary 2A frame budget.
pub type ProjectResponse = fn(&Extensions, &Value) -> Response;

#[derive(Clone)]
struct Routes {
    service: Arc<IdentityService>,
    project: ProjectResponse,
    known_capability: fn(&str) -> bool,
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
    AssociateHost,
    RenameHost,
    ReplaceMachineGrants,
}

const PROJECT_GRANT_REVOKE: &str = "/v1/auth/project-grants/{project_id}/{issuer_id}/revoke";
const TARGETED_ROUTES: &[(&str, Route)] = &[
    ("/v1/auth/issuers/{id}/revoke", Route::RevokeIssuer),
    ("/v1/auth/issuers/{id}/key-approvals", Route::KeyApproval),
    ("/v1/auth/issuers/{issuer_id}/host", Route::AssociateHost),
    ("/v1/auth/computers/{computer_id}/rename", Route::RenameHost),
    (
        "/v1/auth/issuers/{issuer_id}/grants",
        Route::ReplaceMachineGrants,
    ),
];

pub fn post_paths() -> impl Iterator<Item = &'static str> {
    UNSCOPED_ROUTES
        .iter()
        .chain(TARGETED_ROUTES)
        .map(|(path, _)| *path)
        .chain(std::iter::once(PROJECT_GRANT_REVOKE))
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
pub fn router(
    service: Arc<IdentityService>,
    project: ProjectResponse,
    known_capability: fn(&str) -> bool,
) -> Router {
    let state = Routes {
        service,
        project,
        known_capability,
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
    for &(path, route) in TARGETED_ROUTES {
        router = router.route(
            path,
            post(
                move |State(state): State<Routes>, Path(id): Path<String>, request: Request| async move {
                    handle(state, route, Some(&id), None, request).await
                },
            ),
        );
    }
    router
        .route(
            PROJECT_GRANT_REVOKE,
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
    let _issue_slot = match issue_slot(route, &state.reauth_issue_slots) {
        Ok(slot) => slot,
        Err(response) => return response,
    };
    let (parts, body) = request.into_parts();
    let result = async {
        let body = decode_request(&parts, body).await?;
        dispatch(&state, route, issuer, project, &parts.headers, body).await
    }
    .await;

    project_result(state.project, &parts, result)
}

fn issue_slot(route: Route, slots: &Semaphore) -> Result<Option<SemaphorePermit<'_>>, Response> {
    if !matches!(route, Route::OwnerReauthChallenge) {
        return Ok(None);
    }
    slots.try_acquire().map(Some).map_err(|_| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response()
    })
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

/// Extract a usable proof, leaving absent or invalid proof for admission to
/// classify after it distinguishes a fresh command from receipt recovery.
pub fn owner_headers(headers: &HeaderMap) -> Result<Option<OwnerHeaders>, Error> {
    parse_owner_headers(headers).or(Ok(None))
}

fn parse_owner_headers(headers: &HeaderMap) -> Result<Option<OwnerHeaders>, Error> {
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

pub fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, value)| {
            scheme.eq_ignore_ascii_case("bearer") && !value.is_empty() && value.len() <= 128
        })
        .map(|(_, value)| value)
        .ok_or(AuthError::Unauthenticated)
}

pub fn field<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, Error> {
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

#[cfg(test)]
mod bounds_tests {
    use super::*;

    #[test]
    fn owner_header_classes_defer_proof_refusal_until_admission() {
        let names = [
            "checklist-device-id",
            "checklist-challenge-id",
            "checklist-signature",
        ];
        for mask in 1..8 {
            let headers = invalid_proof_headers(names, mask);
            assert!(
                owner_headers(&headers)
                    .expect("defer invalid proof")
                    .is_none()
            );
        }
        let mut duplicate = HeaderMap::new();
        duplicate.append(names[0], HeaderValue::from_static("device"));
        duplicate.append(names[0], HeaderValue::from_static("device"));
        assert!(
            owner_headers(&duplicate)
                .expect("defer duplicate proof")
                .is_none()
        );
        assert!(
            owner_headers(&HeaderMap::new())
                .expect("absent proof")
                .is_none()
        );
        let mut valid = HeaderMap::new();
        valid.insert(names[0], HeaderValue::from_static("device"));
        valid.insert(
            names[1],
            HeaderValue::from_static("00000000-0000-0000-0000-000000000001"),
        );
        let signature = checklist_domain::identity::encode_secret(&[0; 64]);
        valid.insert(
            names[2],
            HeaderValue::from_str(&signature).expect("wire signature"),
        );
        assert!(owner_headers(&valid).expect("complete proof").is_some());
    }

    fn invalid_proof_headers(names: [&'static str; 3], mask: u8) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (index, name) in names.into_iter().enumerate() {
            if mask & (1 << index) != 0 {
                headers.insert(name, HeaderValue::from_static("invalid"));
            }
        }
        headers
    }

    #[test]
    fn eight_issue_slots_are_bounded_and_released() {
        let slots = Semaphore::new(REAUTH_ISSUE_SLOTS);
        let permits: Vec<_> = (0..8)
            .map(|_| issue_slot(Route::OwnerReauthChallenge, &slots).expect("eight slots"))
            .collect();
        let refused = issue_slot(Route::OwnerReauthChallenge, &slots).expect_err("at capacity");
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()[header::CACHE_CONTROL], "no-store");
        for (_, route) in UNSCOPED_ROUTES {
            if !matches!(route, Route::OwnerReauthChallenge) {
                assert!(issue_slot(*route, &slots).expect("other route").is_none());
            }
        }
        drop(permits);
        assert!(
            issue_slot(Route::OwnerReauthChallenge, &slots)
                .expect("released")
                .is_some()
        );
    }

    #[tokio::test]
    async fn proof_refusal_has_no_command_receipt_fields() {
        let (parts, _) = Request::builder()
            .header("checklist-command-id", Uuid::new_v4().to_string())
            .body(axum::body::Body::empty())
            .expect("request fixture")
            .into_parts();
        let response = project_result(
            |_, value| axum::Json(value.clone()).into_response(),
            &parts,
            Err(Error::OwnerProofRefused.into()),
        );
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = to_bytes(response.into_body(), AUTH_BODY_BYTES)
            .await
            .expect("bounded reply");
        let reply: Value = serde_json::from_slice(&bytes).expect("JSON reply");
        assert_eq!(reply["error"]["code"], "OWNER_PROOF_REFUSED");
        assert!(reply.get("command_id").is_none());
        assert!(reply.get("command_outcome").is_none());
    }
}
