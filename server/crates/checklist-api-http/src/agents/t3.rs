//! T3 messages on the existing machine lease and observation routes.

use crate::identity::{ProjectResponse, StrictJson};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::post,
};
use checklist_store_agent_service::agents::t3::{HostObservation, LeaseRequest};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::agents::t3::T3;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub const LEASE_PATH: &str = "/v1/host/deliveries/lease";
pub const OBSERVATIONS_PATH: &str = "/v1/host/observations";
const MAX_HOST_BODY: usize = 8 * 1024;

#[derive(Clone)]
struct Host {
    service: T3,
    respond: ProjectResponse,
}

/// 3I owns the public route registry. Merge this T3 branch into the existing
/// machine route dispatch when another typed host capability shares the paths.
pub fn router(service: T3, respond: ProjectResponse) -> Router {
    Router::new()
        .route(LEASE_PATH, post(lease))
        .route(OBSERVATIONS_PATH, post(observe))
        .with_state(Host { service, respond })
}

async fn lease(State(host): State<Host>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        let access = machine_bearer(&parts.headers)?;
        let input = read::<LeaseRequest>(body).await?;
        host.service.lease(access, input).await
    }
    .await;
    response(&host, &parts.extensions, result)
}

async fn observe(State(host): State<Host>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        let access = machine_bearer(&parts.headers)?;
        let input = read::<HostObservation>(body).await?;
        host.service.observe(access, input).await
    }
    .await;
    response(&host, &parts.extensions, result)
}

async fn read<T: DeserializeOwned>(body: axum::body::Body) -> Result<T, Error> {
    let raw = to_bytes(body, MAX_HOST_BODY)
        .await
        .map_err(|_| Error::InvalidInput)?;
    let StrictJson(value) = serde_json::from_slice(&raw).map_err(|_| Error::InvalidInput)?;
    serde_json::from_value(value).map_err(|_| Error::InvalidInput)
}

fn machine_bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    let token = super::bearer(headers)?;
    if token.starts_with("owner.access.") || token.starts_with("agent.access.") {
        return Err(Error::Unauthorized.into());
    }
    Ok(token)
}

fn response(
    host: &Host,
    extensions: &axum::http::Extensions,
    result: Result<Value, AuthError>,
) -> Response {
    let (status, value) = match result {
        Ok(data) => (StatusCode::OK, json!({"data":data})),
        Err(error) => {
            let status = match error {
                AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
                AuthError::Store(Error::Unauthorized) => StatusCode::FORBIDDEN,
                AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
                AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
                AuthError::Store(
                    Error::Database(_)
                    | Error::Migration(_)
                    | Error::Fenced
                    | Error::ContinuityUnproved,
                ) => StatusCode::SERVICE_UNAVAILABLE,
                AuthError::Store(_) => StatusCode::CONFLICT,
            };
            (status, json!({"error":{"code":error.code(),"details":{}}}))
        }
    };
    let mut response = (host.respond)(extensions, &value);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    super::no_store(&mut response);
    response
}
