//! Registration fragment for 4A's HTTP resource and MCP tool mappings.

mod command;
mod missing;
mod project_icon;
mod reissue;
pub use command::{Admitted, AttachmentCommand, admit_commit};
pub use missing::{
    ATTACHMENT_MISSING_LIST_PATH, ATTACHMENT_MISSING_SETTLE_PATH, STORAGE_MISSING_LIST_PATH,
    STORAGE_MISSING_SETTLE_PATH,
};
pub use project_icon::PROJECT_ICON_LEASE_PATH;

use crate::identity::ProjectResponse;
use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_api_base::ReserveOutput;
use checklist_domain::identity::{Audience, identifier_valid};
use checklist_object_operations::{
    backend::{Maintenance, SignedTransfer},
    reads::Representation,
    uploads::MAX_PENDING_BYTES,
    versions::{Error, Issuer, Objects},
};
use checklist_store_core::{AuthError, postgres::Pool};
use checklist_store_runtime::identity::{AgentAction, IdentityService, Subject};
use serde::Deserialize;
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
    Router::new()
        .route(
            RESERVE_PATH,
            post(
                |State(routes): State<Routes>, Path(project): Path<String>, request| async move {
                    command::handle(routes, command::Action::Reserve(project), request).await
                },
            ),
        )
        .route(
            COMMIT_PATH,
            post(
                |State(routes): State<Routes>,
                 Path((project, upload)): Path<(String, Uuid)>,
                 request| async move {
                    command::handle(routes, command::Action::Commit(project, upload), request).await
                },
            ),
        )
        .route(REISSUE_PATH, post(reissue::handle))
        .route(
            ATTACHMENT_READ_PATH,
            post(|State(routes): State<Routes>, request| async move {
                command::handle(routes, command::Action::Read, request).await
            }),
        )
        .route(
            ATTACHMENT_RELEASE_PATH,
            post(|State(routes): State<Routes>, request| async move {
                command::handle(routes, command::Action::Release, request).await
            }),
        )
        .route(
            ATTACHMENT_ADD_PATH,
            post(|State(routes): State<Routes>, request| async move {
                command::handle(routes, command::Action::Add, request).await
            }),
        )
        .route(
            ATTACHMENT_UPDATE_PATH,
            post(|State(routes): State<Routes>, request| async move {
                command::handle(routes, command::Action::Update, request).await
            }),
        )
        .route(ATTACHMENT_METADATA_PATH, get(metadata))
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    project_id: String,
    attachment_id: String,
    #[serde(default)]
    representation: Representation,
}

async fn metadata(State(routes): State<Routes>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let caller = Caller::authenticate(&routes.commands.identity, &parts.headers).await?;
        let Query(args) =
            Query::<Metadata>::try_from_uri(&parts.uri).map_err(|_| Failure::invalid())?;
        if args.representation != Representation::Metadata
            || !identifier_valid(&args.project_id)
            || !identifier_valid(&args.attachment_id)
        {
            return Err(Failure::invalid());
        }
        let issuer = caller.issuer("attachment_read", false);
        let mut db = routes
            .commands
            .begin(&caller, &issuer, &args.project_id)
            .await?;
        let (attachment, etag) = routes
            .commands
            .objects
            .attachment(&mut db, &args.project_id, &issuer, &args.attachment_id)
            .await?;
        db.commit()
            .await
            .map_err(checklist_store_core::Error::from)?;
        let unchanged =
            scalar_header(&parts.headers, header::IF_NONE_MATCH.as_str())?.is_some_and(|values| {
                values
                    .split(',')
                    .map(str::trim)
                    .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == etag)
            });
        let mut response = if unchanged {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            routes.respond(&parts.extensions, Ok(json!({ "data": attachment })))
        };
        if unchanged || response.status().is_success() {
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&etag).expect("ASCII revision and digest"),
            );
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-cache"),
            );
        }
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|failure| routes.respond(&parts.extensions, Err(failure)))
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
        scalar_header(headers, "authorization")?
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("Bearer") && token.len() <= 128)
            .map(|(_, token)| token)
            .ok_or_else(|| AuthError::Unauthenticated.into())
    }

    async fn from_access(identity: &IdentityService, access: &'a str) -> Result<Self, Failure> {
        let audience = audience(access);
        let subject = identity.authenticate(access, audience).await?;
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

    async fn action(
        &self,
        identity: &IdentityService,
        project: &str,
        action: AgentAction,
    ) -> Result<AgentAction, Failure> {
        let issuer = self.issuer(
            action.capability,
            action.permission == checklist_domain::identity::Permission::Write,
        );
        if issuer.owner {
            return Ok(action);
        }
        let actions: Vec<_> = issuer
            .roles()
            .iter()
            .map(|&role| AgentAction { role, ..action })
            .collect();
        Ok(identity
            .agent_project_action(self.access, project, &actions)
            .await?)
    }
}

fn audience(access: &str) -> Audience {
    if access.starts_with("owner.access.") {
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
        sqlx::query("SET LOCAL lock_timeout='500ms';")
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
        issuer.lock(db, project).await?;
        // The 5A credential verification runs under the live generation locks
        // on the transfer-control connection. No stale access token may cross
        // revocation and then mint against a successor binding.
        self.identity
            .authenticate(caller.access, caller.subject.audience())
            .await?;
        Ok(())
    }
}

