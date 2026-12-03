//! Media intake and publication service composition.

mod service;

use checklist_object_operations::{
    backend::{BucketNames, Maintenance, Signer},
    s3::Bucket,
};
use checklist_store_media_intake as engine;
use std::sync::Arc;

pub use engine::{Fault, METHODS, Method, OriginalRead, manifest_member_page};
#[cfg(feature = "media-intake-test-support")]
pub use engine::{FileVerifier, MediaFile, MediaInspection};
pub use service::{MediaIntake, OperationInput, PreparedSelection};

pub struct MediaObjects {
    inner: engine::MediaObjects,
}

impl MediaObjects {
    pub fn new(
        maintenance: Arc<Maintenance>,
        bucket: Bucket,
        buckets: BucketNames,
        signer: Option<Signer>,
    ) -> Self {
        Self {
            inner: engine::MediaObjects::new(maintenance, bucket, buckets, signer),
        }
    }

    pub async fn verify_approval(&self, attachment: &crate::identity::ApprovalAttachment) -> bool {
        self.inner
            .verify_approval(
                &attachment.bucket,
                &attachment.key,
                attachment.size,
                &attachment.digest,
            )
            .await
    }
}
