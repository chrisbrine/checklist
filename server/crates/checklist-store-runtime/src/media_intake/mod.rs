//! Media intake and publication service composition.

use crate::{Store, identity::IdentityService};
use checklist_store_media_service::media_intake as service;
use std::sync::Arc;

pub use checklist_store_media_intake::{
    Fault, METHODS, Method, OriginalRead, manifest_member_page,
};
#[cfg(feature = "media-intake-test-support")]
pub use checklist_store_media_intake::{FileVerifier, MediaFile, MediaInspection};
pub use checklist_store_media_service::browser_media::BrowserMedia;
pub use service::{MediaObjects, OperationInput, PreparedSelection};

#[derive(Clone)]
pub struct MediaIntake(service::MediaIntake);
impl MediaIntake {
    pub fn new(
        identity: Arc<IdentityService>,
        store: Arc<Store>,
        verifier: &[u8; 32],
        key_version: i32,
        objects: Option<Arc<MediaObjects>>,
    ) -> Self {
        Self(service::MediaIntake::new(
            identity.access_handle(),
            store.primary.clone(),
            verifier,
            key_version,
            objects,
        ))
    }
    #[cfg(feature = "media-intake-test-support")]
    pub fn with_test_file_verifier(self, verifier: Arc<dyn FileVerifier>) -> Self {
        Self(self.0.with_test_file_verifier(verifier))
    }
}
impl std::ops::Deref for MediaIntake {
    type Target = service::MediaIntake;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
