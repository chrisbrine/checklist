//! CL-704 incremental backup sealing, WAL checkpoints, delta bookkeeping,
//! and refcount-safe sealed-object retirement.
mod freeze;
mod lease;
mod manifest_stream;
mod manifest_v2;
mod metadata;
mod preseal;
mod reconcile;
mod retire;
mod seal;
mod stage_publish;
mod types;
mod wal;
mod wal_ledger;

pub use freeze::{DeltaFreeze, freeze_incremental};
pub use lease::{
    CaptureEffect, CaptureLease, ExplicitEffect, acquire_effect_within, release_capture,
    release_effect, within,
};
pub use manifest_stream::stream_manifest_pages;
pub use manifest_v2::{
    MANIFEST_BUFFER_BYTES, SnapshotManifestHeader, SnapshotManifestObject, SnapshotManifestWriter,
    expect_manifest_line, read_manifest_line, verify_snapshot_manifest,
};
pub use metadata::CaptureMetadata;
pub use preseal::PresealCursor;
pub use retire::{
    claim_unreferenced_sealed_objects, has_conflicting_activity, has_retiring_incremental,
    verify_retire_batch_unreferenced,
};
pub use seal::{SealSummary, seal_incremental_objects};
pub use stage_publish::{clear_staged_proof_order, stage_publish_proof_order};
pub use types::{
    CaptureTelemetry, PhaseTimingsMs, SealCounts, WalCheckpoint, WalSnapshotConfig,
    is_sealed_object_key,
};
pub use wal::{WalPin, WalPoint, finish_wal_seal, pin_consistent_wal_snapshot};
pub use wal_ledger::parse_and_verify_wal_checkpoint;

use checklist_object_operations::StorageError as Error;
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn verify_primary(db: &mut PgConnection, incarnation: Uuid) -> crate::Res<()> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(4849322660381414401)")
        .execute(&mut *db)
        .await?;
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.installation
                       WHERE singleton AND incarnation=$1 AND admission_mode='writable'
                         AND NOT pg_is_in_recovery()
                         AND NOT EXISTS(SELECT FROM checklist.promotion_boundary
                                        WHERE promoted_at IS NULL))",
    )
    .bind(incarnation)
    .fetch_one(db)
    .await?;
    if same { Ok(()) } else { Err(Error::Forbidden) }
}
