mod input;
mod watch;

use crate::browser::{BrowserApi, harden};
use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::{Extensions, StatusCode},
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

pub fn router(browser: BrowserApi, service: BrowserMedia) -> Router {
    let state = Media { browser, service };
    Router::new()
        .route(wire::RESOLVE, post(resolve))
        .route(wire::ATTACHMENT, post(attachment))
        .route(wire::ORIGINAL, post(original))
        .route(wire::RELEASE, post(release))
        .route(wire::ICON_LEASE, get(icon))
        .with_state(state)
}

pub fn watch_router(
    browser: BrowserApi,
    service: BrowserMedia,
    wakes: Receiver<Option<u64>>,
    shutdown: Receiver<bool>,
) -> Router {
    watch::router(Media { browser, service }, wakes, shutdown)
}

async fn resolve(State(media): State<Media>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = resolve_body(&media, &parts, body).await;
    reply(&media.browser, &parts.extensions, result)
}

async fn resolve_body(
    media: &Media,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<wire::Resolved, AuthError> {
    let auth = media.browser.reader(&parts.headers)?;
    let selector = input::json(&parts.uri, body).await?;
    media.service.resolve(&auth, &selector).await
}

async fn attachment(State(media): State<Media>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = lease(&media, &parts, body, "attachment");
    bounded_lease(&media.browser, &parts.extensions, result).await
}

async fn original(State(media): State<Media>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = lease(&media, &parts, body, "media_original");
    bounded_lease(&media.browser, &parts.extensions, result).await
}

async fn lease(
    media: &Media,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
    kind: &str,
) -> Result<wire::Lease, AuthError> {
    let auth = media.browser.reader(&parts.headers)?;
    let (selector, range) = input::lease(&parts.uri, body, kind).await?;
    media.service.lease(&auth, selector, range).await
}

async fn icon(
    State(media): State<Media>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = icon_lease(&media, project, &parts);
    bounded_lease(&media.browser, &parts.extensions, result).await
}

async fn icon_lease(
    media: &Media,
    project_id: String,
    parts: &axum::http::request::Parts,
) -> Result<wire::Lease, AuthError> {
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
    let (parts, body) = request.into_parts();
    let result = release_body(&media, &parts, body).await;
    reply(&media.browser, &parts.extensions, result)
}

async fn release_body(
    media: &Media,
    parts: &axum::http::request::Parts,
    body: axum::body::Body,
) -> Result<wire::Closed, AuthError> {
    let input = input::json(&parts.uri, body).await?;
    if let Some(secret) = input::secret(&parts.headers)? {
        return media.service.release(&input, Err(secret)).await;
    }
    let auth = media.browser.reader(&parts.headers)?;
    media.service.release(&input, Ok(&auth)).await
}

async fn bounded_lease(
    browser: &BrowserApi,
    extensions: &Extensions,
    call: impl std::future::Future<Output = Result<wire::Lease, AuthError>>,
) -> Response {
    match tokio::time::timeout(std::time::Duration::from_secs(30), call).await {
        Ok(result) => reply(browser, extensions, result),
        Err(_) => harden(StatusCode::SERVICE_UNAVAILABLE.into_response()),
    }
}

fn reply<T: serde::Serialize>(
    browser: &BrowserApi,
    extensions: &Extensions,
    result: Result<T, AuthError>,
) -> Response {
    match result {
        Ok(data) => browser.reply(extensions, Ok(json!({"data": data}))),
        Err(error) => browser.reject_in(extensions, error),
    }
}
