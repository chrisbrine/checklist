use std::sync::Arc;

use checklist_store_core::{Error, Identity, Installation, Lane, Primary};
use sqlx::{Postgres, Transaction};

use crate::proof::AdmissionKey;

/// Command and lease execution on a single verified primary.
pub struct AdmissionStore {
    pub(crate) primary: Arc<Primary>,
    pub(crate) identity: Identity,
    pub(crate) admission_key: Arc<AdmissionKey>,
}

impl AdmissionStore {
    pub fn new(primary: Arc<Primary>, admission_key: Arc<AdmissionKey>) -> Self {
        Self {
            identity: primary.identity(),
            primary,
            admission_key,
        }
    }

    pub(crate) async fn begin(
        &self,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.primary.begin(lane).await
    }
}
