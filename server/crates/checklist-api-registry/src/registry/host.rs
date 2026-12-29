use super::Registry;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::Response,
};
use checklist_api::base::{framing::JsonFrame, limits::KIB};
use checklist_api_base::StrictJson;
use checklist_api_identity::desktop_observations::{PreDecodedHostBody, read_host_body};
use checklist_api_identity::t3_host::{LEASE_PATH, OBSERVATIONS_PATH};
use checklist_api_registry_core::bearer;
use checklist_store_agent_service::agents::t3::METHOD;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

enum Dispatch {
    Desktop(Option<Bytes>, Option<Value>),
    Machine(Value),
}

#[derive(Deserialize)]
struct PeekHost<'a> {
    #[serde(default)]
    kind: Option<&'a str>,
    #[serde(default)]
    observation: Option<PeekObs<'a>>,
}

#[derive(Deserialize)]
struct PeekObs<'a> {
    #[serde(default)]
    kind: Option<&'a str>,
}

pub(super) fn router(registry: Registry) -> Router {
    checklist_api_identity::desktop_observations::router(
        registry.core.config().identity.clone(),
        registry.core.respond(),
    )
    .route_layer(middleware::from_fn_with_state(registry, dispatch))
}

async fn dispatch(State(registry): State<Registry>, request: Request, next: Next) -> Response {
    if request.method() != Method::POST
        || !matches!(request.uri().path(), LEASE_PATH | OBSERVATIONS_PATH)
    {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let frame = parts.extensions.get::<Arc<JsonFrame>>().cloned();
    let result = dispatch_request(&registry, &parts, frame, body).await;
    match result {
        Ok(Dispatch::Machine(data)) => registry.core.json(
            &parts.extensions,
            &json!({"data":data,"request_id":uuid::Uuid::new_v4()}),
            StatusCode::OK,
        ),
        Ok(Dispatch::Desktop(bytes, decoded)) => {
            if let Some(val) = decoded {
                parts.extensions.insert(PreDecodedHostBody(val));
            }
            let next_body = bytes.map_or_else(Body::empty, Body::from);
            next.run(Request::from_parts(parts, next_body)).await
        }
        Err(error) => registry.core.reject(&parts.extensions, error),
    }
}

async fn dispatch_request(
    registry: &Registry,
    parts: &axum::http::request::Parts,
    frame: Option<Arc<JsonFrame>>,
    body: Body,
) -> Result<Dispatch, AuthError> {
    let access = bearer(&parts.headers)?;
    let path = parts.uri.path();
    if let Some(frame) = frame {
        if frame.as_bytes().len() > 128 * KIB || frame.decoded_charge() > 512 * KIB {
            return Err(Error::InvalidInput.into());
        }
        return dispatch_frame(registry, access, path, &frame).await;
    }
    let bytes = read_host_body(body).await?;
    let StrictJson(input) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    dispatch_observation(registry, access, path, input, bytes).await
}

enum HostRoute {
    T3Lease,
    T3Observe,
    Handoff,
    Desktop,
}

fn classify_host(path: &str, kind: Option<&str>, obs_kind: Option<&str>) -> HostRoute {
    match (path, kind) {
        (LEASE_PATH, Some(METHOD)) => HostRoute::T3Lease,
        (
            OBSERVATIONS_PATH,
            Some("t3_thread_start_authorize" | "t3_thread_start_result" | "t3_thread_verified"),
        ) => HostRoute::T3Observe,
        (OBSERVATIONS_PATH, _)
            if matches!(
                obs_kind,
                Some("codex_handoff_start" | "codex_handoff_owner_send")
            ) =>
        {
            HostRoute::Handoff
        }
        _ => HostRoute::Desktop,
    }
}

async fn dispatch_frame(
    registry: &Registry,
    access: &str,
    path: &str,
    frame: &JsonFrame,
) -> Result<Dispatch, AuthError> {
    let text = frame.as_str();
    let peek: PeekHost<'_> = serde_json::from_str(text).map_err(|_| Error::InvalidInput)?;
    let obs_kind = peek.observation.and_then(|o| o.kind);
    let data = match classify_host(path, peek.kind, obs_kind) {
        HostRoute::T3Lease => {
            registry
                .core
                .t3()
                .lease(access, parse_t3_str(text)?)
                .await?
        }
        HostRoute::T3Observe => {
            registry
                .core
                .t3()
                .observe(access, parse_t3_str(text)?)
                .await?
        }
        HostRoute::Handoff => {
            let input: Value = serde_json::from_str(text).map_err(|_| Error::InvalidInput)?;
            checklist_api::native_handoff::observe(&registry.core.config().identity, access, input)
                .await?
        }
        HostRoute::Desktop => return Ok(Dispatch::Desktop(None, None)),
    };
    Ok(Dispatch::Machine(data))
}

fn parse_t3_str<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, Error> {
    check_t3_len(text.len())?;
    serde_json::from_str(text).map_err(|_| Error::InvalidInput)
}

async fn dispatch_observation(
    registry: &Registry,
    access: &str,
    path: &str,
    input: Value,
    bytes: Bytes,
) -> Result<Dispatch, AuthError> {
    let obs_kind =
        checklist_api::native_handoff::is_observation(&input).then_some("codex_handoff_start");
    let data = match classify_host(path, input["kind"].as_str(), obs_kind) {
        HostRoute::T3Lease => {
            check_t3_len(bytes.len())?;
            let req = serde_json::from_value(input).map_err(|_| Error::InvalidInput)?;
            registry.core.t3().lease(access, req).await?
        }
        HostRoute::T3Observe => {
            check_t3_len(bytes.len())?;
            let req = serde_json::from_value(input).map_err(|_| Error::InvalidInput)?;
            registry.core.t3().observe(access, req).await?
        }
        HostRoute::Handoff => {
            checklist_api::native_handoff::observe(&registry.core.config().identity, access, input)
                .await?
        }
        HostRoute::Desktop => return Ok(Dispatch::Desktop(None, Some(input))),
    };
    Ok(Dispatch::Machine(data))
}

fn check_t3_len(len: usize) -> Result<(), Error> {
    if len > 8 * KIB {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
