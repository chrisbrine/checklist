mod claim_vault;
mod credentials;
mod diagnostics;
pub use diagnostics::Observation;
mod owner;
pub use owner::owner_route;
mod owner_native;
mod owner_native_helpers;
pub use owner_native::{delegates_to_native, dispatch_owner_native};
mod owner_web;
pub use owner_web::{owner_web_route_allowed, owner_web_router};
mod reads;
mod routes;

pub use routes::{BrowserReadRoute, BrowserRoute, OWNER_WEB_GET_PATHS};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_store_core::{AuthError, DraftReadiness, Error};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{BrowserActivity, BrowserPeer, BrowserProjection, BrowserRequest, IdentityService},
};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::identity::{ProjectResponse, bearer, field};

#[derive(Clone)]
pub struct BrowserApi {
    identity: Arc<IdentityService>,
    key: CursorKey,
    respond: ProjectResponse,
    draft_readiness: DraftReadiness,
    origin: Option<String>,
    owner_writes: bool,
    claim_vault: Arc<claim_vault::BrowserClaimVault>,
}

impl BrowserApi {
    pub fn new(
        identity: Arc<IdentityService>,
        key: CursorKey,
        respond: ProjectResponse,
        draft_readiness: DraftReadiness,
    ) -> Self {
        Self {
            identity,
            key,
            respond,
            draft_readiness,
            origin: None,
            owner_writes: false,
            claim_vault: Arc::default(),
        }
    }

    pub fn for_origin(mut self, origin: &str, owner_writes: bool) -> Self {
        self.origin = Some(origin.to_owned());
        self.owner_writes = owner_writes;
        self
    }

    pub fn reads(self) -> Router {
        let router = if self.owner_writes {
            owner::router()
        } else {
            Router::new()
        };
        reads::routes(router)
            .route("/v1/projects", get(simple_read))
            .route("/v1/workspace/bootstrap", get(simple_read))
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

    pub fn has_browser_bearer(&self, headers: &HeaderMap) -> bool {
        bearer(headers).is_ok_and(|access| access.starts_with("browser."))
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

    pub fn reject_private_route(&self) -> Response {
        let mut response = refusal(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            json!({"reason":"browser_route_forbidden"}),
        );
        response
            .extensions_mut()
            .insert(diagnostics::Refusal::new("BROWSER_ROUTE_FORBIDDEN", None));
        response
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

    pub(crate) fn reply(
        &self,
        extensions: &Extensions,
        result: Result<Value, AuthError>,
    ) -> Response {
        match result {
            Ok(data) => harden((self.respond)(extensions, &data)),
            Err(error) => self.reject_in(extensions, error),
        }
    }

    pub(crate) fn json_status(
        &self,
        extensions: &Extensions,
        status: StatusCode,
        data: &Value,
    ) -> Response {
        let mut response = (self.respond)(extensions, data);
        if response.status().is_success() {
            *response.status_mut() = status;
        }
        harden(response)
    }

    pub fn reject_error(&self, extensions: &Extensions, error: AuthError) -> Response {
        self.reject_in(extensions, error)
    }

    pub fn owner_json(
        &self,
        extensions: &Extensions,
        status: StatusCode,
        data: &Value,
    ) -> Response {
        self.json_status(extensions, status, data)
    }

    pub async fn verify_browser_owner_issuer(
        &self,
        req: &BrowserRequest,
    ) -> Result<String, AuthError> {
        let verified = checklist_store_core::VerifiedBrowserOwner {
            login: req.login.clone(),
            origin: req.origin.clone(),
            session: req.session.clone(),
        };
        let subject = checklist_store_core::with_verified_browser_owner(
            verified,
            self.identity
                .authenticate(&req.access, checklist_domain::identity::Audience::Owner),
        )
        .await?;
        Ok(subject.issuer_id().to_owned())
    }

    pub(crate) fn reject_in(&self, extensions: &Extensions, error: AuthError) -> Response {
        let (status, sqlstate) = error_status_and_sqlstate(&error);
        let body = json!({"error":{"code":error.code(),"details":{}}});
        let mut response = self.json_status(extensions, status, &body);
        response
            .extensions_mut()
            .insert(diagnostics::Refusal::new(error.code(), sqlstate));
        response
    }
}

fn error_status_and_sqlstate(error: &AuthError) -> (StatusCode, Option<&str>) {
    let status = match error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(
            Error::Unauthorized | Error::CapabilityForbidden | Error::OwnerProofRefused,
        ) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::ResultTooLarge) => StatusCode::PAYLOAD_TOO_LARGE,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(Error::Conflict | Error::CursorReset | Error::IdempotencyConflict) => {
            StatusCode::CONFLICT
        }
        AuthError::Store(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    let sqlstate = match error {
        AuthError::Store(store) => store.sqlstate(),
        AuthError::Unauthenticated => None,
    };
    (status, sqlstate)
}

pub fn reject(error: AuthError) -> Response {
    let (status, sqlstate) = error_status_and_sqlstate(&error);
    let mut response = refusal(status, error.code(), json!({}));
    response
        .extensions_mut()
        .insert(diagnostics::Refusal::new(error.code(), sqlstate));
    response
}

fn refusal(status: StatusCode, code: &str, details: Value) -> Response {
    let body = json!({"error":{"code":code,"details":details}});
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

    pub fn reader(&self, headers: &HeaderMap) -> Result<BrowserRequest, AuthError> {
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
        let auth = api.reader(&parts.headers)?;
        let projection = match BrowserRoute::recognize(&parts.method, parts.uri.path()) {
            Some(BrowserRoute::Read(BrowserReadRoute::Projects, _)) => {
                reads::project_list(&parts.uri)?
            }
            Some(BrowserRoute::Read(BrowserReadRoute::Bootstrap, _)) => {
                checklist_api_base::target::require_queryless(&parts.uri, Error::InvalidInput)?;
                BrowserProjection::Bootstrap
            }
            _ => return Err(Error::NotFound.into()),
        };
        api.identity
            .project_access()
            .browser_read(
                auth,
                &api.key,
                projection,
                api.owner_writes,
                reads::validator(&parts.headers),
            )
            .await
    }
    .await;
    match result {
        Ok(reply) => reads::respond(api.respond, &parts.extensions, reply),
        Err(error) => api.reject_in(&parts.extensions, error),
    }
}
