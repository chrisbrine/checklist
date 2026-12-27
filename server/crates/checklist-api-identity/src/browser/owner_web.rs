use super::{
    BrowserApi, BrowserProjection, BrowserReadRoute, BrowserRoute, bearer, get, reads, reject,
    routes::OWNER_WEB_PREFIX,
};
use axum::{
    Router,
    extract::{Request, State},
    http::{Method, request::Parts},
    response::Response,
};
use checklist_store_core::{AuthError, DraftReadiness, Error};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{BrowserReadSpec, BrowserResponse, IdentityService},
};
use std::sync::Arc;

use crate::identity::ProjectResponse;

pub fn owner_web_router(
    identity: Arc<IdentityService>,
    key: CursorKey,
    respond: ProjectResponse,
    draft_readiness: DraftReadiness,
) -> Router {
    let mut router = Router::new();
    for path in super::OWNER_WEB_GET_PATHS {
        router = router.route(path, get(read));
    }
    router.with_state(BrowserApi::new(identity, key, respond, draft_readiness))
}

pub fn owner_web_route_allowed(method: &Method, path: &str) -> bool {
    matches!(
        path.strip_prefix(OWNER_WEB_PREFIX).and_then(|path| BrowserRoute::recognize(method, path)),
        Some(BrowserRoute::Read(kind, _)) if kind != BrowserReadRoute::Events
    )
}

async fn read(State(api): State<BrowserApi>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    match project(&api, &parts).await {
        Ok(reply) => reads::respond(api.respond, &parts.extensions, reply),
        Err(error) => reject(error),
    }
}

async fn project(api: &BrowserApi, parts: &Parts) -> Result<BrowserResponse, AuthError> {
    let path = parts
        .uri
        .path()
        .strip_prefix(OWNER_WEB_PREFIX)
        .ok_or(Error::NotFound)?;
    let (path, query, capability) = reads::read_target(parts, path)?;
    if parts.uri.query().is_some_and(escaped_selector) {
        return Err(Error::InvalidInput.into());
    }
    let token = bearer(&parts.headers)?;
    if token.starts_with("browser.") {
        return Err(Error::Unauthorized.into());
    }
    let access = api.identity.project_access();
    let projection = match path.kind {
        BrowserReadRoute::Projects => {
            let cursor = query.get("cursor").map(str::to_owned);
            match query.get("state") {
                None => BrowserProjection::Projects(cursor),
                Some("archived") => BrowserProjection::ArchivedProjects(cursor),
                Some(_) => return Err(Error::InvalidInput.into()),
            }
        }
        BrowserReadRoute::Bootstrap => BrowserProjection::Bootstrap,
        _ => {
            return access
                .owner_web_rich(
                    token,
                    &api.key,
                    BrowserReadSpec {
                        path,
                        query: &query,
                        capability,
                        validator: reads::validator(&parts.headers),
                        draft_readiness: api.draft_readiness,
                    },
                )
                .await;
        }
    };
    access
        .owner_web_read(
            token,
            &api.key,
            projection,
            reads::validator(&parts.headers),
        )
        .await
}

fn escaped_selector(query: &str) -> bool {
    query.split('&').any(|pair| {
        pair.strip_prefix("project_id=")
            .is_some_and(|selector| selector.contains('%'))
    })
}
