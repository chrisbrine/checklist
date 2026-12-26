//! Store entry points for primary admission and cutover.

mod promotion;

#[cfg(any(test, feature = "difftest-fixture"))]
pub mod fixture;

use checklist_store_core::{Installation, Primary};
use sqlx::{PgPool, Postgres, Transaction};

use crate::admission::AdmissionKey;

pub(crate) use checklist_store_core::Lane;
pub use checklist_store_core::{
    Error, Identity, InitialMode, SqlState, lock_record_order, postgres,
};
pub use promotion::CutoverProof;

pub struct Store {
    pub(crate) primary: std::sync::Arc<Primary>,
    pub(crate) identity: Identity,
    pub(crate) admission_key: std::sync::Arc<AdmissionKey>,
    pub(crate) admission: std::sync::Arc<checklist_store_admission::AdmissionStore>,
    pub(crate) retention_sweep:
        std::sync::Arc<checklist_store_production_service::production::RetentionSweep>,
}

impl Store {
    /// Bind to the primary already verified by the deployment control plane.
    /// The pool's endpoint must not transparently fail over to another primary.
    pub fn for_verified_primary(
        pool: PgPool,
        identity: Identity,
        admission_key: AdmissionKey,
    ) -> Self {
        Self::with_primary(Primary::for_verified_primary(pool, identity), admission_key)
    }

    fn with_primary(primary: Primary, admission_key: AdmissionKey) -> Self {
        let primary = std::sync::Arc::new(primary);
        let admission_key = std::sync::Arc::new(admission_key);
        Self {
            identity: primary.identity(),
            admission: std::sync::Arc::new(checklist_store_admission::AdmissionStore::new(
                primary.clone(),
                admission_key.clone(),
            )),
            retention_sweep: std::sync::Arc::new(
                checklist_store_production_service::production::RetentionSweep::new(),
            ),
            primary,
            admission_key,
        }
    }

    pub fn identity(&self) -> Identity {
        self.identity
    }

    /// Run the supplied forward migration ledger in numeric order.
    pub async fn migrate(pool: &PgPool, migrator: &sqlx::migrate::Migrator) -> Result<(), Error> {
        checklist_store_core::migrate(pool, migrator).await
    }

    /// Initialize only a store with no installation.
    pub async fn initialize(
        pool: &PgPool,
        identity: Identity,
        mode: InitialMode,
    ) -> Result<(), Error> {
        checklist_store_core::initialize(pool, identity, mode).await
    }

    /// Fail closed immediately on a primary discontinuity, independently of
    /// whether the previous database can still be reached to persist a fence.
    pub fn block_primary(&self) {
        self.primary.block();
    }

    /// This verified primary for a service task's own write admission (CL-784), so
    /// `block_primary` and the store's fences stop that task too.
    pub fn primary(&self) -> std::sync::Arc<Primary> {
        self.primary.clone()
    }

    pub(crate) async fn begin(
        &self,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.primary.begin(lane).await
    }

    /// Includes SQL BEGIN round-trip as well as checkout from the primary pool.
    pub fn pool_begin_metrics(&self) -> (u64, u64, u64) {
        self.primary.pool_begin_metrics()
    }
}

#[cfg(test)]
mod tests;
