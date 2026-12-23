use crate::{Store, identity::IdentityService, projects::Hooks};
use checklist_store_media_service::media_decisions as service;
pub use service::{DeletionProgress, DeletionRun, PreparedDeletion};
use std::sync::Arc;

#[derive(Clone)]
pub struct MediaDecisions(service::MediaDecisions);
impl MediaDecisions {
    pub fn new(
        store: Arc<Store>,
        identity: Arc<IdentityService>,
        verifier: &[u8; 32],
        key_version: i32,
    ) -> Self {
        Self(service::MediaDecisions::new(
            store.primary.clone(),
            store.admission.clone(),
            &Hooks,
            identity.access_handle(),
            verifier,
            key_version,
        ))
    }

    /// Spend at most `slice` on the receipt search of one deletion turn.
    #[cfg(feature = "difftest-fixture")]
    pub fn with_scan_slice(self, slice: std::time::Duration) -> Self {
        Self(self.0.with_scan_slice(slice))
    }
}
impl std::ops::Deref for MediaDecisions {
    type Target = service::MediaDecisions;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
