use crate::{Error, Store};
use checklist_store_production_service::production::retention_lifecycle as records;
use checklist_store_retention_effects::DueTicket;
use serde_json::Value;
pub async fn due_tickets(
    store: &Store,
    project: &str,
    after: Option<&str>,
) -> Result<Vec<DueTicket>, Error> {
    records::due_tickets(&store.primary, project, after).await
}
pub async fn retire_cleanup_previews(
    store: &Store,
    project: &str,
    after: Option<&str>,
) -> Result<(usize, Option<String>), Error> {
    records::retire_cleanup_previews(&store.primary, project, after).await
}
pub async fn closed_turn(store: &Store, project: &str, task: &str) -> Result<Value, Error> {
    records::closed_turn(&store.primary, project, task).await
}
pub async fn requeue_backup_waiters(
    store: &Store,
    proof_order: i64,
    limit: u8,
) -> Result<u64, Error> {
    records::requeue_backup_waiters(&store.primary, proof_order, limit).await
}
