//! Production composition for the HTTP and MCP application surfaces.

mod commands;
mod host;
mod mcp;
mod objects;
pub mod private_backup;
mod reads;
mod routes;
#[cfg(test)]
mod tests;

pub use routes::{Access, Route, deployment_routes};
pub use mcp::catalog_capabilities;

pub use crate::base::BoundedRawOutput;
pub(crate) use crate::base::receipt_unavailable_response;
pub use checklist_domain::identity::{Origin, decode_secret};
pub use checklist_objects::{
    backend::{BucketNames, Maintenance, Signer},
    versions::Objects,
};
pub use checklist_store::media_intake::MediaObjects;
pub use uuid::Uuid;

use axum::{
    Router,
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_store::{
    Error, Store,
    activity::CursorKey,
    backup_records::BackupRecords,
    identity::{AuthError, IdentityService},
    media_decisions::MediaDecisions,
    media_intake::MediaIntake,
    project_transfer::ProjectTransfer,
    projects::{ReadError, ResourceView},
    retention_records::Retention,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use crate::{activity::Events, identity::ProjectResponse};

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

pub type ReserveOutput = fn(&Extensions, usize) -> Option<OwnedSemaphorePermit>;
pub type ProjectRaw = fn(&Extensions, &str) -> Response;

pub const BOUNDED_RAW_BYTES: usize = 2 * crate::base::limits::MIB;

#[derive(Clone)]
pub struct Registry(Arc<Services>);

struct Services {
    config: Config,
    events: Events,
    cursor: CursorKey,
    respond: ProjectResponse,
    reserve: ReserveOutput,
    respond_raw: ProjectRaw,
    backups: BackupRecords,
    retention: Retention,
    transfer: ProjectTransfer,
    intake: MediaIntake,
    decisions: MediaDecisions,
    t3: checklist_store::agents::t3::T3,
    object_retention: Option<crate::object_retention::Routes>,
    mcp: mcp::Sessions,
    wait_slots: Semaphore,
}

impl Registry {
    pub fn new(
        config: Config,
        wakes: watch::Receiver<()>,
        respond: ProjectResponse,
        respond_raw: ProjectRaw,
        reserve: ReserveOutput,
    ) -> Self {
        let store = &config.store;
        let identity = &config.identity;
        let cursor = CursorKey::new(config.key_version as u32, config.cursor_key);
        let t3 = checklist_store::agents::t3::T3::new(identity.clone(), identity.t3_origin().cloned());
        let backups = BackupRecords::new(store.clone(), identity.clone());
        let retention = Retention::new(store.clone(), identity.clone(), &config.verifier);
        let transfer = ProjectTransfer::new(store.clone(), identity.clone());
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
            crate::object_retention::Routes::new(
                identity.clone(),
                config.pool.clone(),
                store.identity().incarnation,
                &config.cursor_key,
                services.objects.clone(),
            )
        });
        Self(Arc::new(Services {
            events: Events::new(store.clone(), cursor.clone(), wakes),
            config,
            cursor,
            respond,
            reserve,
            respond_raw,
            backups,
            retention,
            transfer,
            intake,
            decisions,
            t3,
            object_retention,
            mcp: mcp::Sessions::default(),
            wait_slots: Semaphore::new(16),
        }))
    }

    pub fn routers(&self) -> Routers {
        let Services {
            config,
            respond,
            intake,
            decisions,
            ..
        } = self.0.as_ref();
        let identity = config.identity.clone();
        let mut ordinary = crate::identity::router(identity.clone(), *respond)
            .merge(host::router(self.clone()))
            .merge(crate::projects::application_router(
                identity.clone(),
                *respond,
            ))
            .merge(crate::owner_settings_slice::application_router(
                identity.clone(),
                *respond,
            ))
            .merge(crate::owner_inbox::router(
                config.store.clone(),
                identity.clone(),
                checklist_store::owner_inbox::WorkspaceCursorKey::new(
                    config.key_version as u32,
                    &config.cursor_key,
                ),
                *respond,
            ))
            .merge(crate::media_authoring::router(identity.clone(), *respond))
            .merge(crate::media_intake::router(intake.clone(), *respond))
            .merge(crate::media_decisions::router(decisions.clone(), *respond))
            .merge(reads::router(self.clone()))
            .merge(commands::router(self.clone()))
            .merge(objects::router(self.clone()));
        if let Some(object) = &config.objects {
            ordinary = ordinary.merge(crate::object_routes::router(
                identity.clone(),
                config.pool.clone(),
                object.objects.clone(),
                *respond,
            ));
        }
        let documents = crate::media_authoring::document_router(identity, *respond).merge(
            crate::media_intake::document_router(intake.clone(), *respond),
        );
        Routers {
            ordinary,
            documents,
            streams: reads::stream_router(self.clone())
                .merge(crate::agents::router(
                    config.identity.clone(), config.cursor_key, *respond, self.0.reserve,
                ))
                .merge(mcp::stream_router(self.clone())),
            mcp: mcp::router(self.clone()),
        }
    }

    pub fn protect_mcp(&self, router: Router) -> Router {
        mcp::protect(self.clone(), router)
    }

    async fn service_info(&self) -> Result<Value, Error> {
        let config = &self.0.config;
        let identity = config.store.identity();
        let epoch = config.store.public_authority_epoch().await?;
        let mut capabilities = vec!["command_admissions", "events", "mcp", "owner_reauth"];
        if config.transfer_origin.is_some() && config.objects.is_some() {
            capabilities.push("presigned_transfers");
        }
        Ok(json!({
            "server_id":identity.server_id,
            "incarnation":identity.incarnation,
            "authority_epoch":epoch,
            "version":env!("CARGO_PKG_VERSION"),
            "capabilities":capabilities,
            "transfer_origin":config.transfer_origin,
        }))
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
        use crate::base::limits::{ORDINARY_OUTPUT_BYTES, PART_BYTES};
        use axum::body::{Body, Bytes};
        if value.len() > BOUNDED_RAW_BYTES {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let mut response = if value.len() <= ORDINARY_OUTPUT_BYTES {
            (self.0.respond_raw)(extensions, &value)
        } else {
            let Some(permit) = (self.0.reserve)(extensions, value.capacity()) else {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            };
            struct RawBytes(String, OwnedSemaphorePermit);
            impl AsRef<[u8]> for RawBytes {
                fn as_ref(&self) -> &[u8] {
                    let _permit = &self.1;
                    self.0.as_bytes()
                }
            }
            let bytes = Bytes::from_owner(RawBytes(value, permit));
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
        };
        no_store(&mut response);
        response
    }

    fn fail(
        &self,
        extensions: &Extensions,
        status: StatusCode,
        code: &str,
        details: Value,
    ) -> Response {
        self.json(
            extensions,
            &json!({"error":{"code":code,"details":details}}),
            status,
        )
    }

    fn reject(&self, extensions: &Extensions, error: AuthError) -> Response {
        if let AuthError::Store(Error::ReceiptUnavailable { command_id, .. }) = &error {
            return receipt_unavailable_response(command_id);
        }
        let status = match &error {
            AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
            AuthError::Store(error) => match error {
                Error::Unauthorized | Error::OwnerProofRefused => StatusCode::FORBIDDEN,
                Error::InvalidInput => StatusCode::BAD_REQUEST,
                Error::NotFound => StatusCode::NOT_FOUND,
                Error::ResultExpired => StatusCode::GONE,
                Error::Database(_)
                | Error::Migration(_)
                | Error::Fenced
                | Error::ContinuityUnproved => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::CONFLICT,
            },
        };
        self.fail(extensions, status, error.code(), json!({}))
    }

    fn view(&self, extensions: &Extensions, headers: &HeaderMap, view: ResourceView) -> Response {
        let no_store = crate::projects::cursor_bearing(&view.data);
        if no_store {
            let mut response = (self.0.respond)(extensions, &json!({"data":view.data}));
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}
