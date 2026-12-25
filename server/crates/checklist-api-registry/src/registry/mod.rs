//! Production composition for the HTTP and MCP application surfaces.

mod assembly;
mod browser_routes;
mod commands;
mod host;
mod mcp;
mod objects;
pub mod private_backup;
mod reads;
mod receipt_wait;
pub use receipt_wait::{ActiveReceiptWait, ReceiptWaitDeadline, ReceiptWaitState};
mod routes;
#[cfg(test)]
mod tests;

pub use browser_routes::BrowserRoute;
pub use mcp::catalog_capabilities;
#[cfg(feature = "difftest-fixture")]
pub use routes::{Access, Route, deployment_routes};

use checklist_api::{
    activity::Events,
    base::{BoundedRawOutput, ReserveOutput},
};
use checklist_api_base::ProjectResponse;
use checklist_domain::identity::Origin;
use checklist_object_operations::{backend::Maintenance, versions::Objects};

use axum::{
    Router,
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_store_activity_service::activity::CursorKey;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{ReadError, ResourceView};
use checklist_store_runtime::{
    Store,
    agents::t3::T3,
    backup_records::BackupRecords,
    identity::IdentityService,
    media_decisions::MediaDecisions,
    media_intake::{MediaIntake, MediaObjects},
    project_transfer::ProjectTransfer,
    retention_records::Retention,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

pub struct Config {
    pub pool: PgPool,
    pub store: Arc<Store>,
    pub identity: Arc<IdentityService>,
    pub verifier: [u8; 32],
    pub cursor_key: [u8; 32],
    pub key_version: i32,
    pub origin: Origin,
    pub transfer_origin: Option<String>,
    pub objects: Option<ObjectServices>,
}

pub struct ObjectServices {
    pub objects: Arc<Objects>,
    pub media: Arc<MediaObjects>,
    pub maintenance: Arc<Maintenance>,
}

pub struct Routers {
    pub ordinary: Router,
    pub documents: Router,
    pub streams: Router,
    pub mcp: Router,
}

type ProjectRaw = fn(&Extensions, &str) -> Response;

pub const BOUNDED_RAW_BYTES: usize = 16 * checklist_api::base::limits::MIB;

#[derive(Clone)]
pub struct Registry(Arc<Services>);

struct Services {
    config: Config,
    events: Events,
    wakes: watch::Receiver<()>,
    cursor: CursorKey,
    respond: ProjectResponse,
    reserve: ReserveOutput,
    respond_raw: ProjectRaw,
    backups: BackupRecords,
    retention: Retention,
    transfer: ProjectTransfer,
    intake: MediaIntake,
    decisions: MediaDecisions,
    t3: T3,
    object_retention: Option<checklist_api_objects::object_retention::Routes>,
    mcp: mcp::Sessions,
    wait_slots: Semaphore,
}

struct HeldBytes {
    bytes: Vec<u8>,
    // The response holds its reservation until its last byte drops.
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

fn raw_stream(value: String, permit: OwnedSemaphorePermit) -> Response {
    use axum::body::{Body, Bytes};
    use checklist_api::base::limits::PART_BYTES;
    let bytes = Bytes::from_owner(HeldBytes {
        bytes: value.into_bytes(),
        _permit: permit,
    });
    let pages = futures_util::stream::unfold(bytes, |mut remaining| async move {
        if remaining.is_empty() {
            return None;
        }
        let page = remaining.split_to(remaining.len().min(PART_BYTES));
        Some((Ok::<_, std::convert::Infallible>(page), remaining))
    });
    let mut response = Response::new(Body::from_stream(pages));
    response.extensions_mut().insert(BoundedRawOutput);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

impl Registry {
    pub fn new(
        config: Config,
        wakes: watch::Receiver<()>,
        respond: ProjectResponse,
        respond_raw: ProjectRaw,
        reserve: ReserveOutput,
    ) -> Self {
        let (store, identity) = (&config.store, &config.identity);
        let cursor = CursorKey::new(config.key_version as u32, config.cursor_key);
        let intake = MediaIntake::new(
            identity.clone(),
            store.clone(),
            &config.verifier,
            config.key_version,
            config
                .objects
                .as_ref()
                .map(|services| services.media.clone()),
        );
        let decisions = MediaDecisions::new(
            store.clone(),
            identity.clone(),
            &config.verifier,
            config.key_version,
        );
        let object_retention = config.objects.as_ref().map(|services| {
            checklist_api_objects::object_retention::Routes::new(
                identity.clone(),
                config.pool.clone(),
                store.identity().incarnation,
                &config.cursor_key,
                services.objects.clone(),
            )
        });
        Self(Arc::new(Services {
            events: Events::new(store.clone(), cursor.clone(), wakes.clone()),
            wakes,
            backups: BackupRecords::new(store.clone(), identity.clone()),
            retention: Retention::new(store.clone(), identity.clone(), &config.verifier),
            transfer: ProjectTransfer::new(store.clone(), identity.clone()),
            t3: T3::new(identity.clone(), identity.t3_origin().cloned()),
            config,
            cursor,
            respond,
            reserve,
            respond_raw,
            intake,
            decisions,
            object_retention,
            mcp: mcp::Sessions::default(),
            wait_slots: Semaphore::new(16),
        }))
    }

    pub fn protect_mcp(&self, router: Router) -> Router {
        mcp::protect(self.clone(), router)
    }

    async fn service_info(
        &self,
        access: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, ReadError> {
        let config = &self.0.config;
        let mut data = config.identity.service_status(access, project).await?;
        if config.transfer_origin.is_some() && config.objects.is_some() {
            data["capabilities"]
                .as_array_mut()
                .ok_or(Error::Conflict)?
                .push(json!("presigned_transfers"));
        }
        data["version"] = json!(env!("CARGO_PKG_VERSION"));
        data["transfer_origin"] = json!(config.transfer_origin);
        Ok(data)
    }

    fn json(&self, extensions: &Extensions, value: &Value, status: StatusCode) -> Response {
        let mut response = (self.0.respond)(extensions, value);
        if response.status().is_success() {
            *response.status_mut() = status;
        }
        no_store(&mut response);
        response
    }

    fn raw(&self, extensions: &Extensions, value: String) -> Response {
        use checklist_api::base::limits::ORDINARY_OUTPUT_BYTES;
        if value.len() > BOUNDED_RAW_BYTES {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let mut response = if value.len() <= ORDINARY_OUTPUT_BYTES {
            (self.0.respond_raw)(extensions, &value)
        } else {
            let Some(permit) = (self.0.reserve)(extensions, value.capacity()) else {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            };
            raw_stream(value, permit)
        };
        no_store(&mut response);
        response
    }

    fn fail(&self, ext: &Extensions, status: StatusCode, code: &str, details: Value) -> Response {
        self.json(ext, &json!({"error":{"code":code,"details":details}}), status)
    }
    fn reject(&self, extensions: &Extensions, error: AuthError) -> Response {
        if let AuthError::Store(Error::ReceiptUnavailable { command_id, cause }) = &error {
            return commands::receipt_refusal(command_id, cause);
        }
        let contention = matches!(&error, AuthError::Store(e) if checklist_api::base::mcp::reconciliation::is_lock_contention(e.sqlstate()));
        let details = if contention { checklist_api::base::mcp::reconciliation::lock_contention_details() } else { json!({}) };
        let mut response = self.fail(extensions, auth_status_code(&error), error.code(), details);
        if contention {
            response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }

    fn view(&self, extensions: &Extensions, headers: &HeaderMap, view: ResourceView) -> Response {
        let no_store = checklist_api::projects::cursor_bearing(&view.data);
        if no_store {
            let mut response = (self.0.respond)(extensions, &json!({"data":view.data}));
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return response;
        }
        let matches = headers.get_all(header::IF_NONE_MATCH).iter().any(|field| {
            field.to_str().is_ok_and(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == view.etag)
            })
        });
        let mut response = if matches {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            (self.0.respond)(extensions, &json!({"data":view.data}))
        };
        if let Ok(etag) = HeaderValue::from_str(&view.etag) {
            response.headers_mut().insert(header::ETAG, etag);
        }
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        response
    }

    fn refused_read(&self, extensions: &Extensions, error: ReadError) -> Response {
        match error {
            ReadError::Auth(error) => self.reject(extensions, error),
            ReadError::Rule(code, details) => {
                let status = match code {
                    "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
                    "INVALID_INPUT" => StatusCode::BAD_REQUEST,
                    "FORBIDDEN" => StatusCode::FORBIDDEN,
                    "NOT_FOUND" => StatusCode::NOT_FOUND,
                    "CURSOR_RESET" => StatusCode::CONFLICT,
                    "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
                    _ => StatusCode::CONFLICT,
                };
                self.fail(extensions, status, code, details)
            }
        }
    }
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    first
        .map(|field| field.to_str().map_err(|_| Error::InvalidInput))
        .transpose()
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    single(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !token.is_empty()
                && token.len() <= 256
                && !token.as_bytes().contains(&b' ')
        })
        .map(|(_, token)| token)
        .ok_or(AuthError::Unauthenticated)
}

fn no_store(response: &mut Response) {
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}
pub(in crate::registry) fn auth_status_code(error: &AuthError) -> StatusCode {
    match error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized | Error::OwnerProofRefused) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(Error::ResultExpired) => StatusCode::GONE,
        AuthError::Store(Error::Database(_) | Error::Migration(_) | Error::Fenced | Error::ContinuityUnproved) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}
