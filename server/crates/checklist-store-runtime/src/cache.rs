//! Compatibility entry points for primary-bound cache projections.
use crate::{Error, Store};
pub use checklist_store_core::cache::CacheStats;
use checklist_store_project_service::projects::cache as service;
use serde_json::Value;
pub use service::CacheCheckpoint;
impl Store {
    pub(crate) async fn cached_ticket(
        &self,
        db: &mut sqlx::PgConnection,
        project: &str,
        reference: &str,
    ) -> Result<Value, checklist_store_projects::Fault> {
        service::cached_ticket(&self.primary, db, project, "task_id", reference).await
    }
    pub fn cache_stats(&self) -> CacheStats {
        self.primary.cache().stats()
    }
    pub fn flush_cache(&self) {
        self.primary.cache().flush();
    }
    pub async fn advance_cache(
        &self,
        checkpoint: Option<CacheCheckpoint>,
    ) -> Result<CacheCheckpoint, Error> {
        service::advance_cache(&self.primary, checkpoint).await
    }
}
