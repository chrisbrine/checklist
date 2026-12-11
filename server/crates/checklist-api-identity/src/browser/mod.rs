mod credentials;
mod routes;

pub use routes::{BrowserReadRoute, BrowserRoute};

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{BrowserActivity, BrowserPeer, BrowserProjection, BrowserRequest, IdentityService},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::identity::{ProjectResponse, bearer, field};

#[derive(Clone)]
pub struct BrowserApi {
    identity: Arc<IdentityService>,
    key: CursorKey,
    respond: ProjectResponse,
    origin: Option<String>,
}

impl BrowserApi {
    pub fn new(identity: Arc<IdentityService>, key: CursorKey, respond: ProjectResponse) -> Self {
        Self {
            identity,
            key,
            respond,
            origin: None,
        }
    }

    pub fn for_origin(mut self, origin: &str) -> Self {
        self.origin = Some(origin.to_owned());
        self
    }

    pub fn reads(self) -> Router {
        Router::new()
            .route("/v1/projects", get(simple_read))
            .route("/v1/workspace/bootstrap", get(simple_read))
            .route("/v1/projects/{project_id}/tickets", get(tickets))
            .route(
                "/v1/auth/browser/pair/challenge",
                post(credentials::exchange),
            )
            .route("/v1/auth/browser/pair/finish", post(credentials::exchange))
            .route(
                "/v1/auth/browser/token/challenge",
                post(credentials::exchange),
            )
            .route(
                "/v1/auth/browser/token/refresh",
                post(credentials::exchange),
            )
            .with_state(self)
    }

    pub async fn stream_authority(
        &self,
        headers: &HeaderMap,
        project: Option<String>,
    ) -> Result<BrowserActivity, AuthError> {
        let reader = self.reader(headers)?;
        let project = project
            .as_deref()
            .map(|selector| {
                checklist_domain::browser_selector::decode(selector).ok_or(Error::InvalidInput)
            })
            .transpose()?;
        BrowserActivity::new(self.identity.access_handle(), reader, project).await
    }

    pub async fn reject_published_browser(&self, headers: &HeaderMap) -> Option<Response> {
        let access = bearer(headers).ok()?;
        if !access.starts_with("browser.") {
            return None;
        }
        let result = self.identity.inspect_bearer(access).await;
        Some(reject(
            result.err().unwrap_or_else(|| Error::Unauthorized.into()),
        ))
    }

    pub async fn reject_private_route(&self, headers: &HeaderMap) -> Response {
        match self.reject_published_browser(headers).await {
            Some(response) => response,
            None => reject(Error::Unauthorized.into()),
        }
    }

    pub async fn reject_private_native_bearer(&self, headers: &HeaderMap) -> Option<Response> {
        let token = bearer(headers).ok()?;
        if token.starts_with("browser.") {
            return None;
        }
        let result = self.identity.inspect_bearer(token).await;
        Some(reject(
            result.err().unwrap_or_else(|| Error::Unauthorized.into()),
        ))
    }

    fn reply(&self, extensions: &Extensions, result: Result<Value, AuthError>) -> Response {
        match result {
            Ok(data) => harden((self.respond)(extensions, &data)),
            Err(error) => reject(error),
        }
    }
}

pub fn reject(error: AuthError) -> Response {
    let status = match &error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(Error::Conflict | Error::CursorReset) => StatusCode::CONFLICT,
        AuthError::Store(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    let body = json!({"error":{"code":error.code(),"details":{}}});
    let mut response = (status, Json(body)).into_response();
    response
        .extensions_mut()
        .insert(crate::base::BoundedRawOutput);
    harden(response)
}

pub fn harden(mut response: Response) -> Response {
    if !response.headers().contains_key(header::CACHE_CONTROL) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

impl BrowserApi {
    fn peer<'a>(&self, headers: &'a HeaderMap) -> Result<BrowserPeer<'a>, AuthError> {
        let header = |name| field(headers, name)?.ok_or(AuthError::Unauthenticated);
        let peer = BrowserPeer {
            login: header("x-checklist-web-user")?,
            origin: header("x-checklist-web-origin")?,
            session: header("x-checklist-web-session")?,
        };
        if self.origin.as_deref() != Some(peer.origin) {
            return Err(AuthError::Unauthenticated);
        }
        Ok(peer)
    }

    fn reader(&self, headers: &HeaderMap) -> Result<BrowserRequest, AuthError> {
        let access = bearer(headers)?;
        if !access.starts_with("browser.access.") {
            return Err(Error::Unauthorized.into());
        }
        let peer = self.peer(headers)?;
        Ok(BrowserRequest {
            access: access.to_owned(),
            login: peer.login.to_owned(),
            origin: peer.origin.to_owned(),
            session: peer.session.to_owned(),
        })
    }
}

async fn simple_read(State(api): State<BrowserApi>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        checklist_api_base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
        let auth = api.reader(&parts.headers)?;
        let projection = match BrowserRoute::recognize(&parts.method, parts.uri.path()) {
            Some(BrowserRoute::Read(BrowserReadRoute::Projects, _)) => BrowserProjection::Projects,
            Some(BrowserRoute::Read(BrowserReadRoute::Bootstrap, _)) => {
                BrowserProjection::Bootstrap
            }
            _ => return Err(Error::NotFound.into()),
        };
        api.identity
            .project_access()
            .browser_read(auth, &api.key, projection)
            .await
    }
    .await;
    api.reply(&parts.extensions, result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketQuery {
    cursor: Option<String>,
    limit: Option<i64>,
}

async fn tickets(
    State(api): State<BrowserApi>,
    Path(project): Path<String>,
    input: Result<Query<TicketQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let query = input.map_err(|_| Error::InvalidInput)?.0;
        let auth = api.reader(&parts.headers)?;
        let projection = BrowserProjection::Tickets {
            project: &project,
            token: query.cursor.as_deref(),
            limit: query.limit,
        };
        api.identity
            .project_access()
            .browser_read(auth, &api.key, projection)
            .await
    }
    .await;
    api.reply(&parts.extensions, result)
}
