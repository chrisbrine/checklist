//! Bounded workspace read for the owner's Needs You surface.

use crate::identity::ProjectResponse;
use axum::{
    Router,
    extract::{Query, Request, State, rejection::QueryRejection},
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_owner_service::owner_inbox::{WorkspaceCursorKey, WorkspaceQuery};
use checklist_store_runtime::{Store, identity::IdentityService, owner_inbox::workspace};
use serde_json::json;
use std::sync::Arc;

pub const PATH: &str = "/v1/workspace";

#[derive(Clone)]
struct Workspace {
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    cursors: Arc<WorkspaceCursorKey>,
    respond: ProjectResponse,
}

pub fn router(
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    cursors: WorkspaceCursorKey,
    respond: ProjectResponse,
) -> Router {
    Router::new().route(PATH, get(read)).with_state(Workspace {
        store,
        identity,
        cursors: Arc::new(cursors),
        respond,
    })
}

async fn read(
    State(state): State<Workspace>,
    query: Result<Query<WorkspaceQuery>, QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let mut values = parts.headers.get_all(header::AUTHORIZATION).iter();
        let value = values.next().and_then(|value| value.to_str().ok());
        let access = value
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, value)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && !value.is_empty()
                    && value.len() <= 256
                    && !value.contains(' ')
            })
            .filter(|_| values.next().is_none())
            .map(|(_, token)| token)
            .ok_or(AuthError::Unauthenticated)?;
        let Query(query) = query.map_err(|_| Error::InvalidInput)?;
        workspace(&state.store, state.identity, access, &query, &state.cursors).await
    }
    .await;
    let (status, body) = match result {
        Ok(data) => (StatusCode::OK, json!({"data":data})),
        Err(error) => {
            let status = match &error {
                AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
                AuthError::Store(error) => match error {
                    Error::Unauthorized => StatusCode::FORBIDDEN,
                    Error::InvalidInput => StatusCode::BAD_REQUEST,
                    Error::NotFound => StatusCode::NOT_FOUND,
                    Error::Database(_)
                    | Error::Migration(_)
                    | Error::Fenced
                    | Error::ContinuityUnproved => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::CONFLICT,
                },
            };
            let details = if matches!(error, AuthError::Store(Error::CursorReset)) {
                json!({"reason":"scope_or_window_changed"})
            } else {
                json!({})
            };
            (
                status,
                json!({"error":{"code":error.code(),"details":details}}),
            )
        }
    };
    let mut response = (state.respond)(&parts.extensions, &body);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
