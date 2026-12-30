//! Store entry points for primary admission and cutover.

#[cfg(any(test, feature = "difftest-fixture"))]
pub mod fixture;

use checklist_store_admission::AdmissionStore;
use checklist_store_core::{Installation, Primary};
use checklist_store_integrations::IntegrationStore;
use checklist_store_production_service::production::RetentionSweep;
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::Arc;

use crate::admission::AdmissionKey;

#[cfg(test)]
pub(crate) use checklist_store_admission::promotion::CutoverProof;
pub(crate) use checklist_store_core::Lane;
pub use checklist_store_core::{
    Error, Identity, InitialMode, SqlState, lock_record_order, postgres,
};

pub struct Store {
    pub(crate) primary: Arc<Primary>,
    pub(crate) integrations: IntegrationStore,
    pub(crate) identity: Identity,
    pub(crate) admission_key: Arc<AdmissionKey>,
    pub(crate) admission: Arc<AdmissionStore>,
    pub(crate) retention_sweep: Arc<RetentionSweep>,
}

impl Store {
    /// Bind to the verified primary without failover.
    pub fn for_verified_primary(
        pool: PgPool,
        identity: Identity,
        admission_key: AdmissionKey,
    ) -> Self {
        Self::with_primary(Primary::for_verified_primary(pool, identity), admission_key)
    }

    /// Bind to the verified primary while sharing one bounded `IntegrationStore`.
    pub fn with_shared_integrations(
        pool: PgPool,
        identity: Identity,
        admission_key: AdmissionKey,
        integrations: IntegrationStore,
    ) -> Self {
        Self::assemble(
            Primary::for_verified_primary(pool, identity),
            admission_key,
            integrations,
        )
    }

    fn with_primary(primary: Primary, admission_key: AdmissionKey) -> Self {
        let integrations = IntegrationStore::from_primary(&primary);
        Self::assemble(primary, admission_key, integrations)
    }

    fn assemble(
        primary: Primary,
        admission_key: AdmissionKey,
        integrations: IntegrationStore,
    ) -> Self {
        checklist_store_core::integration_hooks::register_writeback(
            &checklist_integration_writeback::RUNTIME_HOOKS,
        );
        checklist_store_core::integration_hooks::register_diagnostics(
            &checklist_integration_runner::DIAGNOSTICS_HOOK,
        );
        let (identity, primary, admission_key) = (
            primary.identity(),
            Arc::new(primary),
            Arc::new(admission_key),
        );
        let admission = Arc::new(AdmissionStore::new(primary.clone(), admission_key.clone()));
        Self {
            identity,
            admission,
            retention_sweep: Arc::new(RetentionSweep::new()),
            primary,
            integrations,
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
        self.integrations.block();
    }

    pub fn integrations(&self) -> &IntegrationStore {
        &self.integrations
    }

    /// This verified primary for a service task's own write admission (CL-784), so
    /// `block_primary` and the store's fences stop that task too.
    pub fn primary(&self) -> Arc<Primary> {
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

    pub async fn fence(&self) -> Result<(), Error> {
        checklist_store_admission::promotion::fence(&self.primary).await
    }
}

#[cfg(test)]
mod tests;
