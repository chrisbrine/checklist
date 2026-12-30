//! Registration fragment for 4A's HTTP resource and MCP tool mappings.

mod authority;
mod command;
mod failure;
mod metadata;
mod missing;
mod project_icon;
mod reissue;
#[cfg(test)]
mod same_tx_auth_tests;
pub use failure::AttachmentCommandFailure;
type Failure = AttachmentCommandFailure;
pub use command::{Admitted, AttachmentCommand, admit_commit};
pub use missing::{
    ATTACHMENT_MISSING_LIST_PATH, ATTACHMENT_MISSING_SETTLE_PATH, STORAGE_MISSING_LIST_PATH,
    STORAGE_MISSING_SETTLE_PATH,
};
pub use project_icon::PROJECT_ICON_LEASE_PATH;

use crate::base::ProjectResponse;
use axum::{
    Router,
    extract::{Path, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use checklist_api_base::ReserveOutput;
use checklist_domain::identity::Audience;
use checklist_object_operations::{
    backend::{Maintenance, SignedTransfer},
    uploads::MAX_PENDING_BYTES,
    versions::{Error, Issuer, Objects},
};
use checklist_store_core::{AuthError, postgres::Pool};
use checklist_store_runtime::identity::{AgentAction, IdentityService, Subject};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

const RESERVE_PATH: &str = "/v1/projects/{project_id}/uploads";
const COMMIT_PATH: &str = "/v1/projects/{project_id}/uploads/{upload_id}/commit";
const REISSUE_PATH: &str = "/v1/projects/{project_id}/uploads/{upload_id}/reissue";
pub const ATTACHMENT_METADATA_PATH: &str = "/v1/queries/attachment_read";
const ATTACHMENT_READ_PATH: &str = "/v1/commands/attachment_read";
const ATTACHMENT_RELEASE_PATH: &str = "/v1/commands/attachment_read_release";
const ATTACHMENT_ADD_PATH: &str = "/v1/commands/attachment_add";
const ATTACHMENT_UPDATE_PATH: &str = "/v1/commands/attachment_update";

pub const OBJECT_GET_PATHS: &[&str] = &[
    ATTACHMENT_METADATA_PATH,
    ATTACHMENT_MISSING_LIST_PATH,
    STORAGE_MISSING_LIST_PATH,
];
pub const OBJECT_POST_PATHS: &[&str] = &[
    RESERVE_PATH,
    COMMIT_PATH,
    ATTACHMENT_ADD_PATH,
    ATTACHMENT_UPDATE_PATH,
    ATTACHMENT_MISSING_SETTLE_PATH,
    STORAGE_MISSING_SETTLE_PATH,
    ATTACHMENT_READ_PATH,
    ATTACHMENT_RELEASE_PATH,
    REISSUE_PATH,
];

#[derive(Clone)]
pub struct ObjectCommands {
    identity: Arc<IdentityService>,
    pool: Pool,
    objects: Arc<Objects>,
}

#[derive(Clone)]
struct Routes {
    commands: ObjectCommands,
    maintenance: Arc<Maintenance>,
    project_response: ProjectResponse,
    cursor_key: [u8; 32],
    reserve: ReserveOutput,
}

impl ObjectCommands {
    pub fn new(identity: Arc<IdentityService>, pool: Pool, objects: Arc<Objects>) -> Self {
        Self {
            identity,
            pool,
            objects,
        }
    }
}

pub fn router(
    identity: Arc<IdentityService>,
    pool: Pool,
    (objects, maintenance): (Arc<Objects>, Arc<Maintenance>),
    project_response: ProjectResponse,
    cursor_key: &[u8; 32],
    reserve: ReserveOutput,
) -> Router {
    command_routes()
        .route(REISSUE_PATH, post(reissue::handle))
        .route(ATTACHMENT_METADATA_PATH, get(metadata::read))
        .route(PROJECT_ICON_LEASE_PATH, get(project_icon::lease))
        .merge(missing::router())
        .with_state(Routes {
            commands: ObjectCommands::new(identity, pool, objects),
            maintenance,
            project_response,
            cursor_key: *cursor_key,
            reserve,
        })
}

fn command_routes() -> Router<Routes> {
    let fixed = |action: fn() -> command::Action| {
        post(move |State(routes): State<Routes>, request| async move {
            command::handle(routes, action(), request).await
        })
    };
    Router::new()
        .route(
            RESERVE_PATH,
            post(|State(routes), Path(project), req| async move {
                command::handle(routes, command::Action::Reserve(project), req).await
            }),
        )
        .route(
            COMMIT_PATH,
            post(|State(routes), Path((project, upload)), req| async move {
                command::handle(routes, command::Action::Commit(project, upload), req).await
            }),
        )
        .route(ATTACHMENT_READ_PATH, fixed(|| command::Action::Read))
        .route(ATTACHMENT_RELEASE_PATH, fixed(|| command::Action::Release))
        .route(ATTACHMENT_ADD_PATH, fixed(|| command::Action::Add))
        .route(ATTACHMENT_UPDATE_PATH, fixed(|| command::Action::Update))
}

struct Caller<'a> {
    access: &'a str,
    subject: Subject,
}

impl<'a> Caller<'a> {
    async fn authenticate(
        identity: &IdentityService,
        headers: &'a HeaderMap,
    ) -> Result<Self, Failure> {
        Self::from_access(identity, Self::bearer(headers)?).await
    }

    fn bearer(headers: &HeaderMap) -> Result<&str, Failure> {
        Ok(crate::base::headers::bearer(headers)?)
    }

    async fn from_access(identity: &IdentityService, access: &'a str) -> Result<Self, Failure> {
        let subject = identity.authenticate(access, audience(access)).await?;
        Ok(Self { access, subject })
    }

    fn issuer(&self, capability: &'static str, write: bool) -> Issuer<'_> {
        Issuer {
            id: self.subject.issuer_id(),
            owner: self.subject.audience() == Audience::Owner,
            capability,
            write,
        }
    }
}

fn audience(access: &str) -> Audience {
    if checklist_store_core::is_owner_token(access) {
        Audience::Owner
    } else {
        Audience::Agent
    }
}

impl ObjectCommands {
    async fn begin(
        &self,
        caller: &Caller<'_>,
        issuer: &Issuer<'_>,
        project: &str,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Failure> {
        let mut db = self.transaction().await?;
        self.authorize(&mut db, caller, issuer, project).await?;
        Ok(db)
    }

    async fn transaction(&self) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Failure> {
        let mut db = self
            .pool
            .begin()
            .await
            .map_err(checklist_store_core::Error::from)?;
        sqlx::query("SET LOCAL lock_timeout='1500ms';")
            .execute(&mut *db)
            .await
            .map_err(checklist_store_core::Error::from)?;
        sqlx::query("SET LOCAL statement_timeout='5s';")
            .execute(&mut *db)
            .await
            .map_err(checklist_store_core::Error::from)?;
        Ok(db)
    }

    async fn authorize(
        &self,
        db: &mut sqlx::PgConnection,
        caller: &Caller<'_>,
        issuer: &Issuer<'_>,
        project: &str,
    ) -> Result<(), Failure> {
        let authority = issuer.lock(db, project).await?;
        // 5A credential verification runs under live generation locks on the same
        // transaction so concurrent requests cannot starve the shared PgPool.
        let subject = self
            .identity
            .authenticate_on(db, caller.access, caller.subject.audience())
            .await?;
        if subject.issuer_id() != caller.subject.issuer_id()
            || subject.principal() != authority.principal
            || subject.generation() != authority.issuer_generation
            || subject.authority_epoch() != authority.epoch
        {
            return Err(AuthError::Unauthenticated.into());
        }
        Ok(())
    }
}

impl Routes {
    fn respond(&self, ext: &Extensions, result: Result<Value, Failure>) -> Response {
        project_route_reply(self.project_response, ext, result)
    }
}

fn project_route_reply(
    project: ProjectResponse,
    ext: &Extensions,
    result: Result<Value, Failure>,
) -> Response {
    let (status, body, location) = match result {
        Ok(body) => ok_reply(body),
        Err(fault) => match err_reply(fault) {
            Ok(refusal) => return refusal,
            Err((status, body)) => (status, body, None),
        },
    };
    let mut response = project(ext, &body);
    if response.status().is_success() {
        *response.status_mut() = status;
        if let Some(location) = location {
            response.headers_mut().insert(header::LOCATION, location);
        }
    }
    crate::base::headers::no_store(&mut response);
    response
}

fn ok_reply(body: Value) -> (StatusCode, Value, Option<HeaderValue>) {
    let loc = body["operation_id"]
        .as_str()
        .and_then(|v| v.parse::<Uuid>().ok())
        .map(|id| HeaderValue::from_str(&format!("/v1/operations/{id}")).expect("UUID"));
    let status = if loc.is_some() {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    (status, body, loc)
}

fn err_reply(fault: Failure) -> Result<Response, (StatusCode, Value)> {
    let fault = match fault.receipt_response() {
        Ok(refusal) => return Ok(refusal),
        Err(fault) => fault,
    };
    let mut body =
        json!({ "error": { "code": fault.code, "message": fault.code, "details": fault.details } });
    if let Some((id, outcome)) = fault.command {
        body["command_id"] = json!(id);
        body["command_outcome"] = json!(outcome);
    }
    Err((fault.status, body))
}

fn append_transfer(data: &mut Value, signed: Option<(SignedTransfer, String)>) {
    let Some((signed, expiry)) = signed else {
        return;
    };
    let headers: serde_json::Map<String, Value> = signed
        .headers
        .iter()
        .map(|(n, h)| (n.to_string(), json!(h.to_str().expect("ASCII header"))))
        .collect();
    data["transfer"] =
        json!({ "url": signed.url.as_str(), "headers": headers, "expires_at": expiry });
}

fn scalar_header<'a>(headers: &'a HeaderMap, field: &str) -> Result<Option<&'a str>, Failure> {
    crate::base::headers::single(headers, field).map_err(|_| Failure::invalid())
}
