use crate::{Error, Store};
use checklist_store_production_service::production as service;
pub use service::{BackupSchedule, Started, recheck_retention_object};
use uuid::Uuid;
impl Store {
    pub async fn automatic_clear_turn(
        &self,
        after: &mut Option<(String, String)>,
    ) -> Result<(), Error> {
        service::automatic_clear_turn(&self.primary, after).await
    }
    pub async fn rearm_backup_waiters(&self) -> Result<(), Error> {
        service::rearm_backup_waiters(&self.primary).await
    }
    pub async fn closed_evidence_turn(&self, owner: Uuid) -> Result<bool, Error> {
        service::closed_evidence_turn(&self.primary, &self.admission, owner).await
    }
    pub async fn retention_scan_turn(&self) -> Result<(), Error> {
        service::retention_scan_turn(&self.primary, &self.retention_sweep).await
    }
    pub async fn service_backup(&self, plan: BackupSchedule) -> Result<Option<Started>, Error> {
        service::service_backup_turn(&self.primary, &self.admission, plan).await
    }
    pub async fn prune_retired_capture_locators(&self, limit: u16) -> Result<u64, Error> {
        let (mut tx, _) = self.primary.begin(crate::base::Lane::Write).await?;
        let pruned =
            checklist_store_backup_records::prune_retired_capture_locators(&mut tx, limit).await?;
        tx.commit().await?;
        Ok(pruned)
    }
    pub async fn prune_expired_auth_tokens(&self, limit: u16) -> Result<u64, Error> {
        service::prune_expired_auth_tokens(&self.primary, limit).await
    }
}
