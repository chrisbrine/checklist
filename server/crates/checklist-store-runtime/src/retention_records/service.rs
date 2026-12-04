use crate::{Store, identity::IdentityService};
use checklist_store_records_service::retention_records as records;
use std::sync::Arc;

pub use records::RetentionError;

#[derive(Clone)]
pub struct Retention(records::Retention);
impl Retention {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>, verifier: &[u8; 32]) -> Self {
        Self(records::Retention::new(
            store.primary.clone(),
            store.admission.clone(),
            identity.access_handle(),
            verifier,
        ))
    }
}
impl std::ops::Deref for Retention {
    type Target = records::Retention;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
