mod input;
mod watch;

use crate::browser::{BrowserApi, harden, reject};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_domain::browser_media::{self as wire, Selector};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::media_intake::BrowserMedia;
use serde_json::json;
use tokio::sync::watch::Receiver;

#[derive(Clone)]
struct Media {
    browser: BrowserApi,
    service: BrowserMedia,
}

pub fn router(browser: BrowserApi, service: BrowserMedia, wakes: Receiver<Option<u64>>) -> Router {
    let state = Media { browser, service };
    Router::new()
        .route(wire::RESOLVE, post(resolve))
        .route(wire::ATTACHMENT, post(attachment))
        .route(wire::ORIGINAL, post(original))
        .route(wire::RELEASE, post(release))
        .route(wire::ICON_LEASE, get(icon))
        .with_state(state.clone())
        .merge(watch::router(state, wakes))
}

async fn resolve(State(media): State<Media>, request: Request) -> Response {
    reply(resolve_body(media, request).await)
}

async fn resolve_body(media: Media, request: Request) -> Result<wire::Resolved, AuthError> {
    let (parts, body) = request.into_parts();
    let auth = media.browser.reader(&parts.headers)?;
    let selector = input::json(&parts.uri, body).await?;
    media.service.resolve(&auth, &selector).await
}

async fn attachment(State(media): State<Media>, request: Request) -> Response {
    bounded_lease(lease(media, request, "attachment")).await
}

async fn original(State(media): State<Media>, request: Request) -> Response {
    bounded_lease(lease(media, request, "media_original")).await
}

async fn lease(media: Media, request: Request, kind: &str) -> Result<wire::Lease, AuthError> {
    let (parts, body) = request.into_parts();
    let auth = media.browser.reader(&parts.headers)?;
    let (selector, range) = input::lease(&parts.uri, body, kind).await?;
    media.service.lease(&auth, selector, range).await
}

async fn icon(
    State(media): State<Media>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    bounded_lease(icon_lease(media, project, request)).await
}

async fn icon_lease(
    media: Media,
    project_id: String,
    request: Request,
) -> Result<wire::Lease, AuthError> {
    let (parts, _) = request.into_parts();
    let auth = media.browser.reader(&parts.headers)?;
    let Query(input) =
        Query::<input::Icon>::try_from_uri(&parts.uri).map_err(|_| Error::InvalidInput)?;
    let selector = Selector::ProjectIcon {
        project_id,
        object_id: input.object_id,
        object_version: input.object_version,
        sha256: input.sha256,
    };
    media.service.lease(&auth, selector, None).await
}

async fn release(State(media): State<Media>, request: Request) -> Response {
    reply(release_body(media, request).await)
}

async fn release_body(media: Media, request: Request) -> Result<wire::Closed, AuthError> {
    let (parts, body) = request.into_parts();
    let input = input::json(&parts.uri, body).await?;
    if let Some(secret) = input::secret(&parts.headers)? {
        return media.service.release(&input, Err(secret)).await;
    }
    let auth = media.browser.reader(&parts.headers)?;
    media.service.release(&input, Ok(&auth)).await
}

async fn bounded_lease(
    call: impl std::future::Future<Output = Result<wire::Lease, AuthError>>,
) -> Response {
    match tokio::time::timeout(std::time::Duration::from_secs(30), call).await {
        Ok(result) => reply(result),
        Err(_) => harden(StatusCode::SERVICE_UNAVAILABLE.into_response()),
    }
}

fn reply<T: serde::Serialize>(result: Result<T, AuthError>) -> Response {
    match result {
        Ok(data) => {
            let mut response = (StatusCode::OK, Json(json!({"data":data}))).into_response();
            response
                .extensions_mut()
                .insert(checklist_api_base::BoundedRawOutput);
            harden(response)
        }
        Err(error) => reject(error),
    }
}
