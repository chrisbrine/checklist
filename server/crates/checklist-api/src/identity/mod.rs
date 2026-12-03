//! Client identity routes and signed command extraction. Local recovery and
//! first-owner approval are capabilities of the restricted operator channel.

mod strict_json;

use crate::base::limits::{KIB, decoded_json_charge};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentPurpose, EnrollmentTarget, MachineApproval,
    Signature,
};
use checklist_store::{
    Error,
    admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal},
    identity::{
        AgentEnroll, AuthError, IdentityService, Mutation, OwnerHeaders, PairFinish, PairStart,
        ReauthenticateFinish, RefreshFinish, SetupChallenge, SetupFinish,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;
pub(crate) use strict_json::StrictJson;
use tokio::sync::Semaphore;
use uuid::Uuid;

const AUTH_BODY_BYTES: usize = 192 * KIB;
const AUTH_DECODE_BYTES: usize = 1024 * KIB;
const REAUTH_ISSUE_SLOTS: usize = 8;
pub(crate) const OWNER_REAUTH_CHALLENGE: &str = "/v1/auth/owner/reauth/challenge";
pub(crate) const OWNER_REAUTH_FINISH: &str = "/v1/auth/owner/reauth/finish";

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

pub fn router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    let state = Routes {
        service,
        project,
        reauth_issue_slots: Arc::new(Semaphore::new(REAUTH_ISSUE_SLOTS)),
    };
    let mut router = Router::new();
    for (path, route) in [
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
    ] {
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
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        let bytes = to_bytes(body, AUTH_BODY_BYTES)
            .await
            .map_err(|_| Error::InvalidInput)?;
        decoded_json_charge(&bytes, AUTH_DECODE_BYTES).map_err(|_| Error::InvalidInput)?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice::<StrictJson>(&bytes)
                .map_err(|_| Error::InvalidInput)?
                .0
        };
        dispatch(&state.service, route, issuer, project, &parts.headers, body).await
    }
    .await;

    let (status, value) = match result {
        Ok(value) => (StatusCode::OK, value),
        Err(AuthError::Store(Error::ReceiptUnavailable { command_id, .. })) => {
            return crate::registry::receipt_unavailable_response(&command_id);
        }
        Err(error) => {
            let status = status(&error);
            let command_id = field(&parts.headers, "checklist-command-id")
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
    let mut response = (state.project)(&parts.extensions, &value);
    if status.is_success() && !response.status().is_success()
        && let Some(id) = value["command_id"].as_str()
    {
        return crate::registry::receipt_unavailable_response(id);
    }
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn dispatch(
    service: &Arc<IdentityService>,
    route: Route,
    issuer: Option<&str>,
    project: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    match route {
        Route::PairChallenge(audience) => data(
            service
                .pair_challenge(audience, typed::<PairStart>(body)?)
                .await?,
        ),
        Route::PairFinish(audience) => data(
            service
                .finish_pair(audience, typed::<PairFinish>(body)?)
                .await?,
        ),
        Route::OwnerChallenge => {
            let request: OwnerChallenge = typed(body)?;
            data(
                service
                    .owner_challenge(
                        bearer(headers)?,
                        &request.method,
                        request.project_id.as_deref(),
                        request.command_id,
                        request.payload_sha256,
                    )
                    .await?,
            )
        }
        Route::OwnerReauthChallenge => {
            let request: ReauthenticateStart = typed(body)?;
            data(service.reauth_challenge(&request.issuer_id).await?)
        }
        Route::OwnerReauthFinish => data(
            service
                .finish_reauth(typed::<ReauthenticateFinish>(body)?)
                .await?,
        ),
        Route::AgentChallenge => {
            let access = bearer(headers)?;
            if body.get("setup").is_some() {
                data(
                    service
                        .project_setup_challenge(access, typed::<SetupChallenge>(body)?)
                        .await?,
                )
            } else {
                let binding: BrokerBinding = typed(body)?;
                data(crate::host_attestation::challenge(service, access, &binding).await?)
            }
        }
        Route::AgentEnroll => {
            let access = bearer(headers)?;
            if body.get("setup").is_some() {
                data(
                    service
                        .finish_project_setup(access, typed::<SetupFinish>(body)?)
                        .await?,
                )
            } else {
                data(
                    crate::host_attestation::enroll(service, access, typed::<AgentEnroll>(body)?)
                        .await?,
                )
            }
        }
        Route::RefreshChallenge => {
            empty(&body)?;
            data(service.refresh_challenge(bearer(headers)?).await?)
        }
        Route::RefreshFinish => data(
            crate::host_attestation::refresh(service, bearer(headers)?, typed::<RefreshFinish>(body)?)
                .await?,
        ),
        Route::Mint => {
            empty(&body)?;
            let token = bearer(headers)?;
            let audience = match token.split_once('.').map(|(audience, _)| audience) {
                Some("owner") => Audience::Owner,
                Some("agent") => Audience::Agent,
                Some("machine") => Audience::Machine,
                _ => return Err(AuthError::Unauthenticated),
            };
            let admission = service.mint(token, audience).await?;
            Ok(
                json!({"command_id":admission.command_id.as_uuid(),"command_admission":admission.proof()}),
            )
        }
        Route::OwnerEnrollment | Route::MachineEnrollment | Route::KeyApproval => {
            let request: Enrollment = typed(body)?;
            let requested = match route {
                Route::OwnerEnrollment => EnrollmentPurpose::AdditionalOwner,
                Route::MachineEnrollment => EnrollmentPurpose::MachineEnroll,
                Route::KeyApproval => {
                    if issuer != Some(request.target.issuer_id.as_str())
                        || !matches!(
                            request.purpose,
                            EnrollmentPurpose::MachineKeyRotation
                                | EnrollmentPurpose::OwnerKeyRotation
                        )
                    {
                        return Err(Error::InvalidInput.into());
                    }
                    request.purpose
                }
                _ => unreachable!("matched enrollment routes"),
            };
            if request.purpose != requested {
                return Err(Error::InvalidInput.into());
            }
            let signature = owner_headers(headers)?;
            let (receipt, issued) = service
                .approve_enrollment(
                    bearer(headers)?,
                    mutation(headers, signature.as_ref())?,
                    request.target,
                    request.machine,
                    requested,
                )
                .await?;
            receipt_json(receipt, issued.map(|item| json!(item)))
        }
        Route::RevokeIssuer | Route::RevokeGrant => {
            empty(&body)?;
            let signature = owner_headers(headers)?;
            let signed = mutation(headers, signature.as_ref())?;
            let token = bearer(headers)?;
            let issuer = issuer.ok_or(Error::InvalidInput)?;
            let receipt = if let Some(project) = project {
                service.revoke_grant(token, signed, project, issuer).await?
            } else {
                service.revoke_issuer(token, signed, issuer).await?
            };
            receipt_json(receipt, None)
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerChallenge {
    method: String,
    project_id: Option<String>,
    command_id: Uuid,
    payload_sha256: Digest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReauthenticateStart {
    issuer_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    purpose: EnrollmentPurpose,
    target: EnrollmentTarget,
    machine: Option<MachineApproval>,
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

fn mutation<'a>(
    headers: &'a HeaderMap,
    signature: Option<&'a OwnerHeaders>,
) -> Result<Mutation<'a>, Error> {
    Ok(Mutation {
        command_id: field(headers, "checklist-command-id")?.ok_or(Error::AdmissionRequired)?,
        admission: field(headers, "checklist-command-admission")?,
        signature,
    })
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, value)| {
            scheme.eq_ignore_ascii_case("bearer") && !value.is_empty() && value.len() <= 128
        })
        .map(|(_, value)| value)
        .ok_or(AuthError::Unauthenticated)
}

fn field<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, Error> {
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

fn typed<T: DeserializeOwned>(body: Value) -> Result<T, Error> {
    serde_json::from_value(body).map_err(|_| Error::InvalidInput)
}

fn empty(body: &Value) -> Result<(), Error> {
    if body.is_null() || body.as_object().is_some_and(|fields| fields.is_empty()) {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

fn data(value: impl Serialize) -> Result<Value, AuthError> {
    let value = serde_json::to_value(value).map_err(|_| Error::Conflict)?;
    Ok(json!({"data":value}))
}

fn receipt_json(receipt: Receipt, capability: Option<Value>) -> Result<Value, AuthError> {
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) = receipt.outcome
    else {
        return Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into());
    };
    Ok(
        json!({"data":capability.unwrap_or(value),"command_id":receipt.command_id,"command_outcome":"succeeded"}),
    )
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
