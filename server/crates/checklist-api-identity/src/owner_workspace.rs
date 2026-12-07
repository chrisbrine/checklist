//! Bounded workspace read for the owner's Needs You surface.

use crate::identity::ProjectResponse;
use axum::{
    Router,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::{
    Store,
    identity::IdentityService,
    owner_inbox::{
        WorkspaceActivityQuery, WorkspaceAdmissionQuery, WorkspaceCursorKey,
        WorkspaceOverviewQuery, WorkspaceQuery, WorkspaceRead, WorkspaceRequestSearch,
        overview_surface, workspace,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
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

async fn read(State(state): State<Workspace>, request: Request) -> Response {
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
        read_surface(&state, access, &parts.uri).await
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

#[derive(Deserialize)]
struct Surface {
    surface: String,
    text: Option<String>,
}

async fn read_surface(
    state: &Workspace,
    access: &str,
    uri: &axum::http::Uri,
) -> Result<serde_json::Value, AuthError> {
    let Surface { surface, text } = parse_query(uri)?;
    match surface.as_str() {
        "admission" => {
            let query: WorkspaceAdmissionQuery = parse_query(uri)?;
            read_projection(state, access, WorkspaceRead::Admission(&query)).await
        }
        "activity" => {
            let query: WorkspaceActivityQuery = parse_query(uri)?;
            read_projection(state, access, WorkspaceRead::Activity(&query)).await
        }
        "requests" if text.is_some() => {
            let query: WorkspaceRequestSearch = parse_query(uri)?;
            read_projection(state, access, WorkspaceRead::RequestSearch(&query)).await
        }
        surface if overview_surface(surface) => {
            let query: WorkspaceOverviewQuery = parse_query(uri)?;
            read_projection(state, access, WorkspaceRead::Overview(&query)).await
        }
        _ => {
            let query: WorkspaceQuery = parse_query(uri)?;
            read_projection(state, access, WorkspaceRead::Requests(&query)).await
        }
    }
}

fn parse_query<T: DeserializeOwned>(uri: &axum::http::Uri) -> Result<T, Error> {
    Query::<T>::try_from_uri(uri)
        .map(|Query(query)| query)
        .map_err(|_| Error::InvalidInput)
}

async fn read_projection(
    state: &Workspace,
    access: &str,
    query: WorkspaceRead<'_>,
) -> Result<serde_json::Value, AuthError> {
    workspace(
        &state.store,
        state.identity.clone(),
        access,
        query,
        &state.cursors,
    )
    .await
}
