use crate::{Error, Store};
pub use checklist_store_activity_service::activity::HealthNotes;
pub use checklist_store_operations::health::Health;
pub use checklist_store_production_service::production::HealthFailure;
impl Store {
    pub async fn observe_due_health(
        &self,
        notes: HealthNotes,
    ) -> Result<Vec<HealthFailure>, Error> {
        checklist_store_production_service::production::observe_due_health(&self.primary, notes)
            .await
    }
}
