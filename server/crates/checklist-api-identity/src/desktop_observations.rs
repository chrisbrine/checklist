//! The HTTPS surface for trusted native host brokers.

pub mod witnesses;

pub const HINTS_PATH: &str = "/v1/host/deliveries/hints";

/// Carries an already-validated body from the host observation multiplexer to avoid re-parsing.
#[derive(Clone)]
pub struct PreDecodedHostBody(pub Value);

use crate::{
    base::{
        framing::JsonFrame,
        limits::{KIB, decoded_json_charge},
    },
    identity::ProjectResponse,
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::post,
};
use checklist_domain::json_input;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::IdentityService;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub use checklist_store_runtime::desktop_observations::{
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

/// Read and charge an unframed host observation or delivery request body (128 KiB / 512 KiB).
pub async fn read_host_body(body: axum::body::Body) -> Result<axum::body::Bytes, Error> {
    let bytes = to_bytes(body, 128 * KIB)
        .await
        .map_err(|_| Error::InvalidInput)?;
    decoded_json_charge(&bytes, 512 * KIB).map_err(|_| Error::InvalidInput)?;
    Ok(bytes)
}

async fn handle(state: Routes, route: Route, request: Request) -> Response {
    let (mut parts, body) = request.into_parts();
    let Some(bearer) = machine_header(&parts.headers) else {
        return response(
            state,
            &parts.extensions,
            Err(AuthError::Unauthenticated),
            StatusCode::UNAUTHORIZED,
        );
    };
    let result =
        decode_and_dispatch(&state.service, bearer, route, &mut parts.extensions, body).await;
    let status = error_status(&result);
    response(state, &parts.extensions, result, status)
}

async fn decode_and_dispatch(
    service: &IdentityService,
    bearer: &str,
    route: Route,
    extensions: &mut axum::http::Extensions,
    body: axum::body::Body,
) -> Result<Value, AuthError> {
    if let Some(frame) = extensions.get::<Arc<JsonFrame>>() {
        if frame.as_bytes().len() > 128 * KIB || frame.decoded_charge() > 512 * KIB {
            return Err(Error::InvalidInput.into());
        }
        return dispatch(service, bearer, route, StrDecoder(frame.as_str())).await;
    }
    if let Some(PreDecodedHostBody(val)) = extensions.remove::<PreDecodedHostBody>() {
        return dispatch(service, bearer, route, ValueDecoder(val)).await;
    }
    let bytes = read_host_body(body).await?;
    dispatch(service, bearer, route, UniqueBytesDecoder(&bytes)).await
}

fn error_status(result: &Result<Value, AuthError>) -> StatusCode {
    match result {
        Ok(_) => StatusCode::OK,
        Err(AuthError::Unauthenticated) => StatusCode::UNAUTHORIZED,
        Err(AuthError::Store(Error::Unauthorized)) => StatusCode::FORBIDDEN,
        Err(AuthError::Store(Error::InvalidInput)) => StatusCode::BAD_REQUEST,
        Err(AuthError::Store(
            Error::LeaseLost | Error::EffectRequiresReconciliation | Error::Conflict,
        )) => StatusCode::CONFLICT,
        Err(AuthError::Store(Error::NotFound)) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

trait BodyDecoder {
    fn decode<T: DeserializeOwned>(self) -> Result<T, Error>;
}

struct StrDecoder<'a>(&'a str);
impl BodyDecoder for StrDecoder<'_> {
    fn decode<T: DeserializeOwned>(self) -> Result<T, Error> {
        serde_json::from_str(self.0).map_err(|_| Error::InvalidInput)
    }
}

struct UniqueBytesDecoder<'a>(&'a [u8]);
impl BodyDecoder for UniqueBytesDecoder<'_> {
    fn decode<T: DeserializeOwned>(self) -> Result<T, Error> {
        json_input::decode_unique(self.0).map_err(|_| Error::InvalidInput)
    }
}

struct ValueDecoder(Value);
impl BodyDecoder for ValueDecoder {
    fn decode<T: DeserializeOwned>(self) -> Result<T, Error> {
        serde_json::from_value(self.0).map_err(|_| Error::InvalidInput)
    }
}

async fn dispatch<D: BodyDecoder>(
    service: &IdentityService,
    bearer: &str,
    route: Route,
    decoder: D,
) -> Result<Value, AuthError> {
    match route {
        Route::Lease => {
            let request: LeaseRequest = decoder.decode()?;
            service
                .desktop_lease(bearer, &request.target, request.lease)
                .await
        }
        Route::Result(id) => {
            service
                .host_delivery_result(bearer, &id, decoder.decode()?)
                .await
        }
        Route::Observation => {
            let request: ObservationRequest = decoder.decode()?;
            service
                .desktop_observation(bearer, &request.target, request.observation)
                .await
        }
    }
}

pub fn machine_header(headers: &HeaderMap) -> Option<&str> {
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
