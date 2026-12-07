//! The existing host HTTPS surface for a trusted Mac broker.

pub const HINTS_PATH: &str = "/v1/host/deliveries/hints";

use crate::{
    base::limits::{KIB, decoded_json_charge},
    identity::{ProjectResponse, StrictJson},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::post,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::IdentityService;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub use checklist_store_native::desktop::{
    ClaudeStatus, DeliveryResult, DesktopProvider, Followup, LeaseAction, Observation, OpenOutcome,
    ProcessProof, RegistryProof, RelayResult, Target,
};

#[derive(Clone)]
struct Routes {
    service: Arc<IdentityService>,
    project: ProjectResponse,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseRequest {
    target: Target,
    lease: LeaseAction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultRequest {
    target: Target,
    effect: DeliveryResult,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservationRequest {
    target: Target,
    observation: Observation,
}

enum Route {
    Lease,
    Result(String),
    Observation,
}

pub fn router(service: Arc<IdentityService>, project: ProjectResponse) -> Router {
    Router::new()
        .route("/v1/host/observations", post(observation))
        .route("/v1/host/deliveries/lease", post(lease))
        .route("/v1/host/deliveries/{delivery_id}/result", post(result))
        .with_state(Routes { service, project })
}

async fn observation(State(state): State<Routes>, request: Request) -> Response {
    handle(state, Route::Observation, request).await
}

async fn lease(State(state): State<Routes>, request: Request) -> Response {
    handle(state, Route::Lease, request).await
}

async fn result(
    State(state): State<Routes>,
    Path(delivery): Path<String>,
    request: Request,
) -> Response {
    handle(state, Route::Result(delivery), request).await
}

async fn handle(state: Routes, route: Route, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let Some(bearer) = machine_header(&parts.headers) else {
        return response(
            state,
            &parts.extensions,
            Err(AuthError::Unauthenticated),
            StatusCode::UNAUTHORIZED,
        );
    };
    let result = async {
        let bytes = to_bytes(body, 128 * KIB)
            .await
            .map_err(|_| Error::InvalidInput)?;
        decoded_json_charge(&bytes, 512 * KIB).map_err(|_| Error::InvalidInput)?;
        let body: StrictJson = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        dispatch(&state.service, bearer, route, body.0).await
    }
    .await;
    let status = match &result {
        Ok(_) => StatusCode::OK,
        Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN,
        Err(AuthError::Store(Error::InvalidInput)) => StatusCode::BAD_REQUEST,
        Err(AuthError::Store(
            Error::LeaseLost | Error::EffectRequiresReconciliation | Error::Conflict,
        )) => StatusCode::CONFLICT,
        Err(AuthError::Store(Error::NotFound)) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    response(state, &parts.extensions, result, status)
}

async fn dispatch(
    service: &IdentityService,
    bearer: &str,
    route: Route,
    body: Value,
) -> Result<Value, AuthError> {
    match route {
        Route::Lease => {
            let request: LeaseRequest = typed(body)?;
            service
                .desktop_lease(bearer, &request.target, request.lease)
                .await
        }
        Route::Result(id) => {
            let request: ResultRequest = typed(body)?;
            let delivery = Uuid::parse_str(&id).map_err(|_| Error::InvalidInput)?;
            if delivery.is_nil() || delivery.to_string() != id {
                return Err(Error::InvalidInput.into());
            }
            service
                .desktop_result(bearer, &request.target, delivery, &request.effect)
                .await
        }
        Route::Observation => {
            let request: ObservationRequest = typed(body)?;
            service
                .desktop_observation(bearer, &request.target, request.observation)
                .await
        }
    }
}

fn typed<T: DeserializeOwned>(body: Value) -> Result<T, Error> {
    serde_json::from_value(body).map_err(|_| Error::InvalidInput)
}

fn machine_header(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    (values.next().is_none()
        && scheme.eq_ignore_ascii_case("bearer")
        && (1..=128).contains(&token.len()))
    .then_some(token)
}

fn response(
    state: Routes,
    extensions: &axum::http::Extensions,
    result: Result<Value, AuthError>,
    status: StatusCode,
) -> Response {
    let id = Uuid::new_v4();
    let value = match result {
        Ok(data) => json!({"data":data, "request_id":id}),
        Err(error) => json!({
            "error":{"code":error.code(),"message":error.code(),"details":{}},
            "request_id":id,
        }),
    };
    let mut response = (state.project)(extensions, &value);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
