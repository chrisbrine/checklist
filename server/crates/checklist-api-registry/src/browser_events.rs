//! Browser SSE event stream router for private web gateway ingress (`CL-552`, `CL-1020`).

use axum::{
    Router,
    extract::{Query, Request, State},
    response::Response,
    routing::get,
};
use checklist_api::activity::{EVENTS_PATH, SEND_BUDGET};
use checklist_api_identity::browser::{BrowserApi, harden, reject};
use checklist_store_core::Error;
use serde::Deserialize;
use tokio::sync::watch;

#[derive(Clone)]
struct StateData {
    api: BrowserApi,
    events: crate::Events,
    wakes: watch::Receiver<Option<u64>>,
}

pub fn router(
    api: BrowserApi,
    events: crate::Events,
    wakes: watch::Receiver<Option<u64>>,
) -> Router {
    Router::new()
        .route(EVENTS_PATH, get(stream))
        .with_state(StateData { api, events, wakes })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    cursor: Option<String>,
    project_id: Option<String>,
}

async fn stream(
    State(state): State<StateData>,
    input: Result<Query<Input>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = tokio::time::timeout(SEND_BUDGET, async {
        let Query(input) = input.map_err(|_| Error::InvalidInput)?;
        let auth = state
            .api
            .stream_authority(&parts.headers, input.project_id)
            .await?;
        let expires = tokio::time::Instant::from_std(auth.expires());
        Ok(state
            .events
            .browser_response(
                auth,
                &parts.headers,
                input.cursor.as_deref(),
                state.wakes,
                expires,
            )
            .await)
    })
    .await;
    harden(match result {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => reject(error),
        Err(_) => {
            axum::response::IntoResponse::into_response(axum::http::StatusCode::SERVICE_UNAVAILABLE)
        }
    })
}
