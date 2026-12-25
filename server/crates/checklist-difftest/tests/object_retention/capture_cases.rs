//! The backup capture cases on the shared object_retention gear (CL-801).
#[path = "backup_gear.rs"]
mod backup_gear;
pub(crate) use backup_gear::serial;
use backup_gear::*;

#[path = "prune.rs"]
mod prune;
pub(crate) use prune::{count_prune, incomplete_prune};
#[path = "interrupted_capture.rs"]
mod interrupted_capture;
pub(crate) use interrupted_capture::restart_capture;
#[path = "private_capture.rs"]
mod private_capture;
pub(crate) use private_capture::*;
#[path = "round_files.rs"]
mod round_files;
pub(crate) use round_files::deleted_round_moves_its_files;
#[path = "incremental_async.rs"]
pub(crate) mod incremental_async;

use crate::identity_fixture::{Fixture, PROJECT, sign_command};
use checklist_api::backup_records as backup_api;
use checklist_api_objects::object_retention as api;
use checklist_domain::backup_records::Method;
use checklist_object_recovery::{
    backups::{CaptureFiles, Captures, SnapshotWriter},
    cleanup::Error,
};
use checklist_store_admission::queues::Lease;
use checklist_store_admission::{OperationRun, ReceiptBody, ReceiptOutcome, Scope, Terminal};
use checklist_store_backup_records as backup_records;
use checklist_store_core::Error as StoreError;
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::json;
use sqlx::PgPool;
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// The capture gear: the shared backup gear plus the backup root that only the capture
/// cases read.
struct Gear {
    backup: BackupGear,
    backup_root: PathBuf,
}

extend_backup_gear!(Gear);

impl Gear {
    async fn new() -> Self {
        Self::over(Arc::new(Fixture::new().await)).await
    }

    /// The gear on the store of `fixture`.
    async fn over(fixture: Arc<Fixture>) -> Self {
        let (backup, _objects, backup_root) = BackupGear::open(fixture).await;
        Self {
            backup,
            backup_root,
        }
    }
}

struct InterruptedDump;

impl SnapshotWriter for InterruptedDump {
    async fn write(
        &self,
        _: &str,
        output: &mut (impl tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<(), Error> {
        tokio::io::AsyncWriteExt::write_all(output, b"PGDMP partial")
            .await
            .unwrap();
        Err(Error::Unproved)
    }
}