impl Routes {
    fn respond(&self, ext: &Extensions, result: Result<Value, Failure>) -> Response {
        let (status, body, location) = match result {
            Ok(body) => {
                let location = body["operation_id"]
                    .as_str()
                    .and_then(|value| value.parse::<Uuid>().ok())
                    .map(|id| {
                        HeaderValue::from_str(&format!("/v1/operations/{id}")).expect("UUID path")
                    });
                let status = if location.is_some() {
                    StatusCode::ACCEPTED
                } else {
                    StatusCode::OK
                };
                (status, body, location)
            }
            Err(fault) => {
                if fault.code == "RECEIPT_UNAVAILABLE"
                    && let Some((id, _)) = &fault.command
                {
                    return crate::base::receipt_unavailable_response(id);
                }
                let mut body = json!({ "error": { "code": fault.code, "message": fault.code, "details": fault.details } });
                if let Some((id, outcome)) = fault.command {
                    body["command_id"] = json!(id);
                    body["command_outcome"] = json!(outcome);
                }
                (fault.status, body, None)
            }
        };
        let mut response = (self.project_response)(ext, &body);
        if response.status().is_success() {
            *response.status_mut() = status;
            if let Some(location) = location {
                response.headers_mut().insert(header::LOCATION, location);
            }
        }
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

fn append_transfer(data: &mut Value, signed: Option<(SignedTransfer, String)>) {
    let Some((signed, expiry)) = signed else {
        return;
    };
    let headers: serde_json::Map<String, Value> = signed
        .headers
        .iter()
        .map(|(name, header)| {
            (
                name.to_string(),
                json!(header.to_str().expect("ASCII signed transfer header")),
            )
        })
        .collect();
    data["transfer"] =
        json!({ "url": signed.url.as_str(), "headers": headers, "expires_at": expiry });
}

fn scalar_header<'a>(headers: &'a HeaderMap, field: &str) -> Result<Option<&'a str>, Failure> {
    let mut values = headers.get_all(field).iter();
    let value = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| Failure::invalid())?;
    if values.next().is_some() {
        return Err(Failure::invalid());
    }
    Ok(value)
}

#[derive(Debug)]
pub struct AttachmentCommandFailure {
    pub status: StatusCode,
    pub code: String,
    pub details: Value,
    pub command: Option<(String, &'static str)>,
}

type Failure = AttachmentCommandFailure;

impl Failure {
    fn new(status: StatusCode, code: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            details: json!({}),
            command: None,
        }
    }

    fn invalid() -> Self {
        Self::new(StatusCode::BAD_REQUEST, "INVALID_INPUT")
    }

    fn with_command(mut self, id: String, outcome: &'static str) -> Self {
        self.command = Some((id, outcome));
        self
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let status = match error {
            Error::InvalidInput => StatusCode::BAD_REQUEST,
            Error::Forbidden | Error::ReferenceRequired => StatusCode::FORBIDDEN,
            Error::Missing => StatusCode::NOT_FOUND,
            Error::Unavailable | Error::OriginalUnavailable(_) => StatusCode::GONE,
            Error::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Error::Conflict => StatusCode::PRECONDITION_FAILED,
            Error::Rule("OBJECT_WORK_BUSY") => StatusCode::SERVICE_UNAVAILABLE,
            Error::Rule("HUMAN_CHANNEL_REQUIRED") => StatusCode::FORBIDDEN,
            Error::Rule(_)
            | Error::InFlight
            | Error::SourceChanged
            | Error::AdmissionRequired
            | Error::UploadQuota(..) => StatusCode::CONFLICT,
            Error::Store(_) | Error::Backend(_) => StatusCode::SERVICE_UNAVAILABLE,
        };
        let mut fault = Self::new(status, error.code());
        fault.details = match error {
            Error::TooLarge { size, limit } => json!({ "size_bytes": size, "limit_bytes": limit }),
            Error::UploadQuota(pending, bytes, requested) => json!({
                "pending_uploads": pending, "pending_bytes": bytes,
                "limit_bytes": MAX_PENDING_BYTES, "requested_bytes": requested
            }),
            Error::OriginalUnavailable(availability) => json!({ "availability": availability }),
            _ => fault.details,
        };
        fault
    }
}

impl From<checklist_store_core::Error> for Failure {
    fn from(error: checklist_store_core::Error) -> Self {
        use checklist_store_core::Error;
        if matches!(error, Error::LeaseLost) {
            return Self::new(StatusCode::CONFLICT, "OBJECT_TRANSFER_IN_FLIGHT");
        }
        if let Error::ReceiptUnavailable { command_id, .. } = error {
            return Self::new(StatusCode::CONFLICT, "RECEIPT_UNAVAILABLE")
                .with_command(command_id, "unknown");
        }
        let status = match error {
            Error::InvalidInput => StatusCode::BAD_REQUEST,
            Error::Unauthorized | Error::OwnerProofRefused => StatusCode::FORBIDDEN,
            Error::NotFound => StatusCode::NOT_FOUND,
            Error::ResultExpired => StatusCode::GONE,
            Error::Conflict | Error::IdempotencyConflict | Error::AdmissionRequired => {
                StatusCode::CONFLICT
            }
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        Self::new(status, error.code())
    }
}

impl From<AuthError> for Failure {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthenticated => Self::new(StatusCode::UNAUTHORIZED, "UNAUTHENTICATED"),
            AuthError::Store(error) => error.into(),
        }
    }
}
