//! Compatibility entry points for transactional event services.
use crate::Store;
pub use checklist_store_activity_service::events::{Wake, WakeListener};
use checklist_store_core::Error;
pub use checklist_store_events::{EventDraft, EventMonth, RetirementApproval, finish_transaction};
impl Store {
    pub async fn prepare_event_window(&self) -> Result<(), Error> {
        checklist_store_events::prepare_event_window(&self.primary).await
    }
    pub async fn prepare_historical_month(&self, month: EventMonth) -> Result<(), Error> {
        checklist_store_events::prepare_historical_month(&self.primary, month).await
    }
    pub async fn retire_event_month(&self, proof: &RetirementApproval) -> Result<(), Error> {
        checklist_store_events::retire_event_month(&self.primary, proof).await
    }
}
