//! Bounded workspace read for the owner's Needs You surface.

use crate::identity::ProjectResponse;
use axum::{
    Router,
    extract::{Query, Request, State},
    http::StatusCode,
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
pub const OWNER_PATH: &str = "/v1/owner/workspace";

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
    Router::new()
        .route(PATH, get(read))
        .route(OWNER_PATH, get(read))
        .with_state(Workspace {
        store,
        identity,
        cursors: Arc::new(cursors),
        respond,
    })
}

async fn read(State(state): State<Workspace>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let access = checklist_api_base::headers::agent_bearer(&parts.headers)?;
        read_surface(&state, access, &parts.uri).await
    }
    .await;
    let (status, body) = match result {
        Ok(data) => (StatusCode::OK, json!({"data":data})),
        Err(error) => {
            let status = checklist_api_base::headers::agent_error_status(&error);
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
    checklist_api_base::http_reply::project_no_store(
        state.respond,
        &parts.extensions,
        status,
        &body,
    )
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
