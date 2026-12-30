//! Shared core state, HTTP framing helpers, receipt wire encoding, and dispatch traits
//! for the parallel Checklist API registry crates.

mod activity_stream;
mod dispatch;
mod input;
pub mod metrics;
mod named_query;
mod query;
mod receipt_wait;
mod response;
mod terminal;
pub mod validation;
#[cfg(test)]
mod validation_scope_tests;
#[cfg(test)]
mod validation_tests;
mod wire;

pub use dispatch::RegistryDispatch;
pub use input::{Input, is_communication};
#[cfg(feature = "difftest-fixture")]
pub use query::rejects_unknown;
pub use query::typed_query;
pub use receipt_wait::{ActiveReceiptWait, ReceiptWaitDeadline, ReceiptWaitState};
pub use response::{
    auth_status_code, bearer, build_mutation, held_response, mutation_headers, no_store, single,
};
pub use wire::{
    AwaitedReceipt, BoundReceipt, WaitedReceipt, address_ctx, addressed_error_body,
    admission_refusal, bulk_wire, command_refusal_wire, decorate_addressed_receipt,
    format_message_wire, inject_raw_reconciliation, is_bulk_receipt, media_error, receipt_refusal,
    wait_duration, wire_receipt,
};

pub use activity_stream::Events;
use axum::{Router, http::Extensions, response::Response};
use checklist_api_base::{ProjectResponse, ReserveOutput};
use checklist_domain::identity::Origin;
use checklist_object_operations::{backend::Maintenance, versions::Objects};
use checklist_store_activity_service::activity::CursorKey;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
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
use tokio::sync::{Semaphore, watch};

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

#[derive(Clone)]
pub struct ObjectServices {
    pub objects: Arc<Objects>,
    pub media: Arc<MediaObjects>,
    pub maintenance: Arc<Maintenance>,
}

impl ObjectServices {
    pub async fn read_managed_prefix(
        &self,
        bucket: &str,
        object_key: &str,
        size: u64,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let locator = checklist_object_operations::backend::Locator::new(bucket, object_key)
            .map_err(|e| format!("{e:?}"))?;
        match self.maintenance.read_prefix(&locator, size, limit).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(checklist_object_operations::backend::Error::Missing) => Ok(None),
            Err(err) => Err(format!("{err:?}")),
        }
    }
}

pub struct Routers {
    pub ordinary: Router,
    pub documents: Router,
    pub streams: Router,
    pub mcp: Router,
    pub webhooks: Router,
}

pub type ProjectRaw = fn(&Extensions, String) -> Response;

pub const BOUNDED_RAW_BYTES: usize = 16 * checklist_api_base::limits::MIB;

#[derive(Clone)]
pub struct RegistryCore(Arc<CoreServices>);

struct CoreServices {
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
    wait_slots: Semaphore,
}

impl RegistryCore {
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
        Self(Arc::new(CoreServices {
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
            wait_slots: Semaphore::new(16),
        }))
    }

    pub fn config(&self) -> &Config {
        &self.0.config
    }

    pub fn events(&self) -> &Events {
        &self.0.events
    }

    pub fn wakes(&self) -> &watch::Receiver<()> {
        &self.0.wakes
    }

    pub fn cursor(&self) -> &CursorKey {
        &self.0.cursor
    }

    pub fn respond(&self) -> ProjectResponse {
        self.0.respond
    }

    pub fn reserve(&self) -> ReserveOutput {
        self.0.reserve
    }

    pub(crate) fn respond_raw(&self) -> ProjectRaw {
        self.0.respond_raw
    }

    pub fn backups(&self) -> &BackupRecords {
        &self.0.backups
    }

    pub fn retention(&self) -> &Retention {
        &self.0.retention
    }

    pub fn transfer(&self) -> &ProjectTransfer {
        &self.0.transfer
    }

    pub fn intake(&self) -> &MediaIntake {
        &self.0.intake
    }

    pub fn decisions(&self) -> &MediaDecisions {
        &self.0.decisions
    }

    pub fn t3(&self) -> &T3 {
        &self.0.t3
    }

    pub fn wait_slots(&self) -> &Semaphore {
        &self.0.wait_slots
    }

    pub async fn service_info(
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
}
