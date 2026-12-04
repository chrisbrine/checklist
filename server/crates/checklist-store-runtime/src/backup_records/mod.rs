//! Backup records and operator-worker boundaries. Object I/O belongs to 4B.

use checklist_store_records_service::backup_records as records;

pub use checklist_store_records::backup_records::reconcile_captured_backup_operations;
pub use checklist_store_records::backup_records::validation::{prune_args, restore_args, validate};
pub use checklist_store_records::backup_records::{
    PruneError, RETENTION_JOB_KIND, Retirement, Selection, VerifiedBackup, admit_prune,
    complete_prune_member, finish_retirement, lock, next_prune_member, prune_preview,
    require_worker_storage_policy, retiring, scan_prune_preview, stage_prune, stage_prune_batch,
};
pub use records::{
    PreviewProject, PreviewSummary, RestoreResult, RestoreSelection, UnavailableContent,
    VerifiedRestore, begin_restore, finish_restore, release_restore_hold, verify_isolated_restore,
};

use crate::{Store, identity::IdentityService};
pub use records::publish_verified_backup;
use std::sync::Arc;

#[derive(Clone)]
pub struct BackupRecords(records::BackupRecords);
impl BackupRecords {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>) -> Self {
        Self(records::BackupRecords::new(
            store.primary.clone(),
            identity.access_handle(),
        ))
    }
}
impl std::ops::Deref for BackupRecords {
    type Target = records::BackupRecords;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
