//! The owner-device Agents reads. Application composition lives in the registry.

pub mod t3;

use crate::{
    base::limits::PART_BYTES,
    base::{BoundedRawOutput, ReserveOutput},
    identity::ProjectResponse,
};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, Query, Request, State, rejection::QueryRejection},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use checklist_store_agent_service::agents::{ReceivedQuery, RosterQuery};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{ReadError, ResourceView};
use checklist_store_runtime::identity::IdentityService;
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc};
use tokio::sync::OwnedSemaphorePermit;

pub const ROSTER_PATH: &str = "/v1/agents";
pub const RECEIVED_PATH: &str = "/v1/agents/{session_id}/received";

#[derive(Clone)]
struct AgentReads {
    identity: Arc<IdentityService>,
    cursor_key: [u8; 32],
    respond: ProjectResponse,
    reserve: ReserveOutput,
}

pub fn router(
    identity: Arc<IdentityService>,
    cursor_key: [u8; 32],
    respond: ProjectResponse,
    reserve: ReserveOutput,
) -> Router {
    Router::new()
        .route(ROSTER_PATH, get(roster))
        .route(RECEIVED_PATH, get(received))
        .with_state(AgentReads {
            identity,
            cursor_key,
            respond,
            reserve,
        })
}

async fn roster(
    State(state): State<AgentReads>,
    query: Result<Query<RosterQuery>, QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let access = bearer(&parts.headers)?;
        let Query(query) = query.map_err(|_| Error::InvalidInput)?;
        checklist_store_runtime::agents::roster(
            state.identity.clone(),
            access,
            &query,
            &state.cursor_key,
        )
        .await
    }
    .await;
    match result {
        Ok(view) => state.view(&parts.extensions, &parts.headers, view),
        Err(error) => state.error(&parts.extensions, error.into()),
    }
}

async fn received(
    State(state): State<AgentReads>,
    Path(session): Path<String>,
    query: Result<Query<ReceivedQuery>, QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let Ok(access) = bearer(&parts.headers) else {
        return state.error(&parts.extensions, AuthError::Unauthenticated.into());
    };
    let Ok(Query(query)) = query else {
        return state.error(&parts.extensions, Error::InvalidInput.into());
    };
    if query.message_id.is_some() {
        return match checklist_store_runtime::agents::received_body(
            state.identity.clone(),
            access,
            &session,
            &query,
            |bytes| (state.reserve)(&parts.extensions, bytes),
        )
        .await
        {
            Ok((body, permit)) => state.text(body, permit),
            Err(error) => state.error(&parts.extensions, error),
        };
    }
    match checklist_store_runtime::agents::received(
        state.identity.clone(),
        access,
        &session,
        &query,
        &state.cursor_key,
    )
    .await
    {
        Ok(view) => state.view(&parts.extensions, &parts.headers, view),
        Err(error) => state.error(&parts.extensions, error.into()),
    }
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !token.is_empty()
                && token.len() <= 256
                && !token.contains(' ')
                && values.next().is_none()
        })
        .map(|(_, token)| token)
        .ok_or(AuthError::Unauthenticated)
}

impl AgentReads {
    fn view(&self, extensions: &Extensions, headers: &HeaderMap, view: ResourceView) -> Response {
        let has_cursor = view.data["next_cursor"].is_string();
        let matches = !has_cursor
            && headers.get_all(header::IF_NONE_MATCH).iter().any(|field| {
                field.to_str().is_ok_and(|tags| {
                    tags.split(',')
                        .map(str::trim)
                        .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == view.etag)
                })
            });
        let mut response = if matches {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            (self.respond)(extensions, &json!({"data":view.data}))
        };
        if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
            if let Ok(etag) = HeaderValue::from_str(&view.etag) {
                response.headers_mut().insert(header::ETAG, etag);
            }
            let policy = if has_cursor {
                "no-store"
            } else {
                "private, no-cache"
            };
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(policy));
        }
        response
    }

    fn text(&self, body: String, permit: OwnedSemaphorePermit) -> Response {
        struct TextBytes(String, OwnedSemaphorePermit);
        impl AsRef<[u8]> for TextBytes {
            fn as_ref(&self) -> &[u8] {
                let _permit = &self.1;
                self.0.as_bytes()
            }
        }
        let bytes = Bytes::from_owner(TextBytes(body, permit));
        let stream = futures_util::stream::unfold(bytes, |mut remaining| async move {
            if remaining.is_empty() {
                return None;
            }
            let frame = remaining.split_to(remaining.len().min(PART_BYTES));
            Some((Ok::<_, Infallible>(frame), remaining))
        });
        let mut response = Response::new(Body::from_stream(stream));
        response.extensions_mut().insert(BoundedRawOutput);
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        no_store(&mut response);
        response
    }

    fn error(&self, extensions: &Extensions, error: ReadError) -> Response {
        let (status, code, details) = match error {
            ReadError::Rule("FILE_TOO_LARGE", details) => {
                (StatusCode::PAYLOAD_TOO_LARGE, "FILE_TOO_LARGE", details)
            }
            ReadError::Rule("PROJECTION_BUSY", details) => {
                (StatusCode::TOO_MANY_REQUESTS, "PROJECTION_BUSY", details)
            }
            ReadError::Rule(code, details) => (StatusCode::CONFLICT, code, details),
            ReadError::Auth(error) => {
                let status = match &error {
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
                    _ => StatusCode::CONFLICT,
                };
                (status, error.code(), json!({}))
            }
        };
        self.json_error(extensions, status, code, details)
    }

    fn json_error(
        &self,
        extensions: &Extensions,
        status: StatusCode,
        code: &str,
        details: Value,
    ) -> Response {
        let mut response = (self.respond)(
            extensions,
            &json!({"error":{"code":code,"details":details}}),
        );
        if response.status().is_success() {
            *response.status_mut() = status;
        }
        no_store(&mut response);
        response
    }
}

fn no_store(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}
