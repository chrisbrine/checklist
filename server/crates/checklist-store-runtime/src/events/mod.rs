//! Compatibility entry points for transactional event services.
use crate::Store;
use checklist_store_activity_service::events as service;
pub use checklist_store_activity_service::events::{
    EventMonth, RetirementApproval, Wake, WakeListener,
};
use checklist_store_core::Error;
pub use checklist_store_events::EventDraft;
pub(crate) use checklist_store_events::finish_transaction;
impl Store {
    pub async fn prepare_event_window(&self) -> Result<(), Error> {
        service::prepare_event_window(&self.primary).await
    }
    pub async fn prepare_historical_month(&self, month: EventMonth) -> Result<(), Error> {
        service::prepare_historical_month(&self.primary, month).await
    }
    pub async fn retire_event_month(&self, proof: &RetirementApproval) -> Result<(), Error> {
        service::retire_event_month(&self.primary, proof).await
    }
}
