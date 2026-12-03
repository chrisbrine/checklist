use crate::{Error, Store};
pub use checklist_store_operations::health::Health;
impl Store {
    pub async fn observe_due_health(&self) -> Result<(), Error> {
        checklist_store_production_service::production::observe_due_health(&self.primary).await
    }
}
